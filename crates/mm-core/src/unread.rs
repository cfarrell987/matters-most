//! Reply mode, and unread, mention and mute rules over the store (CRT-aware).

use mm_api::Post;

use crate::settings::{ModeScope, ReplyMode};
use crate::store::Store;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Unread {
    pub unread: bool,
    pub mentions: i64,
}

impl Store {
    /// The reply mode in effect: the account preference where the server
    /// lets the user choose, else this app's local choice, else the server's
    /// default.
    pub fn reply_mode(&self) -> ReplyMode {
        let pref = self
            .preferences
            .get(&(
                "display_settings".to_string(),
                "collapsed_reply_threads".to_string(),
            ))
            .map(String::as_str);
        let collapsed = match self.crt_server.as_str() {
            "default_on" => pref != Some("off"),
            "default_off" => pref == Some("on"),
            "always_on" => return self.local_reply_mode.unwrap_or(ReplyMode::Collapsed),
            _ => return self.local_reply_mode.unwrap_or(ReplyMode::Inline),
        };
        if collapsed {
            ReplyMode::Collapsed
        } else {
            ReplyMode::Inline
        }
    }

    /// Where a change of reply mode is stored.
    pub fn reply_mode_scope(&self) -> ModeScope {
        match self.crt_server.as_str() {
            "default_on" | "default_off" => ModeScope::Account,
            _ => ModeScope::ThisApp,
        }
    }

    /// Whether collapsed reply threads are in effect for the user.
    pub fn crt_enabled(&self) -> bool {
        self.reply_mode() == ReplyMode::Collapsed
    }

    /// Updates the channel and member counters for a post that just arrived.
    /// Call once per post id, in addition to `upsert_post`.
    pub fn apply_posted(&mut self, post: &Post, mentions: &[String]) {
        if !self.counted_posts.insert(post.id.clone()) {
            return;
        }
        let me = self.me.as_ref().map(|m| m.id.clone()).unwrap_or_default();
        let is_root = post.root_id.is_empty();
        let Some(channel) = self.channels.get_mut(&post.channel_id) else {
            return;
        };
        channel.total_msg_count += 1;
        channel.last_post_at = channel.last_post_at.max(post.create_at);
        if is_root {
            channel.total_msg_count_root += 1;
            channel.last_root_post_at = channel.last_root_post_at.max(post.create_at);
        }
        let (total, total_root) = (channel.total_msg_count, channel.total_msg_count_root);
        let viewing =
            self.focused && self.open_channel.as_deref() == Some(post.channel_id.as_str());
        let Some(member) = self.members.get_mut(&post.channel_id) else {
            return;
        };
        if (!me.is_empty() && post.user_id == me) || viewing {
            member.msg_count = total;
            member.msg_count_root = total_root;
            member.mention_count = 0;
            member.mention_count_root = 0;
            member.last_viewed_at = post.create_at;
        } else if !me.is_empty() && mentions.contains(&me) {
            member.mention_count += 1;
            if is_root {
                member.mention_count_root += 1;
            }
        }
    }

    /// Marks a channel as read at `at`. Ignored without a member record.
    pub fn apply_viewed(&mut self, channel_id: &str, at: i64) {
        let Some(channel) = self.channels.get(channel_id) else {
            return;
        };
        let (total, total_root) = (channel.total_msg_count, channel.total_msg_count_root);
        let Some(member) = self.members.get_mut(channel_id) else {
            return;
        };
        member.last_viewed_at = at;
        member.msg_count = total;
        member.msg_count_root = total_root;
        member.mention_count = 0;
        member.mention_count_root = 0;
    }

    pub fn channel_unread(&self, channel_id: &str) -> Unread {
        let (Some(channel), Some(member)) =
            (self.channels.get(channel_id), self.members.get(channel_id))
        else {
            return Unread::default();
        };
        if self.crt_enabled() {
            Unread {
                unread: channel.total_msg_count_root - member.msg_count_root > 0,
                mentions: member.mention_count_root,
            }
        } else {
            Unread {
                unread: channel.total_msg_count - member.msg_count > 0,
                mentions: member.mention_count,
            }
        }
    }

    pub fn is_muted(&self, channel_id: &str) -> bool {
        if self
            .members
            .get(channel_id)
            .is_some_and(|m| m.notify_props.mark_unread == "mention")
        {
            return true;
        }
        self.categories.values().any(|set| {
            set.categories
                .iter()
                .any(|c| c.muted && c.channel_ids.iter().any(|id| id == channel_id))
        })
    }
}

#[cfg(test)]
mod tests {
    use mm_api::{Channel, ChannelMember, ChannelType, SidebarCategories, SidebarCategory, User};

    use super::*;

