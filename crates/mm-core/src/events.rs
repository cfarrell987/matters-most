//! Applies WebSocket events to the store. Pure: no I/O; follow-up REST work
//! is returned as `Effect`s for the engine to run.

use mm_api::{Channel, Post, PostedMeta, SidebarCategory, WsEvent};

use crate::notify::{Notice, decide};
use crate::store::Store;

/// REST work an event calls for.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Fetch a channel and my membership, list it, then refetch categories.
    FetchChannel(String),
    /// Refetch a team's sidebar categories.
    RefetchCategories(String),
    FetchMissingUsers,
    /// Tell the server the channel was viewed (the store is already updated).
    MarkViewed(String),
    RefreshTeamUnreads,
    /// The open channel is gone: open the current team's default channel.
    ReloadOpenChannelElsewhere,
    /// Tell the server the open thread was read (the store is updated first).
    MarkThreadRead(String),
    /// Refetch the Threads inbox's unread totals.
    RefreshThreadTotals,
    /// Fetch a followed thread whose root isn't stored.
    FetchThread(String),
    /// Show a desktop notification.
    Notify(Notice),
    /// A new post in a channel that isn't loaded: fetch my membership, then
    /// decide whether it notifies.
    NotifyUnloaded {
        post: Box<Post>,
        mentions: Vec<String>,
        meta: PostedMeta,
        team_id: String,
    },
}

fn is_me(store: &Store, user_id: &str) -> bool {
    store.me.as_ref().is_some_and(|me| me.id == user_id)
}

/// Removes a channel; asks for another one if it was open.
fn remove(store: &mut Store, channel_id: &str) -> Vec<Effect> {
    let was_open = store.open_channel.as_deref() == Some(channel_id);
    store.remove_channel(channel_id);
    if was_open {
        vec![Effect::ReloadOpenChannelElsewhere]
    } else {
        Vec::new()
    }
}

fn posted(
    store: &mut Store,
    post: Post,
    mentions: Vec<String>,
    team_id: String,
    meta: PostedMeta,
) -> Vec<Effect> {
    let channel_id = post.channel_id.clone();
    store
        .typing
        .clear_user(&channel_id, &post.root_id, &post.user_id);
    let Some(channel) = store.channels.get(&channel_id) else {
        // Not loaded: a new DM/GM, a channel just joined, or another team's.
        let here = team_id.is_empty() || store.current_team.as_deref() == Some(&team_id);
        let fetch = if here {
            Effect::FetchChannel(channel_id)
        } else {
            Effect::RefreshTeamUnreads
        };
        let notify = Effect::NotifyUnloaded {
            post: Box::new(post),
            mentions,
            meta,
            team_id,
        };
        return vec![fetch, notify];
    };
    let other_team = !channel.team_id.is_empty()
        && store.current_team.as_deref() != Some(channel.team_id.as_str());
    // A channel fetched after this post was created already counts it.
    let counted = post.create_at <= channel.last_post_at;
    let mine = is_me(store, &post.user_id);
    let is_new = store.upsert_post(post.clone());
    let mut notice = None;
    if is_new && !counted {
        store.apply_posted(&post, &mentions);
        let member = store.members.get(&channel_id);
        match decide(store, &post, &mentions, &meta, member, &team_id) {
            Ok(n) => notice = Some(Effect::Notify(n)),
            Err(skip) => tracing::debug!(post = %post.id, ?skip, "no notification"),
        }
    }
    if is_new && !post.root_id.is_empty() {
        store.apply_reply(&post, 1);
    }
    let mut effects = vec![Effect::FetchMissingUsers];
    let viewing = store.focused && store.open_channel.as_deref() == Some(channel_id.as_str());
    if is_new && viewing && !mine {
        effects.push(Effect::MarkViewed(channel_id));
    }
    if is_new && other_team {
        effects.push(Effect::RefreshTeamUnreads);
    }
    if is_new && store.focused && !mine && store.open_thread.as_ref() == Some(&post.root_id) {
        effects.push(Effect::MarkThreadRead(post.root_id));
    }
    effects.extend(notice);
    effects
}

