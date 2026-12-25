//! The interaction parts of the view: reaction chips, post actions and
//! typing lines.

use std::time::{SystemTime, UNIX_EPOCH};

use mm_api::Post;

use super::{PostItem, username};
use crate::rich::MediaKey;
use crate::settings::ReplyMode;
use crate::store::Store;

/// Names listed before the rest collapse into "N others".
const NAMED: usize = 3;

/// One reaction under a post: every reaction with the same emoji name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReactionChip {
    pub name: String,
    /// The unicode emoji.
    pub glyph: Option<String>,
    /// Set for a custom emoji. With neither set the UI shows `:name:`.
    pub custom: Option<MediaKey>,
    pub count: usize,
    pub mine: bool,
    /// The hover text.
    pub who: String,
}

/// The system clock in milliseconds since the epoch.
pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// `"You, alice and bob reacted with :smile:"`; names after the third
/// collapse into `"and N others"`. The caller puts "You" first.
pub fn reacted_by(names_you_first: &[String], emoji: &str) -> String {
    format!("{} reacted with :{emoji}:", name_list(names_you_first))
}

fn name_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        _ if names.len() <= NAMED => {
            let (last, head) = names.split_last().expect("non-empty");
            format!("{} and {last}", head.join(", "))
        }
        _ => {
            let rest = names.len() - NAMED;
            let noun = if rest == 1 { "other" } else { "others" };
            format!("{} and {rest} {noun}", names[..NAMED].join(", "))
        }
    }
}

/// `"alice is typing…"` and its plural forms; `None` for nobody.
pub fn typing_line(names: &[String]) -> Option<String> {
    if names.is_empty() {
        return None;
    }
    let verb = if names.len() == 1 { "is" } else { "are" };
    Some(format!("{} {verb} typing…", name_list(names)))
}

fn custom_key(store: &Store, p: &Post, name: &str) -> Option<MediaKey> {
    p.metadata
        .emojis
        .iter()
        .chain(store.custom_emoji.iter())
        .find(|e| e.name == name)
        .map(|e| MediaKey::Emoji(e.id.clone()))
}

/// The post's reaction chips, ordered by each name's earliest reaction.
pub(super) fn reaction_chips(store: &Store, p: &Post) -> Vec<ReactionChip> {
    let me = store.me.as_ref().map(|u| u.id.as_str());
    // (name, earliest create_at, user ids in reaction order)
    let mut groups: Vec<(&str, i64, Vec<&str>)> = Vec::new();
    for r in &p.metadata.reactions {
        match groups.iter_mut().find(|g| g.0 == r.emoji_name) {
            Some(g) => {
                g.1 = g.1.min(r.create_at);
                g.2.push(&r.user_id);
            }
            None => groups.push((&r.emoji_name, r.create_at, vec![&r.user_id])),
        }
    }
    groups.sort_by_key(|g| g.1);
    groups
        .into_iter()
        .map(|(name, _, users)| {
            let mine = me.is_some_and(|me| users.contains(&me));
            let mut names: Vec<String> = Vec::new();
            if mine {
                names.push("You".to_string());
            }
            names.extend(
                users
                    .iter()
                    .filter(|u| Some(**u) != me)
                    .map(|u| username(store, u)),
            );
            let glyph = crate::emoji::glyph(name).map(str::to_string);
            let custom = if glyph.is_none() {
                custom_key(store, p, name)
            } else {
                None
            };
            ReactionChip {
                name: name.to_string(),
                glyph,
                custom,
                count: users.len(),
                mine,
                who: reacted_by(&names, name),
            }
        })
        .collect()
}

/// The custom reaction emoji keys, in chip order.
pub(super) fn reaction_media(chips: &[ReactionChip]) -> Vec<MediaKey> {
    chips.iter().filter_map(|c| c.custom.clone()).collect()
}

impl PostItem {
    /// Every key the row can show: the body's, then the reaction chips'.
    pub fn media(&self) -> impl Iterator<Item = &MediaKey> {
        self.body.media.iter().chain(&self.reaction_media)
    }
}

/// Display names of who is typing, dropping ids with no loaded user.
fn typing_names(store: &Store, channel: &str, parent: Option<&str>) -> Vec<String> {
    store
        .typing
        .users(channel, parent)
        .iter()
        .filter_map(|id| store.users.get(id))
        .map(|u| u.username.clone())
        .collect()
}

/// The open channel's line: top-level typing, or all of it in Inline mode.
pub(super) fn channel_typing(store: &Store, mode: ReplyMode) -> Option<String> {
    let channel = store.open_channel.as_deref()?;
    let parent = (mode == ReplyMode::Collapsed).then_some("");
    typing_line(&typing_names(store, channel, parent))
}

/// The thread panel's line: typing under the open root.
pub(super) fn pane_typing(store: &Store, root_id: &str) -> Option<String> {
    let channel = &store.posts.get(root_id)?.channel_id;
    typing_line(&typing_names(store, channel, Some(root_id)))
}