    /// Channel "c1" with 5 messages (3 roots), all read; me = "me"; open + focused off.
    fn store() -> Store {
        let mut s = Store {
            me: Some(User {
                id: "me".into(),
                ..Default::default()
            }),
            crt_server: "always_on".into(),
            ..Default::default()
        };
        s.channels.insert(
            "c1".into(),
            Channel {
                id: "c1".into(),
                kind: ChannelType::Open,
                total_msg_count: 5,
                total_msg_count_root: 3,
                ..Default::default()
            },
        );
        s.members.insert(
            "c1".into(),
            ChannelMember {
                channel_id: "c1".into(),
                msg_count: 5,
                msg_count_root: 3,
                ..Default::default()
            },
        );
        s
    }

    fn post(id: &str, user: &str, root: &str) -> Post {
        Post {
            id: id.into(),
            channel_id: "c1".into(),
            user_id: user.into(),
            root_id: root.into(),
            create_at: 100,
            ..Default::default()
        }
    }

    fn me_mentioned() -> Vec<String> {
        vec!["me".to_string()]
    }

    #[test]
    fn crt_resolution_table() {
        let cases = [
            ("always_on", None, true),
            ("always_on", Some("off"), true),
            ("always_on", Some("on"), true),
            ("disabled", None, false),
            ("disabled", Some("off"), false),
            ("disabled", Some("on"), false),
            ("default_on", None, true),
            ("default_on", Some("off"), false),
            ("default_on", Some("on"), true),
            ("default_off", None, false),
            ("default_off", Some("off"), false),
            ("default_off", Some("on"), true),
            ("", Some("on"), false),
            ("bogus", None, false),
        ];
        for (server, pref, want) in cases {
            let mut s = Store {
                crt_server: server.into(),
                ..Default::default()
            };
            if let Some(v) = pref {
                s.preferences.insert(
                    ("display_settings".into(), "collapsed_reply_threads".into()),
                    v.into(),
                );
            }
            assert_eq!(s.crt_enabled(), want, "{server} / {pref:?}");
        }
    }

    #[test]
    fn reply_mode_resolution_table() {
        use crate::settings::ReplyMode::{Collapsed, Inline};
        let cases = [
            ("always_on", None, None, Collapsed),
            ("always_on", None, Some(Inline), Inline),
            ("always_on", Some("off"), None, Collapsed),
            ("always_on", Some("off"), Some(Collapsed), Collapsed),
            ("disabled", None, Some(Collapsed), Collapsed),
            ("disabled", None, None, Inline),
            ("disabled", Some("on"), None, Inline),
            ("default_on", Some("off"), Some(Collapsed), Inline),
            ("default_on", None, Some(Inline), Collapsed),
            ("default_on", Some("on"), None, Collapsed),
            ("default_off", Some("on"), None, Collapsed),
            ("default_off", None, Some(Collapsed), Inline),
            ("default_off", Some("off"), None, Inline),
            ("", None, None, Inline),
            ("", None, Some(Collapsed), Collapsed),
            ("bogus", Some("on"), None, Inline),
        ];
        for (server, pref, local, want) in cases {
            let mut s = Store {
                crt_server: server.into(),
                local_reply_mode: local,
                ..Default::default()
            };
            if let Some(v) = pref {
                s.preferences.insert(
                    ("display_settings".into(), "collapsed_reply_threads".into()),
                    v.into(),
                );
            }
            assert_eq!(s.reply_mode(), want, "{server} / {pref:?} / {local:?}");
            assert_eq!(
                s.crt_enabled(),
                want == Collapsed,
                "{server} / {pref:?} / {local:?}"
            );
        }
    }

    #[test]
    fn inline_under_always_on_uses_full_counts() {
        let mut s = store();
        s.local_reply_mode = Some(crate::settings::ReplyMode::Inline);
        s.focused = false;
        s.apply_posted(&post("p1", "bob", "root1"), &[]);
        assert_eq!(
            s.channel_unread("c1"),
            Unread {
                unread: true,
                mentions: 0
            }
        );
        s.apply_posted(&post("p2", "bob", "root1"), &me_mentioned());
        assert_eq!(
            s.channel_unread("c1"),
            Unread {
                unread: true,
                mentions: 1
            }
        );
        // The same store in Collapsed mode ignores both replies.
        s.local_reply_mode = None;
        assert_eq!(s.channel_unread("c1"), Unread::default());
    }

    #[test]
    fn reply_mode_scope_by_server() {
        use crate::settings::ModeScope::{Account, ThisApp};
        for (server, want) in [
            ("default_on", Account),
            ("default_off", Account),
            ("always_on", ThisApp),
            ("disabled", ThisApp),
            ("", ThisApp),
            ("bogus", ThisApp),
        ] {
            let s = Store {
                crt_server: server.into(),
                ..Default::default()
            };
            assert_eq!(s.reply_mode_scope(), want, "{server}");
        }
    }