fn categories_updated(store: &mut Store, categories: Vec<SidebarCategory>) -> Vec<Effect> {
    let mut effects = Vec::new();
    for category in categories {
        let slot = store
            .categories
            .get_mut(&category.team_id)
            .and_then(|set| set.categories.iter_mut().find(|c| c.id == category.id));
        match slot {
            Some(slot) => *slot = category,
            None => {
                let refetch = Effect::RefetchCategories(category.team_id);
                if !effects.contains(&refetch) {
                    effects.push(refetch);
                }
            }
        }
    }
    effects
}

fn channel_updated(store: &mut Store, mut channel: Channel) -> Vec<Effect> {
    let Some(old) = store.channels.get(&channel.id) else {
        return Vec::new();
    };
    let keep = |new: &mut i64, old: i64| {
        if *new == 0 {
            *new = old;
        }
    };
    keep(&mut channel.total_msg_count, old.total_msg_count);
    keep(&mut channel.total_msg_count_root, old.total_msg_count_root);
    keep(&mut channel.last_post_at, old.last_post_at);
    keep(&mut channel.last_root_post_at, old.last_root_post_at);
    let is_open = store.open_channel.as_deref() == Some(channel.id.as_str());
    if channel.delete_at > 0 && !is_open {
        return remove(store, &channel.id);
    }
    store.channels.insert(channel.id.clone(), channel);
    Vec::new()
}

