//! The immutable snapshot the UI renders.

use std::collections::HashMap;
use std::sync::Arc;

use mm_api::{ChannelType, CustomEmoji, Post};

use crate::media::MediaState;
use crate::rich::{MediaKey, RichPost};
use crate::settings::{ModeScope, ReplyMode};
use crate::sidebar::{
    Presence, SidebarSection, build_sidebar, current_team_badge, other_team_badge,
};
use crate::store::Store;

mod interactions;
mod threads;
pub use interactions::{ReactionChip, reacted_by, typing_line};
use interactions::{channel_typing, post_actions, reaction_chips, reaction_media};
pub use threads::*;
use threads::{reply_context, thread_pane, thread_summary, threads_entry, threads_view};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionState {
    Starting,
    LoggedOut { notice: Option<String> },
    MfaNeeded,
    LoggingIn,
    LoggedIn { username: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnState {
    Offline,
    Connecting,
    Connected,
    Reconnecting { attempt: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamItem {
    pub id: String,
    pub display_name: String,
    pub unread: bool,
    pub mentions: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelItem {
    pub id: String,
    pub label: String,
    pub kind: ChannelType,
    pub unread: bool,
    pub mentions: i64,
    pub muted: bool,
    pub presence: Option<Presence>,
}

/// Posts closer than this by the same author share a header.
pub(crate) const CONTINUATION_MS: i64 = 300_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostItem {
    pub id: String,
    pub author: String,
    pub create_at: i64,
    pub body: Arc<RichPost>,
    /// Same author as the previous post, both non-system, under 5 minutes
    /// apart: the row may drop its header.
    pub continuation: bool,
    pub is_system: bool,
    /// The root this post replies to; empty for a root.
    pub root_id: String,
    /// Collapsed mode: the summary under a root that has replies.
    pub thread: Option<ThreadSummary>,
    /// Inline mode: what a reply answers.
    pub reply_to: Option<ReplyContext>,
    pub reactions: Vec<ReactionChip>,
    pub reaction_media: Vec<MediaKey>,
    pub edited: bool,
    pub can_edit: bool,
    pub can_delete: bool,
    /// A root's known reply count, for the delete prompt; 0 for replies.
    pub reply_count: i64,
    /// The raw text, for the inline editor.
    pub message: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ViewModel {
    pub session: SessionState,
    pub connection: ConnState,
    pub teams: Vec<TeamItem>,
    pub current_team: Option<String>,
    pub sections: Vec<SidebarSection>,
    pub open_channel: Option<String>,
    pub posts: Vec<PostItem>,
    pub error: Option<String>,
    /// Server URL to prefill on the login form (set by the engine).
    pub last_server: Option<String>,
    /// Fetched images by key (set by the engine); a shared snapshot.
    pub media: Arc<HashMap<MediaKey, MediaState>>,
    /// The signed-in user's username; empty when signed out.
    pub me_username: String,
    pub reply_mode: ReplyMode,
    pub reply_mode_scope: ModeScope,
    /// The thread shown in the side pane.
    pub thread_pane: Option<ThreadPane>,
    /// The Threads inbox, shown in place of the channel.
    pub threads_view: Option<ThreadsView>,
    /// The sidebar's Threads entry: Collapsed mode with an inbox only.
    pub threads_entry: Option<ThreadsEntry>,
    /// Who is typing in the open channel.
    pub typing: Option<String>,
    pub quick_reactions: Vec<String>,
    pub recent_emoji: Vec<String>,
    pub custom_emoji: Arc<Vec<CustomEmoji>>,
}

/// Builds a snapshot from the store and the shared `media` snapshot. Posts
/// are those of the open channel, in order, replies included.
pub fn build_view(
    store: &Store,
    session: &SessionState,
    conn: &ConnState,
    error: Option<&str>,
    media: Arc<HashMap<MediaKey, MediaState>>,
) -> ViewModel {
    let sections = store
        .current_team
        .as_deref()
        .map(|team| build_sidebar(store, team))
        .unwrap_or_default();
    let teams = store
        .teams
        .iter()
        .map(|t| {
            let (unread, mentions) = if store.current_team.as_deref() == Some(t.id.as_str()) {
                current_team_badge(&sections)
            } else {
                other_team_badge(store, &t.id)
            };
            TeamItem {
                id: t.id.clone(),
                display_name: t.display_name.clone(),
                unread,
                mentions,
            }
        })
        .collect();
    let mode = store.reply_mode();
    let collapsed = mode == ReplyMode::Collapsed;
    let ids = store
        .open_channel
        .as_ref()
        .and_then(|c| store.channel_posts.get(c));
    let posts = post_rows(store, ids.into_iter().flatten().map(String::as_str), mode);
    ViewModel {
        session: session.clone(),
        connection: conn.clone(),
        teams,
        current_team: store.current_team.clone(),
        sections,
        open_channel: store.open_channel.clone(),
        posts,
        error: error.map(str::to_string),
        last_server: None,
        media,
        me_username: store
            .me
            .as_ref()
            .map(|u| u.username.clone())
            .unwrap_or_default(),
        reply_mode: mode,
        reply_mode_scope: store.reply_mode_scope(),
        thread_pane: thread_pane(store),
        threads_view: threads_view(store, collapsed),
        threads_entry: threads_entry(store, collapsed),
        typing: channel_typing(store, mode),
        quick_reactions: store.quick_reactions(),
        recent_emoji: store.recent_emoji_names(),
        custom_emoji: Arc::clone(&store.custom_emoji),
    }
}

/// Rows for the given post ids, in order. Collapsed mode leaves replies out
/// (they live in the thread pane) and summarises roots; Inline mode shows
/// replies with a reference to their root. Grouping looks only at the rows
/// that are shown.
pub(crate) fn post_rows<'a>(
    store: &Store,
    ids: impl Iterator<Item = &'a str>,
    mode: ReplyMode,
) -> Vec<PostItem> {
    let mut rows: Vec<PostItem> = Vec::new();
    let mut prev: Option<(&str, i64, bool)> = None;
    for p in ids.filter_map(|id| store.posts.get(id)) {
        if mode == ReplyMode::Collapsed && !p.root_id.is_empty() {
            continue;
        }
        let is_system = p.kind.starts_with("system_");
        let continuation = prev.is_some_and(|(user, at, prev_system)| {
            !is_system && !prev_system && user == p.user_id && p.create_at - at < CONTINUATION_MS
        });
        prev = Some((p.user_id.as_str(), p.create_at, is_system));
        let Some(mut item) = post_item(store, p, continuation) else {
            continue;
        };
        match mode {
            ReplyMode::Collapsed => item.thread = thread_summary(store, &p.id),
            ReplyMode::Inline => item.reply_to = reply_context(store, p),
        }
        rows.push(item);
    }
    rows
}

/// A row without thread decoration; `None` while the post has no parsed body.
pub(crate) fn post_item(store: &Store, p: &Post, continuation: bool) -> Option<PostItem> {
    let reactions = reaction_chips(store, p);
    let (can_edit, can_delete, reply_count) = post_actions(store, p);
    Some(PostItem {
        id: p.id.clone(),
        author: username(store, &p.user_id),
        create_at: p.create_at,
        body: Arc::clone(store.rich.get(&p.id)?),
        continuation,
        is_system: p.kind.starts_with("system_"),
        root_id: p.root_id.clone(),
        thread: None,
        reply_to: None,
        reaction_media: reaction_media(&reactions),
        reactions,
        edited: p.edit_at > 0,
        can_edit,
        can_delete,
        reply_count,
        message: p.message.clone(),
    })
}

pub(crate) fn username(store: &Store, user_id: &str) -> String {
    store
        .users
        .get(user_id)
        .map_or_else(|| "…".to_string(), |u| u.username.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::threads::Inbox;
    use mm_api::{Channel, Post, User};

    #[test]
    fn build_view_shows_open_channel_posts_with_authors() {
        let mut store = Store {
            current_team: Some("t1".into()),
            ..Default::default()
        };
        store.users.insert(
            "u1".into(),
            User {
                id: "u1".into(),
                username: "alice".into(),
                ..Default::default()
            },
        );
        store.set_channels(
            "t1",
            vec![Channel {
                id: "c1".into(),
                team_id: "t1".into(),
                display_name: "Town Square".into(),
                ..Default::default()
            }],
        );
        store.open_channel = Some("c1".into());
        let post = |id: &str, user: &str, at: i64, kind: &str| Post {
            id: id.into(),
            user_id: user.into(),
            channel_id: "c1".into(),
            create_at: at,
            update_at: at,
            message: format!("msg {id}"),
            kind: kind.into(),
            ..Default::default()
        };
        store.upsert_post(post("p2", "ghost", 20, "system_join_channel"));
        store.upsert_post(post("p1", "u1", 10, ""));

        let view = build_view(
            &store,
            &SessionState::LoggedIn {
                username: "me".into(),
            },
            &ConnState::Connected,
            Some("oops"),
            Arc::default(),
        );
        assert_eq!(view.error.as_deref(), Some("oops"));
        assert_eq!(
            view.sections
                .iter()
                .map(|s| s.channels.len())
                .sum::<usize>(),
            1
        );
        assert_eq!(view.sections[0].channels[0].label, "Town Square");
        assert_eq!(view.posts.len(), 2);
        assert_eq!(view.posts[0].id, "p1");
        assert_eq!(view.posts[0].author, "alice");
        assert!(!view.posts[0].is_system);
        assert_eq!(view.posts[1].author, "…");
        assert!(view.posts[1].is_system);
    }

    fn view_of(posts: Vec<Post>) -> ViewModel {
        let mut store = Store {
            open_channel: Some("c1".into()),
            ..Default::default()
        };
        for p in posts {
            store.upsert_post(p);
        }
        build_view(
            &store,
            &SessionState::Starting,
            &ConnState::Offline,
            None,
            Arc::default(),
        )
    }

    fn post_at(id: &str, user: &str, at: i64, kind: &str) -> Post {
        Post {
            id: id.into(),
            user_id: user.into(),
            channel_id: "c1".into(),
            create_at: at,
            update_at: at,
            message: id.into(),
            kind: kind.into(),
            ..Default::default()
        }
    }

    #[test]
    fn continuation_rules() {
        let view = view_of(vec![
            post_at("a", "u1", 1_000, ""),
            post_at("b", "u1", 2_000, ""),
            post_at("c", "u1", 2_000 + 299_999, ""),
            post_at("d", "u1", 2_000 + 299_999 + 300_000, ""),
            post_at("e", "u2", 2_000 + 299_999 + 300_001, ""),
            post_at("f", "u2", 2_000 + 299_999 + 300_002, "system_join_channel"),
            post_at("g", "u2", 2_000 + 299_999 + 300_003, ""),
        ]);
        let flags: Vec<bool> = view.posts.iter().map(|p| p.continuation).collect();
        assert_eq!(flags, [false, true, true, false, false, false, false]);
    }

    #[test]
    fn continuation_false_at_exactly_five_minutes() {
        let view = view_of(vec![
            post_at("a", "u1", 0, ""),
            post_at("b", "u1", 300_000, ""),
        ]);
        assert!(!view.posts[1].continuation);
    }

    #[test]
    fn build_view_does_not_reparse() {
        let mut store = Store {
            open_channel: Some("c1".into()),
            ..Default::default()
        };
        store.upsert_post(post_at("a", "u1", 1, ""));
        let build = || {
            build_view(
                &store,
                &SessionState::Starting,
                &ConnState::Offline,
                None,
                Arc::default(),
            )
        };
        let (one, two) = (build(), build());
        assert!(Arc::ptr_eq(&one.posts[0].body, &two.posts[0].body));
        assert!(Arc::ptr_eq(&one.posts[0].body, &store.rich["a"]));
    }

    #[test]
    fn build_view_shares_the_media_snapshot() {
        let store = Store::default();
        let media: Arc<HashMap<MediaKey, MediaState>> = Arc::default();
        let view = build_view(
            &store,
            &SessionState::Starting,
            &ConnState::Offline,
            None,
            Arc::clone(&media),
        );
        assert!(Arc::ptr_eq(&view.media, &media));
    }

    #[test]
    fn post_item_carries_media_keys() {
        let mut with_image = post_at("a", "u1", 1, "");
        with_image.message = "![x](https://e.com/i.png)".into();
        let view = view_of(vec![with_image, post_at("b", "u1", 2, "")]);
        assert_eq!(
            view.posts[0].body.media,
            [MediaKey::External("https://e.com/i.png".into())]
        );
        assert!(view.posts[1].body.media.is_empty());
    }

    #[test]
    fn unknown_channels_are_not_listed() {
        let mut store = Store {
            current_team: Some("t1".into()),
            ..Default::default()
        };
        let channel = |id: &str, kind| Channel {
            id: id.into(),
            team_id: "t1".into(),
            display_name: id.into(),
            kind,
            ..Default::default()
        };
        store.set_channels(
            "t1",
            vec![
                channel("a", ChannelType::Open),
                channel("weird", ChannelType::Unknown),
            ],
        );
        let view = build_view(
            &store,
            &SessionState::Starting,
            &ConnState::Offline,
            None,
            Arc::default(),
        );
        let ids: Vec<&str> = view
            .sections
            .iter()
            .flat_map(|s| &s.channels)
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(ids, ["a"]);
    }

    fn mode_store(mode: ReplyMode) -> Store {
        let mut store = Store {
            open_channel: Some("c1".into()),
            crt_server: "disabled".into(),
            local_reply_mode: Some(mode),
            ..Default::default()
        };
        for (id, name) in [("u1", "alice"), ("u2", "bob"), ("u3", "cy"), ("u4", "di")] {
            store.users.insert(
                id.into(),
                mm_api::User {
                    id: id.into(),
                    username: name.into(),
                    ..Default::default()
                },
            );
        }
        store
    }

    fn reply(id: &str, user: &str, at: i64, root: &str) -> Post {
        Post {
            root_id: root.into(),
            ..post_at(id, user, at, "")
        }
    }

    fn view_for(store: &Store) -> ViewModel {
        build_view(
            store,
            &SessionState::Starting,
            &ConnState::Offline,
            None,
            Arc::default(),
        )
    }

    #[test]
    fn collapsed_hides_replies_and_summarises_root() {
        let mut store = mode_store(ReplyMode::Collapsed);
        store.upsert_post(Post {
            reply_count: 2,
            last_reply_at: 30,
            ..post_at("r", "u1", 10, "")
        });
        store.apply_thread_fields(&store.posts["r"].clone());
        store.upsert_post(reply("a", "u2", 20, "r"));
        store.upsert_post(reply("b", "u3", 30, "r"));
        store.apply_reply(&reply("b", "u3", 30, "r"), 0);
        store.threads.get_mut("r").unwrap().participants = vec!["u3".into(), "u2".into()];
        store.threads.get_mut("r").unwrap().unread_replies = 1;
        store.threads.get_mut("r").unwrap().unread_mentions = 1;
        let view = view_for(&store);
        assert_eq!(view.reply_mode, ReplyMode::Collapsed);
        assert_eq!(view.reply_mode_scope, ModeScope::ThisApp);
        assert_eq!(view.posts.len(), 1);
        let summary = view.posts[0].thread.clone().unwrap();
        assert_eq!(summary.reply_count, 2);
        assert_eq!(summary.participants, ["cy", "bob"]);
        assert_eq!(summary.last_reply_at, 30);
        assert!(summary.unread);
        assert_eq!(summary.mentions, 1);
        assert!(view.posts[0].reply_to.is_none());
    }

    #[test]
    fn inline_shows_replies_with_reply_context() {
        let mut store = mode_store(ReplyMode::Inline);
        let mut root = post_at("r", "u1", 10, "");
        root.message = "line one\n  line   two ".into();
        store.upsert_post(root);
        store.upsert_post(reply("a", "u2", 20, "r"));
        let view = view_for(&store);
        assert_eq!(view.posts.len(), 2);
        assert!(view.posts[0].thread.is_none());
        assert_eq!(view.posts[1].root_id, "r");
        assert_eq!(
            view.posts[1].reply_to,
            Some(ReplyContext {
                root_id: "r".into(),
                root_author: Some("alice".into()),
                snippet: Some("line one line two".into()),
            })
        );
    }

    #[test]
    fn inline_reply_to_unloaded_root_has_empty_context() {
        let mut store = mode_store(ReplyMode::Inline);
        store.upsert_post(reply("a", "u2", 20, "old"));
        let view = view_for(&store);
        assert_eq!(
            view.posts[0].reply_to,
            Some(ReplyContext {
                root_id: "old".into(),
                root_author: None,
                snippet: None,
            })
        );
    }

    #[test]
    fn live_reply_in_channel_rows_is_hidden_when_collapsed() {
        let mut store = mode_store(ReplyMode::Collapsed);
        store.upsert_post(post_at("r", "u1", 10, ""));
        store.upsert_post(reply("a", "u2", 20, "r"));
        assert_eq!(view_for(&store).posts.len(), 1);
    }

    #[test]
    fn snippet_is_capped_at_eighty_characters() {
        let mut store = mode_store(ReplyMode::Inline);
        let mut root = post_at("r", "u1", 10, "");
        root.message = "é".repeat(100);
        store.upsert_post(root);
        store.upsert_post(reply("a", "u2", 20, "r"));
        let snippet = view_for(&store).posts[1].reply_to.clone().unwrap().snippet;
        assert_eq!(snippet.unwrap().chars().count(), 80);
    }

    #[test]
    fn continuation_skips_hidden_replies() {
        let mut store = mode_store(ReplyMode::Collapsed);
        store.upsert_post(post_at("a", "u1", 1_000, ""));
        store.upsert_post(reply("x", "u2", 2_000, "a"));
        store.upsert_post(post_at("b", "u1", 3_000, ""));
        let view = view_for(&store);
        let flags: Vec<bool> = view.posts.iter().map(|p| p.continuation).collect();
        assert_eq!(flags, [false, true]);
    }

    #[test]
    fn thread_pane_lists_root_then_replies_oldest_first() {
        let mut store = mode_store(ReplyMode::Collapsed);
        store.channels.insert(
            "c1".into(),
            Channel {
                id: "c1".into(),
                display_name: "Town Square".into(),
                ..Default::default()
            },
        );
        store.upsert_post(post_at("r", "u1", 10, ""));
        store.open_thread = Some("r".into());
        let pane = view_for(&store).thread_pane.unwrap();
        assert!(pane.loading);
        assert_eq!(pane.channel_label, "Town Square");
        assert_eq!(pane.channel_id.as_deref(), Some("c1"));
        assert_eq!(pane.root.unwrap().id, "r");

        store.merge_thread(
            "r",
            mm_api::PostList {
                posts: [
                    ("b".to_string(), reply("b", "u2", 40, "r")),
                    ("r".to_string(), post_at("r", "u1", 10, "")),
                    ("a".to_string(), reply("a", "u2", 20, "r")),
                ]
                .into_iter()
                .collect(),
                ..Default::default()
            },
        );
        store.threads.entry("r".into()).or_default().following = Some(true);
        let pane = view_for(&store).thread_pane.unwrap();
        assert!(!pane.loading);
        assert_eq!(pane.following, Some(true));
        let ids: Vec<&str> = pane.replies.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["a", "b"]);
        assert!(!pane.replies[0].continuation);
        assert!(pane.replies[1].continuation);
        assert!(pane.replies.iter().all(|p| p.thread.is_none()));
        // The pane's replies stay out of the collapsed channel rows.
        assert_eq!(view_for(&store).posts.len(), 1);
    }

    #[test]
    fn threads_entry_absent_in_inline_mode_and_when_unavailable() {
        let inbox = Inbox {
            available: true,
            total_unread_threads: 2,
            total_unread_mentions: 5,
            ..Default::default()
        };
        let mut store = mode_store(ReplyMode::Collapsed);
        assert!(view_for(&store).threads_entry.is_none());
        store.inbox = Some(inbox.clone());
        store.threads_view = true;
        assert_eq!(
            view_for(&store).threads_entry,
            Some(ThreadsEntry {
                unread: true,
                mentions: 5,
                selected: true,
            })
        );
        store.inbox.as_mut().unwrap().available = false;
        let view = view_for(&store);
        assert!(view.threads_entry.is_none() && view.threads_view.is_none());
        let mut store = mode_store(ReplyMode::Inline);
        store.inbox = Some(inbox);
        store.threads_view = true;
        let view = view_for(&store);
        assert!(view.threads_entry.is_none() && view.threads_view.is_none());
    }

    #[test]
    fn threads_view_items_follow_inbox_order() {
        let mut store = mode_store(ReplyMode::Collapsed);
        store.upsert_post(post_at("r1", "u1", 10, ""));
        store.upsert_post(post_at("r2", "u2", 20, ""));
        for (id, last) in [("r1", 90), ("r2", 80)] {
            let info = store.threads.entry(id.into()).or_default();
            info.reply_count = 3;
            info.last_reply_at = last;
            info.unread_replies = i64::from(id == "r2");
            info.participants = vec!["u2".into()];
        }
        store.inbox = Some(Inbox {
            available: true,
            order: vec!["r1".into(), "r2".into(), "gone".into()],
            ..Default::default()
        });
        store.threads_view = true;
        let view = view_for(&store).threads_view.unwrap();
        assert!(view.has_more);
        let ids: Vec<&str> = view.items.iter().map(|i| i.root_id.as_str()).collect();
        assert_eq!(ids, ["r1", "r2", "gone"]);
        assert_eq!(view.items[0].author, "alice");
        assert_eq!(view.items[0].snippet, "r1");
        assert_eq!(view.items[0].participants, ["bob"]);
        assert!(!view.items[0].unread && view.items[1].unread);
        assert_eq!(view.items[2].author, "…");
        store.threads_view = false;
        assert!(view_for(&store).threads_view.is_none());
    }

    #[test]
    fn summary_participants_capped_at_three_usernames() {
        let mut store = mode_store(ReplyMode::Collapsed);
        store.upsert_post(post_at("r", "u1", 10, ""));
        let info = store.threads.entry("r".into()).or_default();
        info.reply_count = 4;
        info.participants = ["u4", "u3", "u2", "u1"].map(String::from).to_vec();
        let summary = view_for(&store).posts[0].thread.clone().unwrap();
        assert_eq!(summary.participants, ["di", "cy", "bob"]);
    }
}