    #[test]
    fn unread_uses_root_counts_under_crt() {
        let mut s = store();
        s.channels.get_mut("c1").unwrap().total_msg_count_root = 4;
        let m = s.members.get_mut("c1").unwrap();
        m.mention_count_root = 2;
        m.mention_count = 7;
        assert_eq!(
            s.channel_unread("c1"),
            Unread {
                unread: true,
                mentions: 2
            }
        );
    }

    #[test]
    fn unread_uses_plain_counts_without_crt() {
        let mut s = store();
        s.crt_server = "disabled".into();
        s.channels.get_mut("c1").unwrap().total_msg_count = 6;
        let m = s.members.get_mut("c1").unwrap();
        m.mention_count_root = 2;
        m.mention_count = 7;
        assert_eq!(
            s.channel_unread("c1"),
            Unread {
                unread: true,
                mentions: 7
            }
        );
        assert_eq!(s.channel_unread("missing"), Unread::default());
    }

    #[test]
    fn own_post_does_not_mark_unread() {
        let mut s = store();
        s.focused = false;
        s.apply_posted(&post("p1", "me", ""), &me_mentioned());
        assert_eq!(s.channel_unread("c1"), Unread::default());
        assert_eq!(s.channels["c1"].total_msg_count, 6);
        assert_eq!(s.members["c1"].last_viewed_at, 100);
    }

    #[test]
    fn mention_increments_mentions() {
        let mut s = store();
        s.apply_posted(&post("p1", "bob", ""), &me_mentioned());
        let m = &s.members["c1"];
        assert_eq!((m.mention_count, m.mention_count_root), (1, 1));
        assert_eq!(
            s.channel_unread("c1"),
            Unread {
                unread: true,
                mentions: 1
            }
        );
        s.apply_posted(&post("p2", "bob", ""), &[]);
        assert_eq!(s.channel_unread("c1").mentions, 1);
    }

    #[test]
    fn reply_under_crt_does_not_mark_channel_unread() {
        let mut s = store();
        s.apply_posted(&post("p1", "bob", "root1"), &me_mentioned());
        assert_eq!(s.channel_unread("c1"), Unread::default());
        assert_eq!(s.members["c1"].mention_count, 1);
        assert_eq!(s.members["c1"].mention_count_root, 0);
        assert_eq!(s.channels["c1"].total_msg_count_root, 3);
    }

    #[test]
    fn reply_without_crt_marks_unread() {
        let mut s = store();
        s.crt_server = "disabled".into();
        s.apply_posted(&post("p1", "bob", "root1"), &me_mentioned());
        assert_eq!(
            s.channel_unread("c1"),
            Unread {
                unread: true,
                mentions: 1
            }
        );
    }

    #[test]
    fn post_in_open_focused_channel_is_read() {
        let mut s = store();
        s.open_channel = Some("c1".into());
        s.focused = true;
        s.apply_posted(&post("p1", "bob", ""), &me_mentioned());
        assert_eq!(s.channel_unread("c1"), Unread::default());
        assert_eq!(s.members["c1"].last_viewed_at, 100);
    }

    #[test]
    fn post_in_open_unfocused_channel_is_unread() {
        let mut s = store();
        s.open_channel = Some("c1".into());
        s.focused = false;
        s.apply_posted(&post("p1", "bob", ""), &[]);
        assert!(s.channel_unread("c1").unread);
    }

    #[test]
    fn apply_posted_twice_counts_once() {
        let mut s = store();
        let p = post("p1", "bob", "");
        s.apply_posted(&p, &me_mentioned());
        s.apply_posted(&p, &me_mentioned());
        assert_eq!(s.channels["c1"].total_msg_count, 6);
        assert_eq!(s.members["c1"].mention_count, 1);
    }

    #[test]
    fn apply_viewed_clears_counts() {
        let mut s = store();
        s.apply_posted(&post("p1", "bob", ""), &me_mentioned());
        s.apply_viewed("c1", 555);
        assert_eq!(s.channel_unread("c1"), Unread::default());
        let m = &s.members["c1"];
        assert_eq!(
            (m.last_viewed_at, m.mention_count, m.mention_count_root),
            (555, 0, 0)
        );
        s.apply_viewed("nope", 1);
    }

    #[test]
    fn muted_by_mark_unread_mention() {
        let mut s = store();
        assert!(!s.is_muted("c1"));
        s.members.get_mut("c1").unwrap().notify_props.mark_unread = "mention".into();
        assert!(s.is_muted("c1"));
    }

    #[test]
    fn muted_by_category() {
        let mut s = store();
        s.categories.insert(
            "t1".into(),
            SidebarCategories {
                categories: vec![SidebarCategory {
                    muted: true,
                    channel_ids: vec!["c1".into()],
                    ..Default::default()
                }],
                order: vec![],
            },
        );
        assert!(s.is_muted("c1"));
        assert!(!s.is_muted("c2"));
    }
}
