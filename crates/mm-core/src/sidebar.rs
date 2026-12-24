//! Turns the store into the sidebar sections the UI renders.

use std::collections::HashSet;

use mm_api::{CategoryType, Channel, ChannelType, SidebarCategory};

use crate::store::Store;
use crate::view::ChannelItem;

const DEFAULT_DM_LIMIT: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    Online,
    Away,
    Dnd,
    Offline,
}

impl Presence {
    pub fn from_status(status: &str) -> Presence {
        match status {
            "online" => Presence::Online,
            "away" => Presence::Away,
            "dnd" => Presence::Dnd,
            _ => Presence::Offline,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarSection {
    pub id: String,
    pub title: String,
    pub collapsed: bool,
    pub channels: Vec<ChannelItem>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sort {
    Alpha,
    Recent,
    Manual,
}

/// The other participant of a Direct channel named `<idA>__<idB>`.
fn dm_other_id<'a>(channel: &'a Channel, me: &str) -> Option<&'a str> {
    let mut parts = channel.name.split("__");
    let (a, b) = (parts.next()?, parts.next()?);
    Some(if a != me { a } else { b })
}

fn sort_mode(category: &SidebarCategory) -> Sort {
    match category.sorting.as_str() {
        "alpha" => Sort::Alpha,
        "recent" => Sort::Recent,
        "" if category.kind == CategoryType::DirectMessages => Sort::Recent,
        _ => Sort::Manual,
    }
}

fn dm_limit(store: &Store) -> usize {
    match store.preferences.get(&(
        "sidebar_settings".to_string(),
        "limit_visible_dms_gms".to_string(),
    )) {
        None => DEFAULT_DM_LIMIT,
        Some(v) => v.trim().parse().unwrap_or(usize::MAX),
    }
}

fn item(store: &Store, channel: &Channel, me: &str) -> ChannelItem {
    let unread = store.channel_unread(&channel.id);
    let presence = (channel.kind == ChannelType::Direct).then(|| {
        let other = dm_other_id(channel, me).unwrap_or_default();
        store
            .statuses
            .get(other)
            .map_or(Presence::Offline, |s| Presence::from_status(s))
    });
    ChannelItem {
        id: channel.id.clone(),
        label: store.channel_label(channel),
        kind: channel.kind,
        unread: unread.unread,
        mentions: unread.mentions,
        muted: store.is_muted(&channel.id),
        presence,
    }
}

fn build_section(
    store: &Store,
    category: &SidebarCategory,
    ids: &[String],
    me: &str,
    crt: bool,
) -> SidebarSection {
    let open = store.open_channel.as_deref();
    let mut entries: Vec<(&Channel, ChannelItem)> = ids
        .iter()
        .filter_map(|id| store.channels.get(id))
        .filter(|c| c.kind != ChannelType::Unknown)
        .filter(|c| c.delete_at == 0 || open == Some(c.id.as_str()))
        .map(|c| (c, item(store, c, me)))
        .collect();

    match sort_mode(category) {
        Sort::Alpha => entries.sort_by_key(|(_, i)| i.label.to_lowercase()),
        Sort::Recent => {
            let activity = |c: &Channel| {
                if crt {
                    c.last_root_post_at
                } else {
                    c.last_post_at
                }
            };
            entries.sort_by(|(a, ai), (b, bi)| {
                activity(b)
                    .cmp(&activity(a))
                    .then_with(|| ai.label.to_lowercase().cmp(&bi.label.to_lowercase()))
            });
        }
        Sort::Manual => {}
    }

    let mut channels: Vec<ChannelItem> = entries.into_iter().map(|(_, i)| i).collect();
    let is_open = |i: &ChannelItem| open == Some(i.id.as_str());
    let must_show = |i: &ChannelItem| i.unread || i.mentions > 0 || is_open(i);

    if category.kind == CategoryType::DirectMessages {
        let limit = dm_limit(store);
        let mut position = 0;
        channels.retain(|i| {
            position += 1;
            position <= limit || must_show(i)
        });
    }
    if category.collapsed {
        channels.retain(must_show);
    }
    SidebarSection {
        id: category.id.clone(),
        title: category.display_name.clone(),
        collapsed: category.collapsed,
        channels,
    }
}

pub fn build_sidebar(store: &Store, team_id: &str) -> Vec<SidebarSection> {
    let me = store.me.as_ref().map(|m| m.id.as_str()).unwrap_or_default();
    let crt = store.crt_enabled();
    let team_ids: &[String] = store.team_channels.get(team_id).map_or(&[], Vec::as_slice);

    let mut categories: Vec<SidebarCategory> = match store.categories.get(team_id) {
        Some(set) if !set.categories.is_empty() => {
            let mut ordered: Vec<SidebarCategory> = set
                .order
                .iter()
                .filter_map(|id| set.categories.iter().find(|c| &c.id == id))
                .cloned()
                .collect();
            let mut rest: Vec<&SidebarCategory> = set
                .categories
                .iter()
                .filter(|c| !set.order.contains(&c.id))
                .collect();
            rest.sort_by_key(|c| c.sort_order);
            ordered.extend(rest.into_iter().cloned());
            ordered
        }
        _ => vec![
            SidebarCategory {
                id: "fallback_channels".into(),
                team_id: team_id.into(),
                kind: CategoryType::Channels,
                display_name: "Channels".into(),
                sorting: "alpha".into(),
                ..Default::default()
            },
            SidebarCategory {
                id: "fallback_dms".into(),
                team_id: team_id.into(),
                kind: CategoryType::DirectMessages,
                display_name: "Direct Messages".into(),
                sorting: "recent".into(),
                ..Default::default()
            },
        ],
    };

    // Team channels no category lists go to the default sections.
    let listed: HashSet<&str> = categories
        .iter()
        .flat_map(|c| c.channel_ids.iter().map(String::as_str))
        .collect();
    let mut extra_named = Vec::new();
    let mut extra_dms = Vec::new();
    for id in team_ids.iter().filter(|id| !listed.contains(id.as_str())) {
        match store.channels.get(id).map(|c| c.kind) {
            Some(ChannelType::Open | ChannelType::Private) => extra_named.push(id.clone()),
            Some(ChannelType::Direct | ChannelType::Group) => extra_dms.push(id.clone()),
            _ => {}
        }
    }
    if let Some(c) = categories
        .iter_mut()
        .find(|c| c.kind == CategoryType::Channels)
    {
        c.channel_ids.extend(extra_named);
    }
    if let Some(c) = categories
        .iter_mut()
        .find(|c| c.kind == CategoryType::DirectMessages)
    {
        c.channel_ids.extend(extra_dms);
    }

    categories
        .iter()
        .map(|c| build_section(store, c, &c.channel_ids, me, crt))
        .collect()
}

/// `(unread, mentions)` badge for a team that is not the current one.
pub(crate) fn other_team_badge(store: &Store, team_id: &str) -> (bool, i64) {
    let Some(t) = store.team_unreads.get(team_id) else {
        return (false, 0);
    };
    if store.crt_enabled() {
        (t.msg_count_root > 0, t.mention_count_root)
    } else {
        (t.msg_count > 0, t.mention_count)
    }
}

/// `(unread, mentions)` badge for the current team, from its listed Open
/// and Private channels. Direct and Group channels belong to no team, so they
/// don't count (ruling R3).
pub(crate) fn current_team_badge(sections: &[SidebarSection]) -> (bool, i64) {
    let channels = sections
        .iter()
        .flat_map(|s| &s.channels)
        .filter(|c| !matches!(c.kind, ChannelType::Direct | ChannelType::Group));
    let unread = channels.clone().any(|c| c.unread && !c.muted);
    (unread, channels.map(|c| c.mentions).sum())
}

#[cfg(test)]
mod tests {
    use mm_api::{ChannelMember, SidebarCategories, TeamUnread, User};

    use super::*;
    use crate::view::{ConnState, SessionState, build_view};

    fn store() -> Store {
        Store {
            me: Some(User {
                id: "me".into(),
                ..Default::default()
            }),
            current_team: Some("t1".into()),
            ..Default::default()
        }
    }

    fn chan(id: &str, kind: ChannelType) -> Channel {
        Channel {
            id: id.into(),
            team_id: "t1".into(),
            name: id.into(),
            display_name: id.into(),
            kind,
            ..Default::default()
        }
    }

    fn add(s: &mut Store, c: Channel) {
        s.members.insert(c.id.clone(), ChannelMember::default());
        s.team_channels
            .entry("t1".into())
            .or_default()
            .push(c.id.clone());
        s.channels.insert(c.id.clone(), c);
    }

    fn cat(id: &str, kind: CategoryType, sorting: &str, ids: &[&str]) -> SidebarCategory {
        SidebarCategory {
            id: id.into(),
            team_id: "t1".into(),
            kind,
            display_name: id.into(),
            sorting: sorting.into(),
            channel_ids: ids.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    fn set_cats(s: &mut Store, cats: Vec<SidebarCategory>, order: &[&str]) {
        s.categories.insert(
            "t1".into(),
            SidebarCategories {
                categories: cats,
                order: order.iter().map(|s| s.to_string()).collect(),
            },
        );
    }

    fn ids(section: &SidebarSection) -> Vec<&str> {
        section.channels.iter().map(|c| c.id.as_str()).collect()
    }

    fn make_unread(s: &mut Store, id: &str) {
        s.channels.get_mut(id).unwrap().total_msg_count = 3;
        s.channels.get_mut(id).unwrap().total_msg_count_root = 3;
    }

    #[test]
    fn sections_follow_category_order() {
        let mut s = store();
        add(&mut s, chan("a", ChannelType::Open));
        add(&mut s, chan("b", ChannelType::Open));
        set_cats(
            &mut s,
            vec![
                cat("chans", CategoryType::Channels, "", &["a"]),
                cat("favs", CategoryType::Favorites, "", &["b"]),
            ],
            &["favs", "chans"],
        );
        let secs = build_sidebar(&s, "t1");
        let titles: Vec<&str> = secs.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["favs", "chans"]);
        assert_eq!(ids(&secs[0]), ["b"]);
    }

    #[test]
    fn orphan_order_ids_skipped_and_unordered_categories_appended() {
        let mut s = store();
        let mut late = cat("late", CategoryType::Custom, "", &[]);
        late.sort_order = 20;
        let mut early = cat("early", CategoryType::Custom, "", &[]);
        early.sort_order = 10;
        set_cats(
            &mut s,
            vec![late, cat("x", CategoryType::Channels, "", &[]), early],
            &["ghost", "x"],
        );
        let secs = build_sidebar(&s, "t1");
        let titles: Vec<&str> = secs.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(titles, ["x", "early", "late"]);
    }

    #[test]
    fn archived_hidden_unless_open() {
        let mut s = store();
        let mut old = chan("old", ChannelType::Open);
        old.delete_at = 5;
        let mut old2 = chan("old2", ChannelType::Open);
        old2.delete_at = 5;
        add(&mut s, old);
        add(&mut s, old2);
        add(&mut s, chan("weird", ChannelType::Unknown));
        add(&mut s, chan("live", ChannelType::Open));
        set_cats(
            &mut s,
            vec![cat(
                "c",
                CategoryType::Channels,
                "",
                &["old", "old2", "weird", "live", "missing"],
            )],
            &["c"],
        );
        s.open_channel = Some("old2".into());
        let secs = build_sidebar(&s, "t1");
        assert_eq!(ids(&secs[0]), ["old2", "live"]);
    }

    #[test]
    fn alpha_sorting() {
        let mut s = store();
        for (id, name) in [("1", "banana"), ("2", "Apple"), ("3", "cherry")] {
            let mut c = chan(id, ChannelType::Open);
            c.display_name = name.into();
            add(&mut s, c);
        }
        set_cats(
            &mut s,
            vec![cat("c", CategoryType::Channels, "alpha", &["1", "3", "2"])],
            &["c"],
        );
        assert_eq!(ids(&build_sidebar(&s, "t1")[0]), ["2", "1", "3"]);
    }

    #[test]
    fn recent_sorting_uses_root_activity_under_crt() {
        let mut s = store();
        let mut a = chan("a", ChannelType::Open);
        a.last_post_at = 100;
        a.last_root_post_at = 10;
        let mut b = chan("b", ChannelType::Open);
        b.last_post_at = 50;
        b.last_root_post_at = 50;
        let mut c = chan("c", ChannelType::Open);
        c.last_post_at = 50;
        c.last_root_post_at = 50;
        for ch in [a, b, c] {
            add(&mut s, ch);
        }
        set_cats(
            &mut s,
            vec![cat("c", CategoryType::Channels, "recent", &["a", "c", "b"])],
            &["c"],
        );
        assert_eq!(ids(&build_sidebar(&s, "t1")[0]), ["a", "b", "c"]);
        s.crt_server = "always_on".into();
        assert_eq!(ids(&build_sidebar(&s, "t1")[0]), ["b", "c", "a"]);
    }

    #[test]
    fn manual_and_default_sorting() {
        let mut s = store();
        for (id, at) in [("z", 1), ("y", 2)] {
            let mut c = chan(id, ChannelType::Open);
            c.last_post_at = at;
            add(&mut s, c);
        }
        for (id, at) in [("d1", 1), ("d2", 2)] {
            let mut c = chan(id, ChannelType::Group);
            c.last_post_at = at;
            add(&mut s, c);
        }
        set_cats(
            &mut s,
            vec![
                cat("man", CategoryType::Custom, "manual", &["z", "y"]),
                cat("chans", CategoryType::Channels, "", &["z", "y"]),
                cat("dms", CategoryType::DirectMessages, "", &["d1", "d2"]),
            ],
            &["man", "chans", "dms"],
        );
        let secs = build_sidebar(&s, "t1");
        assert_eq!(ids(&secs[0]), ["z", "y"]);
        assert_eq!(ids(&secs[1]), ["z", "y"]);
        assert_eq!(ids(&secs[2]), ["d2", "d1"]);
    }

    #[test]
    fn uncategorized_channels_fall_into_default_sections() {
        let mut s = store();
        add(&mut s, chan("a", ChannelType::Open));
        add(&mut s, chan("p", ChannelType::Private));
        let mut dm = chan("dm", ChannelType::Direct);
        dm.name = "me__u2".into();
        add(&mut s, dm);
        add(&mut s, chan("g", ChannelType::Group));
        set_cats(
            &mut s,
            vec![
                cat("favs", CategoryType::Favorites, "", &[]),
                cat("chans", CategoryType::Channels, "", &["a"]),
                cat("dms", CategoryType::DirectMessages, "", &[]),
            ],
            &["favs", "chans", "dms"],
        );
        let secs = build_sidebar(&s, "t1");
        assert!(secs[0].channels.is_empty());
        assert_eq!(ids(&secs[1]), ["a", "p"]);
        let mut dms = ids(&secs[2]);
        dms.sort();
        assert_eq!(dms, ["dm", "g"]);
    }

    #[test]
    fn no_categories_synthesizes_fallback() {
        let mut s = store();
        let mut b = chan("b", ChannelType::Open);
        b.display_name = "Beta".into();
        let mut a = chan("a", ChannelType::Open);
        a.display_name = "alpha".into();
        add(&mut s, b);
        add(&mut s, a);
        add(&mut s, chan("g", ChannelType::Group));
        let secs = build_sidebar(&s, "t1");
        assert_eq!(secs.len(), 2);
        assert_eq!(secs[0].id, "fallback_channels");
        assert_eq!(secs[0].title, "Channels");
        assert_eq!(ids(&secs[0]), ["a", "b"]);
        assert_eq!(secs[1].id, "fallback_dms");
        assert_eq!(secs[1].title, "Direct Messages");
        assert_eq!(ids(&secs[1]), ["g"]);
    }

    #[test]
    fn collapsed_shows_only_unread_mentioned_or_open() {
        let mut s = store();
        for id in ["quiet", "unread", "ment", "open"] {
            add(&mut s, chan(id, ChannelType::Open));
        }
        make_unread(&mut s, "unread");
        s.members.get_mut("ment").unwrap().mention_count = 2;
        s.open_channel = Some("open".into());
        let mut c = cat(
            "c",
            CategoryType::Channels,
            "",
            &["quiet", "unread", "ment", "open"],
        );
        c.collapsed = true;
        set_cats(&mut s, vec![c], &["c"]);
        let secs = build_sidebar(&s, "t1");
        assert!(secs[0].collapsed);
        assert_eq!(ids(&secs[0]), ["unread", "ment", "open"]);
    }

    fn dm_store(n: usize) -> Store {
        let mut s = store();
        let names: Vec<String> = (0..n).map(|i| format!("d{i:02}")).collect();
        for (i, name) in names.iter().enumerate() {
            let mut c = chan(name, ChannelType::Group);
            c.last_post_at = 1000 - i as i64;
            add(&mut s, c);
        }
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        set_cats(
            &mut s,
            vec![cat("dms", CategoryType::DirectMessages, "recent", &refs)],
            &["dms"],
        );
        s
    }

    #[test]
    fn dm_limit_default_20_keeps_unread_beyond_limit() {
        let mut s = dm_store(30);
        make_unread(&mut s, "d25");
        s.members.get_mut("d27").unwrap().mention_count = 1;
        s.open_channel = Some("d29".into());
        let secs = build_sidebar(&s, "t1");
        let shown = ids(&secs[0]);
        assert_eq!(shown.len(), 23);
        assert_eq!(shown[19], "d19");
        assert_eq!(&shown[20..], ["d25", "d27", "d29"]);

        s.preferences.insert(
            ("sidebar_settings".into(), "limit_visible_dms_gms".into()),
            "5".into(),
        );
        assert_eq!(build_sidebar(&s, "t1")[0].channels.len(), 8);
    }

    #[test]
    fn dm_limit_all_is_unlimited() {
        let mut s = dm_store(30);
        for v in ["all", "garbage"] {
            s.preferences.insert(
                ("sidebar_settings".into(), "limit_visible_dms_gms".into()),
                v.into(),
            );
            assert_eq!(build_sidebar(&s, "t1")[0].channels.len(), 30);
        }
    }

    #[test]
    fn dm_presence_from_status() {
        let mut s = store();
        for (id, other) in [("d1", "u1"), ("d2", "u2"), ("d3", "u3"), ("d4", "u4")] {
            let mut c = chan(id, ChannelType::Direct);
            c.name = format!("me__{other}");
            add(&mut s, c);
        }
        // Order of ids in the name must not matter.
        s.channels.get_mut("d2").unwrap().name = "u2__me".into();
        add(&mut s, chan("g", ChannelType::Group));
        add(&mut s, chan("o", ChannelType::Open));
        s.statuses.insert("u1".into(), "online".into());
        s.statuses.insert("u2".into(), "dnd".into());
        s.statuses.insert("u3".into(), "away".into());
        let secs = build_sidebar(&s, "t1");
        let find = |secs: &[SidebarSection], id: &str| {
            secs.iter()
                .flat_map(|s| &s.channels)
                .find(|c| c.id == id)
                .unwrap()
                .presence
        };
        assert_eq!(find(&secs, "d1"), Some(Presence::Online));
        assert_eq!(find(&secs, "d2"), Some(Presence::Dnd));
        assert_eq!(find(&secs, "d3"), Some(Presence::Away));
        assert_eq!(find(&secs, "d4"), Some(Presence::Offline));
        assert_eq!(find(&secs, "g"), None);
        assert_eq!(find(&secs, "o"), None);
        assert_eq!(Presence::from_status("invisible"), Presence::Offline);
    }

    #[test]
    fn muted_channel_marked_muted() {
        let mut s = store();
        add(&mut s, chan("a", ChannelType::Open));
        add(&mut s, chan("b", ChannelType::Open));
        s.members.get_mut("a").unwrap().notify_props.mark_unread = "mention".into();
        let secs = build_sidebar(&s, "t1");
        let items = &secs[0].channels;
        assert!(items.iter().find(|c| c.id == "a").unwrap().muted);
        assert!(!items.iter().find(|c| c.id == "b").unwrap().muted);
    }

    fn view_of(s: &Store) -> crate::view::ViewModel {
        build_view(
            s,
            &SessionState::Starting,
            &ConnState::Offline,
            None,
            Default::default(),
        )
    }

    #[test]
    fn current_team_badge_ignores_muted_unread_but_counts_mentions() {
        let mut s = store();
        s.teams.push(mm_api::Team {
            id: "t1".into(),
            ..Default::default()
        });
        add(&mut s, chan("m", ChannelType::Open));
        make_unread(&mut s, "m");
        s.members.get_mut("m").unwrap().notify_props.mark_unread = "mention".into();
        s.members.get_mut("m").unwrap().mention_count = 4;
        let t = view_of(&s).teams[0].clone();
        assert!(!t.unread);
        assert_eq!(t.mentions, 4);

        add(&mut s, chan("n", ChannelType::Open));
        make_unread(&mut s, "n");
        let t = view_of(&s).teams[0].clone();
        assert!(t.unread);
        assert_eq!(t.mentions, 4);

        // A DM mention is not this team's (ruling R3).
        add(&mut s, chan("d", ChannelType::Direct));
        make_unread(&mut s, "d");
        s.members.get_mut("d").unwrap().mention_count = 2;
        assert_eq!(view_of(&s).teams[0].mentions, 4);
    }

    #[test]
    fn current_team_badge_excludes_direct_and_group_channels() {
        let mut s = store();
        s.teams.push(mm_api::Team {
            id: "t1".into(),
            ..Default::default()
        });
        for (id, kind) in [("d", ChannelType::Direct), ("g", ChannelType::Group)] {
            add(&mut s, chan(id, kind));
            make_unread(&mut s, id);
            s.members.get_mut(id).unwrap().mention_count = 1;
        }
        let v = view_of(&s);
        // Listed and badged in the sidebar, but not on the team.
        assert!(find(&v, "d").unread && find(&v, "g").mentions == 1);
        let t = &v.teams[0];
        assert!(!t.unread);
        assert_eq!(t.mentions, 0);
    }

    fn find<'a>(v: &'a crate::view::ViewModel, id: &str) -> &'a ChannelItem {
        v.sections
            .iter()
            .flat_map(|s| &s.channels)
            .find(|c| c.id == id)
            .unwrap()
    }

    #[test]
    fn other_team_badge_from_team_unreads_respects_crt() {
        let mut s = store();
        s.teams.push(mm_api::Team {
            id: "t2".into(),
            ..Default::default()
        });
        s.team_unreads.insert(
            "t2".into(),
            TeamUnread {
                team_id: "t2".into(),
                msg_count: 5,
                mention_count: 3,
                msg_count_root: 0,
                mention_count_root: 1,
            },
        );
        let t = view_of(&s).teams[0].clone();
        assert!(t.unread);
        assert_eq!(t.mentions, 3);
        s.crt_server = "always_on".into();
        let t = view_of(&s).teams[0].clone();
        assert!(!t.unread);
        assert_eq!(t.mentions, 1);
    }
}