/// Applies one event and returns the REST work it calls for.
pub fn apply_event(store: &mut Store, event: WsEvent) -> Vec<Effect> {
    match event {
        // Events for other teams may have been missed while disconnected.
        WsEvent::Hello { .. } => vec![Effect::RefreshTeamUnreads],
        WsEvent::Posted {
            post,
            mentions,
            team_id,
            meta,
        } => posted(store, post, mentions, team_id, meta),
        WsEvent::PostEdited(post) => {
            // Edit events may omit the thread fields: only a non-zero count
            // is news.
            if post.root_id.is_empty() && post.reply_count > 0 {
                store.apply_thread_fields(&post);
            }
            store.upsert_post(post);
            vec![Effect::FetchMissingUsers]
        }
        WsEvent::PostDeleted(mut post) => {
            // The server's event says `delete_at: 0`; it is deleted anyway.
            post.delete_at = post.delete_at.max(post.update_at).max(1);
            store.apply_post_deleted(&post);
            store.upsert_post(post);
            vec![Effect::FetchMissingUsers]
        }
        WsEvent::ChannelsViewed { times } => {
            // Read elsewhere in another team (or one not loaded): its badge
            // comes from the server's team unreads.
            let current = store.current_team.as_deref().unwrap_or_default();
            let elsewhere = times.keys().any(|id| {
                store
                    .channels
                    .get(id)
                    .is_none_or(|c| !c.team_id.is_empty() && c.team_id != current)
            });
            for (channel_id, at) in times {
                store.apply_viewed(&channel_id, at);
            }
            if elsewhere {
                vec![Effect::RefreshTeamUnreads]
            } else {
                Vec::new()
            }
        }
        WsEvent::CategoriesUpdated(categories) => categories_updated(store, categories),
        WsEvent::CategoriesChanged { team_id } => vec![Effect::RefetchCategories(team_id)],
        WsEvent::ChannelJoined {
            channel_id,
            user_id,
        } => {
            if user_id.is_empty() || is_me(store, &user_id) {
                vec![Effect::FetchChannel(channel_id)]
            } else {
                Vec::new()
            }
        }
        WsEvent::ChannelLeft {
            channel_id,
            user_id,
        } => {
            if is_me(store, &user_id) {
                remove(store, &channel_id)
            } else {
                Vec::new()
            }
        }
        WsEvent::ChannelUpdated(channel) => channel_updated(store, channel),
        WsEvent::ChannelDeleted { channel_id } => remove(store, &channel_id),
        WsEvent::StatusChanged { user_id, status } => {
            store.statuses.insert(user_id, status);
            Vec::new()
        }
        WsEvent::PreferencesChanged(preferences) => {
            store.apply_recent_emoji_pref(&preferences);
            for p in preferences {
                store.preferences.insert((p.category, p.name), p.value);
            }
            Vec::new()
        }
        event @ (WsEvent::ThreadUpdated { .. }
        | WsEvent::ThreadFollowChanged { .. }
        | WsEvent::ThreadReadChanged { .. }) => store.apply_thread_event(event),
        WsEvent::ReactionAdded(r) => {
            store.apply_reaction(&r, true);
            Vec::new()
        }
        WsEvent::ReactionRemoved(r) => {
            store.apply_reaction(&r, false);
            Vec::new()
        }
        WsEvent::Typing {
            channel_id,
            parent_id,
            user_id,
        } => {
            store.apply_typing(&channel_id, &parent_id, &user_id);
            Vec::new()
        }
        WsEvent::UserUpdated(user) => {
            store.apply_user_updated(user);
            Vec::new()
        }
        WsEvent::ChannelMemberUpdated(member) => {
            store.apply_member_updated(member);
            Vec::new()
        }
        WsEvent::Other(_) => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use mm_api::{
        CategoryType, Channel, ChannelMember, ChannelType, Post, Preference, SidebarCategories,
        SidebarCategory, User,
    };

    use super::*;

    mod threads;

    /// Me = "me", current team "t1" with Open channel "c1" (open, focused).
    fn store() -> Store {
        let mut s = Store {
            me: Some(User {
                id: "me".into(),
                ..Default::default()
            }),
            current_team: Some("t1".into()),
            open_channel: Some("c1".into()),
            ..Default::default()
        };
        add(&mut s, "c1");
        add(&mut s, "c2");
        s
    }

    fn add(s: &mut Store, id: &str) {
        s.channels.insert(
            id.into(),
            Channel {
                id: id.into(),
                team_id: "t1".into(),
                kind: ChannelType::Open,
                total_msg_count: 5,
                total_msg_count_root: 5,
                last_post_at: 50,
                ..Default::default()
            },
        );
        s.members.insert(
            id.into(),
            ChannelMember {
                channel_id: id.into(),
                msg_count: 5,
                msg_count_root: 5,
                ..Default::default()
            },
        );
        s.team_channels
            .entry("t1".into())
            .or_default()
            .push(id.into());
    }

    fn post(id: &str, channel: &str, user: &str) -> Post {
        Post {
            id: id.into(),
            channel_id: channel.into(),
            user_id: user.into(),
            create_at: 100,
            update_at: 100,
            ..Default::default()
        }
    }

    /// The effects without notification ones, which `notify` tests cover.
    fn no_notify(fx: Vec<Effect>) -> Vec<Effect> {
        fx.into_iter()
            .filter(|e| !matches!(e, Effect::Notify(_) | Effect::NotifyUnloaded { .. }))
            .collect()
    }

    fn posted(p: Post, team_id: &str) -> WsEvent {
        WsEvent::Posted {
            post: p,
            mentions: vec!["me".into()],
            team_id: team_id.into(),
            meta: Default::default(),
        }
    }

    #[test]
    fn posted_for_unknown_dm_fetches_channel() {
        let mut s = store();
        let fx = no_notify(apply_event(&mut s, posted(post("p1", "dm1", "bob"), "")));
        assert_eq!(fx, [Effect::FetchChannel("dm1".into())]);
        assert!(!s.posts.contains_key("p1"));
        assert!(s.counted_posts.is_empty());
    }

    #[test]
    fn posted_for_unknown_channel_in_current_team_fetches_channel() {
        let mut s = store();
        let fx = no_notify(apply_event(&mut s, posted(post("p1", "new", "bob"), "t1")));
        assert_eq!(fx, [Effect::FetchChannel("new".into())]);
    }

    #[test]
    fn posted_for_other_team_refreshes_team_unreads() {
        let mut s = store();
        let fx = no_notify(apply_event(
            &mut s,
            posted(post("p1", "elsewhere", "bob"), "t2"),
        ));
        assert_eq!(fx, [Effect::RefreshTeamUnreads]);
        assert!(!s.posts.contains_key("p1"));
    }

    #[test]
    fn posted_in_known_channel_of_other_team_refreshes_team_unreads() {
        let mut s = store();
        s.channels.get_mut("c2").unwrap().team_id = "t2".into();
        let fx = no_notify(apply_event(&mut s, posted(post("p1", "c2", "bob"), "t2")));
        assert_eq!(fx, [Effect::FetchMissingUsers, Effect::RefreshTeamUnreads]);
    }

    #[test]
    fn posted_in_open_focused_channel_marks_viewed() {
        let mut s = store();
        let fx = no_notify(apply_event(&mut s, posted(post("p1", "c1", "bob"), "t1")));
        assert_eq!(
            fx,
            [Effect::FetchMissingUsers, Effect::MarkViewed("c1".into())]
        );
        assert_eq!(s.channel_posts["c1"], ["p1"]);
        assert_eq!(s.channels["c1"].total_msg_count, 6);
        assert!(!s.channel_unread("c1").unread);
        // The same post again is neither recounted nor re-marked.
        let fx = no_notify(apply_event(&mut s, posted(post("p1", "c1", "bob"), "t1")));
        assert_eq!(fx, [Effect::FetchMissingUsers]);
        assert_eq!(s.channels["c1"].total_msg_count, 6);
    }

    #[test]
    fn posted_already_in_fetched_channel_not_recounted() {
        let mut s = store();
        s.focused = false;
        // Fetched after the post was created: counts already include it.
        s.channels.get_mut("c2").unwrap().last_post_at = 100;
        s.members.get_mut("c2").unwrap().mention_count = 1;
        apply_event(&mut s, posted(post("p1", "c2", "bob"), "t1"));
        assert_eq!(s.channels["c2"].total_msg_count, 5);
        assert_eq!(s.members["c2"].mention_count, 1);
        assert_eq!(s.channel_posts["c2"], ["p1"]);
    }

    #[test]
    fn posted_by_me_in_open_channel_does_not_mark_viewed() {
        let mut s = store();
        let fx = no_notify(apply_event(&mut s, posted(post("p1", "c1", "me"), "t1")));
        assert_eq!(fx, [Effect::FetchMissingUsers]);
        // Unfocused: someone else's post stays unread and is not marked.
        s.focused = false;
        let p2 = Post {
            create_at: 101,
            ..post("p2", "c1", "bob")
        };
        let fx = no_notify(apply_event(&mut s, posted(p2, "t1")));
        assert_eq!(fx, [Effect::FetchMissingUsers]);
        assert!(s.channel_unread("c1").unread);
        assert_eq!(s.channel_unread("c1").mentions, 1);
    }

    #[test]
    fn post_edited_and_deleted_update_posts() {
        let mut s = store();
        apply_event(&mut s, posted(post("p1", "c2", "bob"), "t1"));
        let mut edited = post("p1", "c2", "bob");
        edited.update_at = 200;
        edited.message = "edited".into();
        let fx = apply_event(&mut s, WsEvent::PostEdited(edited));
        assert_eq!(fx, [Effect::FetchMissingUsers]);
        assert_eq!(s.posts["p1"].message, "edited");
        let mut deleted = post("p1", "c2", "bob");
        deleted.update_at = 300;
        deleted.delete_at = 300;
        apply_event(&mut s, WsEvent::PostDeleted(deleted));
        assert!(s.channel_posts["c2"].is_empty());
        assert_eq!(s.channels["c2"].total_msg_count, 6);
    }

    #[test]
    fn channels_viewed_clears_counts() {
        let mut s = store();
        s.focused = false;
        apply_event(&mut s, posted(post("p1", "c1", "bob"), "t1"));
        apply_event(&mut s, posted(post("p2", "c2", "bob"), "t1"));
        let fx = apply_event(
            &mut s,
            WsEvent::ChannelsViewed {
                times: HashMap::from([("c1".into(), 700), ("c2".into(), 800)]),
            },
        );
        assert!(fx.is_empty());
        assert!(!s.channel_unread("c1").unread && !s.channel_unread("c2").unread);
        assert_eq!(s.channel_unread("c1").mentions, 0);
        assert_eq!(s.members["c2"].last_viewed_at, 800);
    }

    #[test]
    fn channels_viewed_elsewhere_in_other_or_unknown_team_refreshes_team_unreads() {
        let mut s = store();
        let viewed = |id: &str| WsEvent::ChannelsViewed {
            times: HashMap::from([(id.to_string(), 700)]),
        };
        // The current team's channel, and a DM: the store has it all.
        assert!(apply_event(&mut s, viewed("c1")).is_empty());
        s.channels.insert(
            "dm".into(),
            Channel {
                id: "dm".into(),
                kind: ChannelType::Direct,
                ..Default::default()
            },
        );
        assert!(apply_event(&mut s, viewed("dm")).is_empty());
        // Another team's badge may have changed.
        assert_eq!(
            apply_event(&mut s, viewed("nope")),
            [Effect::RefreshTeamUnreads]
        );
        s.channels.insert(
            "x".into(),
            Channel {
                id: "x".into(),
                team_id: "t2".into(),
                kind: ChannelType::Open,
                ..Default::default()
            },
        );
        assert_eq!(
            apply_event(&mut s, viewed("x")),
            [Effect::RefreshTeamUnreads]
        );
    }

    fn cat(id: &str, team: &str, collapsed: bool, ids: &[&str]) -> SidebarCategory {
        SidebarCategory {
            id: id.into(),
            team_id: team.into(),
            kind: CategoryType::Custom,
            display_name: id.into(),
            collapsed,
            channel_ids: ids.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn categories_updated_replaces_in_place() {
        let mut s = store();
        s.categories.insert(
            "t1".into(),
            SidebarCategories {
                categories: vec![cat("a", "t1", false, &["c1"]), cat("b", "t1", false, &[])],
                order: vec!["a".into(), "b".into()],
            },
        );
        let fx = apply_event(
            &mut s,
            WsEvent::CategoriesUpdated(vec![cat("b", "t1", true, &["c2"])]),
        );
        assert!(fx.is_empty());
        let set = &s.categories["t1"];
        assert_eq!(set.categories[0], cat("a", "t1", false, &["c1"]));
        assert_eq!(set.categories[1], cat("b", "t1", true, &["c2"]));
        assert_eq!(set.order, ["a", "b"]);
        // A category this store has never seen needs the full list.
        let fx = apply_event(
            &mut s,
            WsEvent::CategoriesUpdated(vec![cat("new", "t1", false, &[])]),
        );
        assert_eq!(fx, [Effect::RefetchCategories("t1".into())]);
    }

    #[test]
    fn categories_changed_refetches() {
        let mut s = store();
        let fx = apply_event(
            &mut s,
            WsEvent::CategoriesChanged {
                team_id: "t1".into(),
            },
        );
        assert_eq!(fx, [Effect::RefetchCategories("t1".into())]);
    }

    #[test]
    fn channel_joined_by_me_fetches() {
        let mut s = store();
        for user in ["me", ""] {
            let fx = apply_event(
                &mut s,
                WsEvent::ChannelJoined {
                    channel_id: "new".into(),
                    user_id: user.into(),
                },
            );
            assert_eq!(fx, [Effect::FetchChannel("new".into())]);
        }
    }

    #[test]
    fn channel_joined_by_other_ignored() {
        let mut s = store();
        let fx = apply_event(
            &mut s,
            WsEvent::ChannelJoined {
                channel_id: "c1".into(),
                user_id: "bob".into(),
            },
        );
        assert!(fx.is_empty());
    }

    fn left(channel: &str, user: &str) -> WsEvent {
        WsEvent::ChannelLeft {
            channel_id: channel.into(),
            user_id: user.into(),
        }
    }

    #[test]
    fn channel_left_by_me_removes_and_reloads_if_open() {
        let mut s = store();
        assert!(apply_event(&mut s, left("c1", "bob")).is_empty());
        assert!(s.channels.contains_key("c1"));
        assert!(apply_event(&mut s, left("c2", "me")).is_empty());
        assert!(!s.channels.contains_key("c2"));
        let fx = apply_event(&mut s, left("c1", "me"));
        assert_eq!(fx, [Effect::ReloadOpenChannelElsewhere]);
        assert!(!s.channels.contains_key("c1"));
        assert_eq!(s.open_channel, None);
    }

    #[test]
    fn channel_updated_archived_removes() {
        let mut s = store();
        let renamed = Channel {
            id: "c2".into(),
            team_id: "t1".into(),
            display_name: "Renamed".into(),
            ..Default::default()
        };
        assert!(apply_event(&mut s, WsEvent::ChannelUpdated(renamed.clone())).is_empty());
        let c2 = &s.channels["c2"];
        assert_eq!(c2.display_name, "Renamed");
        // Zero counters in the event keep the stored ones.
        assert_eq!((c2.total_msg_count, c2.last_post_at), (5, 50));
        // Unknown channels are not added.
        let stray = Channel {
            id: "stray".into(),
            ..renamed.clone()
        };
        apply_event(&mut s, WsEvent::ChannelUpdated(stray));
        assert!(!s.channels.contains_key("stray"));
        // Archived: removed unless open.
        for id in ["c1", "c2"] {
            let archived = Channel {
                id: id.into(),
                delete_at: 9,
                ..renamed.clone()
            };
            assert!(apply_event(&mut s, WsEvent::ChannelUpdated(archived)).is_empty());
        }
        assert!(!s.channels.contains_key("c2"));
        assert_eq!(s.channels["c1"].delete_at, 9);
        assert_eq!(s.open_channel.as_deref(), Some("c1"));
    }

    #[test]
    fn channel_deleted_removes() {
        let mut s = store();
        let deleted = |id: &str| WsEvent::ChannelDeleted {
            channel_id: id.into(),
        };
        assert!(apply_event(&mut s, deleted("c2")).is_empty());
        assert!(!s.channels.contains_key("c2"));
        assert_eq!(
            apply_event(&mut s, deleted("c1")),
            [Effect::ReloadOpenChannelElsewhere]
        );
        assert!(!s.team_channels["t1"].contains(&"c1".to_string()));
    }

    #[test]
    fn status_changed_updates_presence() {
        let mut s = store();
        let fx = apply_event(
            &mut s,
            WsEvent::StatusChanged {
                user_id: "bob".into(),
                status: "away".into(),
            },
        );
        assert!(fx.is_empty());
        assert_eq!(s.statuses["bob"], "away");
    }

    #[test]
    fn preferences_changed_switches_crt() {
        let mut s = store();
        s.crt_server = "default_off".into();
        assert!(!s.crt_enabled());
        let fx = apply_event(
            &mut s,
            WsEvent::PreferencesChanged(vec![Preference {
                user_id: "me".into(),
                category: "display_settings".into(),
                name: "collapsed_reply_threads".into(),
                value: "on".into(),
            }]),
        );
        assert!(fx.is_empty());
        assert!(s.crt_enabled());
    }

    #[test]
    fn hello_refreshes_team_unreads_and_other_does_nothing() {
        let mut s = store();
        let hello = WsEvent::Hello {
            server_version: "11.4.0".into(),
            connection_id: "x".into(),
        };
        assert_eq!(apply_event(&mut s, hello), [Effect::RefreshTeamUnreads]);
        assert!(apply_event(&mut s, WsEvent::Other("emoji_added".into())).is_empty());
    }
}