/// `(can_edit, can_delete, reply_count)` for a row.
pub(super) fn post_actions(store: &Store, p: &Post) -> (bool, bool, i64) {
    let reply_count = if p.root_id.is_empty() {
        store
            .threads
            .get(&p.id)
            .map_or(p.reply_count, |t| t.reply_count)
    } else {
        0
    };
    (
        store.can_edit(p, now_ms()),
        store.can_delete(p),
        reply_count,
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use mm_api::{CustomEmoji, Reaction, User};

    use super::*;
    use crate::view::{ConnState, SessionState, ViewModel, build_view};

    fn user(id: &str, name: &str) -> User {
        User {
            id: id.into(),
            username: name.into(),
            ..Default::default()
        }
    }

    fn store(mode: ReplyMode) -> Store {
        let mut s = Store {
            open_channel: Some("c1".into()),
            crt_server: "disabled".into(),
            local_reply_mode: Some(mode),
            edit_limit_secs: -1,
            me: Some(user("me", "me")),
            ..Default::default()
        };
        for (id, name) in [("a", "alice"), ("b", "bob"), ("c", "carol")] {
            s.users.insert(id.into(), user(id, name));
        }
        s
    }

    fn post(id: &str, user: &str, root: &str) -> Post {
        Post {
            id: id.into(),
            user_id: user.into(),
            channel_id: "c1".into(),
            root_id: root.into(),
            create_at: 10,
            update_at: 10,
            message: id.into(),
            ..Default::default()
        }
    }

    fn react(user: &str, post: &str, name: &str, at: i64) -> Reaction {
        Reaction {
            user_id: user.into(),
            post_id: post.into(),
            emoji_name: name.into(),
            create_at: at,
            ..Default::default()
        }
    }

    fn view(s: &Store) -> ViewModel {
        build_view(
            s,
            &SessionState::Starting,
            &ConnState::Offline,
            None,
            Arc::default(),
        )
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn with_reactions(s: &mut Store, rs: Vec<Reaction>) {
        let mut p = post("p", "a", "");
        p.metadata.reactions = rs;
        s.upsert_post(p);
    }

    #[test]
    fn chips_group_and_order_by_first_reaction() {
        let mut s = store(ReplyMode::Collapsed);
        with_reactions(
            &mut s,
            vec![
                react("a", "p", "smile", 5),
                react("b", "p", "+1", 2),
                react("c", "p", "smile", 9),
            ],
        );
        let chips = &view(&s).posts[0].reactions;
        let names: Vec<&str> = chips.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["+1", "smile"]);
        assert_eq!(chips.iter().map(|c| c.count).collect::<Vec<_>>(), [1, 2]);
    }

    #[test]
    fn chip_mine_and_who() {
        let mut s = store(ReplyMode::Collapsed);
        with_reactions(
            &mut s,
            vec![react("a", "p", "smile", 1), react("me", "p", "smile", 2)],
        );
        let chip = &view(&s).posts[0].reactions[0];
        assert!(chip.mine);
        assert_eq!(chip.who, "You and alice reacted with :smile:");
    }

    #[test]
    fn reacted_by_caps_at_three_names() {
        let names = strs(&["You", "alice", "bob", "carol", "dave"]);
        assert_eq!(
            reacted_by(&names, "tada"),
            "You, alice, bob and 2 others reacted with :tada:"
        );
        let four = strs(&["You", "alice", "bob", "carol"]);
        assert_eq!(
            reacted_by(&four, "tada"),
            "You, alice, bob and 1 other reacted with :tada:"
        );
        assert_eq!(reacted_by(&strs(&["You"]), "x"), "You reacted with :x:");
    }

    #[test]
    fn chip_glyph_unicode_custom_or_text() {
        let mut s = store(ReplyMode::Collapsed);
        let mut p = post("p", "a", "");
        p.metadata.reactions = vec![
            react("a", "p", "+1", 1),
            react("a", "p", "partyparrot", 2),
            react("a", "p", "nosuchemoji", 3),
            react("a", "p", "stored", 4),
            react("a", "p", "thumbsup", 5),
            react("a", "p", "smiling_face_with_3_hearts", 6),
        ];
        p.metadata.emojis = vec![CustomEmoji {
            id: "e1".into(),
            name: "partyparrot".into(),
        }];
        s.upsert_post(p);
        s.set_custom_emoji(vec![CustomEmoji {
            id: "e2".into(),
            name: "stored".into(),
        }]);
        let chips = &view(&s).posts[0].reactions;
        assert_eq!(chips[0].glyph.as_deref(), Some("👍"));
        assert!(chips[0].custom.is_none());
        assert_eq!(chips[4].glyph.as_deref(), Some("👍"));
        assert_eq!(chips[5].glyph.as_deref(), Some("🥰"));
        assert_eq!(chips[1].custom, Some(MediaKey::Emoji("e1".into())));
        assert!(chips[1].glyph.is_none());
        assert!(chips[2].glyph.is_none() && chips[2].custom.is_none());
        assert_eq!(chips[3].custom, Some(MediaKey::Emoji("e2".into())));
    }

    #[test]
    fn typing_line_wording() {
        let all = ["alice", "bob", "carol", "dave", "eve"];
        let line = |n: usize| typing_line(&strs(&all[..n]));
        assert_eq!(line(0), None);
        assert_eq!(line(1).unwrap(), "alice is typing…");
        assert_eq!(line(2).unwrap(), "alice and bob are typing…");
        assert_eq!(line(3).unwrap(), "alice, bob and carol are typing…");
        assert_eq!(
            line(4).unwrap(),
            "alice, bob, carol and 1 other are typing…"
        );
        assert_eq!(
            line(5).unwrap(),
            "alice, bob, carol and 2 others are typing…"
        );
    }

    #[test]
    fn channel_typing_collapsed_vs_inline() {
        for (mode, expect) in [
            (ReplyMode::Collapsed, Some("alice is typing…")),
            (ReplyMode::Inline, Some("alice and bob are typing…")),
        ] {
            let mut s = store(mode);
            s.apply_typing("c1", "", "a");
            s.apply_typing("c1", "r1", "b");
            s.apply_typing("c2", "", "c");
            assert_eq!(view(&s).typing.as_deref(), expect);
        }
        // Unknown users are dropped.
        let mut s = store(ReplyMode::Collapsed);
        s.apply_typing("c1", "", "ghost");
        assert_eq!(view(&s).typing, None);
    }

    #[test]
    fn pane_typing_only_open_root() {
        let mut s = store(ReplyMode::Collapsed);
        s.upsert_post(post("r1", "a", ""));
        s.open_thread = Some("r1".into());
        s.apply_typing("c1", "r1", "b");
        s.apply_typing("c1", "r2", "c");
        s.apply_typing("c1", "", "a");
        let v = view(&s);
        assert_eq!(
            v.thread_pane.unwrap().typing.as_deref(),
            Some("bob is typing…")
        );
        assert_eq!(v.typing.as_deref(), Some("alice is typing…"));
    }

    #[test]
    fn edited_flag_and_actions() {
        let mut s = store(ReplyMode::Collapsed);
        let mut mine = post("m", "me", "");
        mine.edit_at = 99;
        s.upsert_post(mine);
        let mut theirs = post("t", "a", "");
        theirs.create_at = 20;
        theirs.edit_at = 5;
        s.upsert_post(theirs);
        let v = view(&s);
        let (m, t) = (&v.posts[0], &v.posts[1]);
        assert!(m.edited && m.can_edit && m.can_delete);
        assert!(t.edited && !t.can_edit && !t.can_delete);
        assert_eq!(m.reply_count, 0);
    }

    #[test]
    fn reply_count_for_roots() {
        let mut s = store(ReplyMode::Collapsed);
        s.upsert_post(Post {
            reply_count: 3,
            ..post("r", "me", "")
        });
        assert_eq!(view(&s).posts[0].reply_count, 3);
    }

    #[test]
    fn view_carries_quick_reactions_and_custom_emoji() {
        let mut s = store(ReplyMode::Collapsed);
        s.set_custom_emoji(vec![CustomEmoji {
            id: "e".into(),
            name: "x".into(),
        }]);
        let v = view(&s);
        assert_eq!(v.quick_reactions, ["+1", "smile", "white_check_mark"]);
        assert!(Arc::ptr_eq(&v.custom_emoji, &s.custom_emoji));
    }

    #[test]
    fn view_lists_every_recent_emoji_in_order() {
        let mut s = store(ReplyMode::Collapsed);
        for name in ["a", "b", "c", "d", "e"] {
            s.note_recent_emoji(name);
        }
        let v = view(&s);
        assert_eq!(v.recent_emoji, ["e", "d", "c", "b", "a"]);
        assert_eq!(v.quick_reactions, ["e", "d", "c"]);
    }

    #[test]
    fn custom_reaction_media_key_in_post_keys() {
        let mut s = store(ReplyMode::Collapsed);
        let mut p = post("p", "a", "");
        p.message = "![x](https://e.com/i.png)".into();
        p.metadata.reactions = vec![react("a", "p", "partyparrot", 1), react("a", "p", "+1", 2)];
        p.metadata.emojis = vec![CustomEmoji {
            id: "e1".into(),
            name: "partyparrot".into(),
        }];
        s.upsert_post(p);
        let v = view(&s);
        let item = &v.posts[0];
        let keys: Vec<&MediaKey> = item.media().collect();
        assert_eq!(
            keys,
            [
                &MediaKey::External("https://e.com/i.png".into()),
                &MediaKey::Emoji("e1".into())
            ]
        );
        assert!(Arc::ptr_eq(&item.body, &s.rich["p"]));
    }
}
