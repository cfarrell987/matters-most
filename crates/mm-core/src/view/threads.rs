//! The thread-related parts of the view: summaries, reply context, the
//! thread pane and the Threads inbox.

use mm_api::Post;

use super::{CONTINUATION_MS, PostItem, post_item, username};
use crate::store::Store;

/// Usernames shown in a thread summary.
const SUMMARY_PARTICIPANTS: usize = 3;
/// Characters of the root's text kept for a snippet.
const SNIPPET_CHARS: usize = 80;

/// Collapsed mode: what sits under a root that has replies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadSummary {
    pub reply_count: i64,
    /// At most three, newest participant first.
    pub participants: Vec<String>,
    pub last_reply_at: i64,
    pub unread: bool,
    pub mentions: i64,
}

/// Inline mode: the root a reply answers. The author and snippet are `None`
/// when the root isn't loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyContext {
    pub root_id: String,
    pub root_author: Option<String>,
    /// First 80 characters of the root's text, on one line.
    pub snippet: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadPane {
    pub root_id: String,
    /// The root's channel, where replies are sent; `None` until the root
    /// is loaded.
    pub channel_id: Option<String>,
    pub channel_label: String,
    /// `None` until the root is loaded.
    pub root: Option<PostItem>,
    /// Oldest first.
    pub replies: Vec<PostItem>,
    pub following: Option<bool>,
    /// The thread has not been fetched yet.
    pub loading: bool,
    /// Who is typing under this root.
    pub typing: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadListItem {
    pub root_id: String,
    pub channel_label: String,
    pub author: String,
    pub snippet: String,
    pub reply_count: i64,
    pub participants: Vec<String>,
    pub last_reply_at: i64,
    pub unread: bool,
    pub mentions: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadsView {
    /// Newest reply first.
    pub items: Vec<ThreadListItem>,
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadsEntry {
    pub unread: bool,
    pub mentions: i64,
    pub selected: bool,
}

fn snippet(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    line.chars().take(SNIPPET_CHARS).collect()
}

fn participants(store: &Store, ids: &[String]) -> Vec<String> {
    ids.iter()
        .filter_map(|id| store.users.get(id))
        .take(SUMMARY_PARTICIPANTS)
        .map(|u| u.username.clone())
        .collect()
}

fn channel_label_of(store: &Store, root: Option<&Post>) -> String {
    root.and_then(|r| store.channels.get(&r.channel_id))
        .map(|c| store.channel_label(c))
        .unwrap_or_default()
}

pub(super) fn thread_summary(store: &Store, root_id: &str) -> Option<ThreadSummary> {
    let info = store.threads.get(root_id).filter(|i| i.reply_count > 0)?;
    Some(ThreadSummary {
        reply_count: info.reply_count,
        participants: participants(store, &info.participants),
        last_reply_at: info.last_reply_at,
        unread: info.unread_replies > 0,
        mentions: info.unread_mentions,
    })
}

pub(super) fn reply_context(store: &Store, reply: &Post) -> Option<ReplyContext> {
    if reply.root_id.is_empty() {
        return None;
    }
    let root = store.posts.get(&reply.root_id);
    Some(ReplyContext {
        root_id: reply.root_id.clone(),
        root_author: root.map(|r| username(store, &r.user_id)),
        snippet: root.map(|r| snippet(&r.message)),
    })
}

pub(super) fn thread_pane(store: &Store) -> Option<ThreadPane> {
    let root_id = store.open_thread.as_deref()?;
    let root = store.posts.get(root_id);
    let reply_ids = store.thread_posts.get(root_id);
    let mut replies = Vec::new();
    let mut prev: Option<(&str, i64, bool)> = None;
    for p in reply_ids
        .into_iter()
        .flatten()
        .filter_map(|id| store.posts.get(id))
    {
        let system = p.kind.starts_with("system_");
        let continuation = prev.is_some_and(|(user, at, prev_system)| {
            !system && !prev_system && user == p.user_id && p.create_at - at < CONTINUATION_MS
        });
        prev = Some((p.user_id.as_str(), p.create_at, system));
        replies.extend(post_item(store, p, continuation));
    }
    Some(ThreadPane {
        root_id: root_id.to_string(),
        channel_id: root.map(|r| r.channel_id.clone()),
        channel_label: channel_label_of(store, root),
        root: root.and_then(|r| post_item(store, r, false)),
        replies,
        following: store.threads.get(root_id).and_then(|i| i.following),
        loading: reply_ids.is_none(),
        typing: super::interactions::pane_typing(store, root_id),
    })
}

pub(super) fn threads_view(store: &Store, collapsed: bool) -> Option<ThreadsView> {
    let inbox = store.inbox.as_ref().filter(|i| collapsed && i.available)?;
    if !store.threads_view {
        return None;
    }
    let items = inbox
        .order
        .iter()
        .map(|id| {
            let root = store.posts.get(id);
            let info = store.threads.get(id).cloned().unwrap_or_default();
            ThreadListItem {
                root_id: id.clone(),
                channel_label: channel_label_of(store, root),
                author: root.map_or_else(|| "…".to_string(), |r| username(store, &r.user_id)),
                snippet: root.map(|r| snippet(&r.message)).unwrap_or_default(),
                reply_count: info.reply_count,
                participants: participants(store, &info.participants),
                last_reply_at: info.last_reply_at,
                unread: info.unread_replies > 0,
                mentions: info.unread_mentions,
            }
        })
        .collect();
    Some(ThreadsView {
        items,
        has_more: !inbox.exhausted,
    })
}

pub(super) fn threads_entry(store: &Store, collapsed: bool) -> Option<ThreadsEntry> {
    let inbox = store.inbox.as_ref().filter(|i| collapsed && i.available)?;
    Some(ThreadsEntry {
        unread: inbox.total_unread_threads > 0,
        mentions: inbox.total_unread_mentions,
        selected: store.threads_view,
    })
}
