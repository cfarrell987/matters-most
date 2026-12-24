//! Thread bookkeeping: per-root summaries, loaded replies and the inbox.

use mm_api::{Post, PostList, User, UserThread, UserThreadList, WsEvent};

use crate::events::Effect;
use crate::store::Store;

/// Threads per inbox page. The inbox counts a shorter page as its last, so
/// the engine must request pages of this size.
pub const INBOX_PAGE_SIZE: u32 = 25;

/// What is known about a thread, from its root post, the inbox or events.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreadInfo {
    pub reply_count: i64,
    pub last_reply_at: i64,
    pub last_viewed_at: i64,
    pub unread_replies: i64,
    pub unread_mentions: i64,
    /// `None` when the server has not said.
    pub following: Option<bool>,
    /// User ids, newest first, deduped.
    pub participants: Vec<String>,
}

/// The Threads inbox of one team: followed threads, newest reply first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inbox {
    pub team_id: String,
    /// Root ids, by `last_reply_at` descending.
    pub order: Vec<String>,
    pub total_unread_threads: i64,
    pub total_unread_mentions: i64,
    /// Whether every page has been loaded.
    pub exhausted: bool,
    /// False when the server refused the inbox; it is then hidden.
    pub available: bool,
}

/// The server lists participants oldest first; the store keeps newest first.
fn participant_ids(users: &[User]) -> Vec<String> {
    let mut ids: Vec<String> = Vec::with_capacity(users.len());
    for user in users.iter().rev() {
        if !user.id.is_empty() && !ids.contains(&user.id) {
            ids.push(user.id.clone());
        }
    }
    ids
}

impl Store {
    /// Takes the thread fields of a fetched root. Roots without replies get
    /// no summary unless they already have one.
    pub fn apply_thread_fields(&mut self, root: &Post) {
        if !root.root_id.is_empty() {
            return;
        }
        if root.reply_count == 0 && !self.threads.contains_key(&root.id) {
            return;
        }
        self.remember_users(&root.participants);
        let info = self.threads.entry(root.id.clone()).or_default();
        info.reply_count = root.reply_count;
        info.last_reply_at = root.last_reply_at;
        if root.is_following.is_some() {
            info.following = root.is_following;
        }
        // Only extended fetches carry participants; others keep what we have.
        if !root.participants.is_empty() {
            info.participants = participant_ids(&root.participants);
        }
    }

    /// A live reply arrived (`delta` +1) or was deleted (−1).
    pub fn apply_reply(&mut self, reply: &Post, delta: i64) {
        let root_id = &reply.root_id;
        // A deletion has nothing to take off a thread never summarised.
        if root_id.is_empty() || (delta < 0 && !self.threads.contains_key(root_id)) {
            return;
        }
        let list = self.thread_posts.get_mut(root_id);
        let info = self.threads.entry(root_id.clone()).or_default();
        info.reply_count = (info.reply_count + delta).max(0);
        if delta > 0 {
            info.last_reply_at = info.last_reply_at.max(reply.create_at);
            info.participants.retain(|id| *id != reply.user_id);
            info.participants.insert(0, reply.user_id.clone());
            // Only a loaded thread keeps a reply list; a partial one would
            // pass for the whole thread.
            if let Some(list) = list {
                insert_by_time(list, &self.posts, reply);
            }
        } else if let Some(list) = list {
            list.retain(|id| *id != reply.id);
            if let Some(last) = list.last().and_then(|id| self.posts.get(id)) {
                info.last_reply_at = last.create_at;
            } else if info.reply_count == 0 {
                info.last_reply_at = 0;
            }
        }
    }

    /// Stores a fetched thread (root and every reply). Replies are kept out
    /// of the channel's rows: they belong to the thread pane.
    pub fn merge_thread(&mut self, root_id: &str, list: PostList) {
        let mut replies = self.thread_posts.remove(root_id).unwrap_or_default();
        for (_, post) in list.posts {
            if post.id == root_id {
                self.apply_thread_fields(&post);
            } else if post.root_id != root_id {
                continue;
            }
            let channel_id = post.channel_id.clone();
            let Some((id, _, deleted)) = self.store_post(post) else {
                continue;
            };
            if deleted {
                replies.retain(|r| *r != id);
                if let Some(rows) = self.channel_posts.get_mut(&channel_id) {
                    rows.retain(|r| *r != id);
                }
            } else if id != root_id {
                replies.push(id);
            }
        }
        let posts = &self.posts;
        let at = |id: &String| posts.get(id).map_or(0, |p| p.create_at);
        replies.sort_by(|a, b| (at(a), a).cmp(&(at(b), b)));
        replies.dedup();
        self.thread_posts.insert(root_id.to_string(), replies);
    }

    /// An inbox item, from a page or a `thread_updated` event.
    pub fn apply_user_thread(&mut self, thread: &UserThread) {
        if thread.delete_at > 0 || thread.post.delete_at > 0 {
            self.remove_thread(&thread.id);
            return;
        }
        if !thread.post.id.is_empty() {
            self.store_post(thread.post.clone());
        }
        let was = self.unread_of(&thread.id);
        self.take_thread_record(thread);
        let was_listed = self.place_in_inbox(&thread.id);
        let was = if was_listed { was } else { (false, 0) };
        self.adjust_inbox_totals(was, self.unread_of(&thread.id));
    }

    /// The user's record of one thread, fetched when the pane opens without
    /// a follow state. A thread the inbox lists is applied as an inbox item;
    /// any other only updates what is known about it, so it never joins the
    /// inbox (nor creates one in Inline mode).
    pub fn apply_thread_membership(&mut self, thread: &UserThread) {
        let listed = self
            .inbox
            .as_ref()
            .is_some_and(|i| i.order.contains(&thread.id));
        if listed {
            self.apply_user_thread(thread);
        } else if thread.delete_at == 0 && thread.post.delete_at == 0 {
            self.take_thread_record(thread);
        }
    }

    /// The server has no record of the user in this thread: not following.
    pub fn mark_not_following(&mut self, root_id: &str) {
        self.threads
            .entry(root_id.to_string())
            .or_default()
            .following = Some(false);
    }

    /// Counts, participants and follow state from a user thread record.
    fn take_thread_record(&mut self, thread: &UserThread) {
        self.remember_users(&thread.participants);
        let info = self.threads.entry(thread.id.clone()).or_default();
        info.reply_count = thread.reply_count;
        info.last_reply_at = thread.last_reply_at;
        info.last_viewed_at = thread.last_viewed_at;
        info.unread_replies = thread.unread_replies;
        info.unread_mentions = thread.unread_mentions;
        // The inbox and its events cover followed threads only; a record
        // without `is_following` means the user follows it.
        info.following = thread.post.is_following.or(Some(true));
        if !thread.participants.is_empty() {
            info.participants = participant_ids(&thread.participants);
        }
    }

    /// One page of the inbox. A first page, or one for another team, starts
    /// the inbox over.
    pub fn apply_inbox_page(&mut self, team_id: &str, list: UserThreadList, first: bool) {
        let restart = first || self.inbox.as_ref().is_none_or(|i| i.team_id != team_id);
        if restart {
            self.inbox = Some(Inbox {
                team_id: team_id.to_string(),
                available: true,
                ..Default::default()
            });
        }
        for thread in &list.threads {
            self.apply_user_thread(thread);
        }
        if let Some(inbox) = self.inbox.as_mut() {
            inbox.total_unread_threads = list.total_unread_threads;
            inbox.total_unread_mentions = list.total_unread_mentions;
            inbox.exhausted = list.threads.len() < INBOX_PAGE_SIZE as usize;
        }
    }

    /// The totals of a `totalsOnly` response, for the inbox of `team_id`.
    pub fn apply_inbox_totals(&mut self, team_id: &str, unread_threads: i64, unread_mentions: i64) {
        if let Some(inbox) = self.inbox.as_mut().filter(|i| i.team_id == team_id) {
            inbox.total_unread_threads = unread_threads;
            inbox.total_unread_mentions = unread_mentions;
        }
    }

    /// A thread (or, with `None`, every thread) was read up to `timestamp`;
    /// the counts are what remains unread.
    pub fn apply_thread_read(
        &mut self,
        thread_id: Option<&str>,
        unread_replies: i64,
        unread_mentions: i64,
        timestamp: i64,
    ) {
        let Some(thread_id) = thread_id else {
            for info in self.threads.values_mut() {
                info.unread_replies = 0;
                info.unread_mentions = 0;
                info.last_viewed_at = info.last_viewed_at.max(timestamp);
            }
            if let Some(inbox) = self.inbox.as_mut() {
                inbox.total_unread_threads = 0;
                inbox.total_unread_mentions = 0;
            }
            return;
        };
        let Some(info) = self.threads.get_mut(thread_id) else {
            return;
        };
        let was = (info.unread_replies > 0, info.unread_mentions);
        info.unread_replies = unread_replies;
        info.unread_mentions = unread_mentions;
        info.last_viewed_at = timestamp;
        let listed = self
            .inbox
            .as_ref()
            .is_some_and(|i| i.order.iter().any(|id| id == thread_id));
        if listed {
            self.adjust_inbox_totals(was, self.unread_of(thread_id));
        }
    }

    pub fn apply_follow(&mut self, thread_id: &str, following: bool, reply_count: i64) {
        let info = self.threads.entry(thread_id.to_string()).or_default();
        info.following = Some(following);
        info.reply_count = reply_count;
        if following {
            if !self.place_in_inbox(thread_id) {
                self.adjust_inbox_totals((false, 0), self.unread_of(thread_id));
            }
        } else {
            self.drop_from_inbox(thread_id);
        }
    }

    /// Applies a thread event of the current team (or of none); others are
    /// ignored. Any other event is ignored too. Returns the REST work it
    /// calls for while an inbox is kept: a followed thread whose root isn't
    /// stored, or totals left stale by a thread not listed.
    pub(crate) fn apply_thread_event(&mut self, event: WsEvent) -> Vec<Effect> {
        let here =
            |team_id: &str| team_id.is_empty() || self.current_team.as_deref() == Some(team_id);
        let fetch_if_unknown = |store: &Store, id: &str| {
            let unknown = store.inbox.is_some() && !store.posts.contains_key(id);
            if unknown {
                vec![Effect::FetchThread(id.to_string())]
            } else {
                Vec::new()
            }
        };
        match event {
            WsEvent::ThreadUpdated { team_id, thread } if here(&team_id) => {
                self.apply_user_thread(&thread);
                if !self.threads.contains_key(&thread.id) {
                    return Vec::new();
                }
                fetch_if_unknown(self, &thread.id)
            }
            WsEvent::ThreadFollowChanged {
                team_id,
                thread_id,
                following,
                reply_count,
            } if here(&team_id) => {
                self.apply_follow(&thread_id, following, reply_count);
                if !following {
                    return Vec::new();
                }
                fetch_if_unknown(self, &thread_id)
            }
            WsEvent::ThreadReadChanged {
                team_id,
                thread_id,
                timestamp,
                unread_replies,
                unread_mentions,
            } if here(&team_id) => {
                let unlisted = thread_id.as_ref().is_some_and(|id| {
                    self.inbox
                        .as_ref()
                        .is_some_and(|i| !i.order.iter().any(|o| o == id))
                });
                self.apply_thread_read(
                    thread_id.as_deref(),
                    unread_replies,
                    unread_mentions,
                    timestamp,
                );
                if unlisted {
                    vec![Effect::RefreshThreadTotals]
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    /// Thread bookkeeping for a `post_deleted` event; call before storing
    /// the deleted post. A reply comes off its root's count once, however
    /// often the event arrives; a root takes its thread with it.
    pub fn apply_post_deleted(&mut self, post: &Post) {
        if post.root_id.is_empty() {
            self.remove_thread(&post.id);
        } else if self.posts.get(&post.id).is_none_or(|p| p.delete_at == 0) {
            self.apply_reply(post, -1);
        }
    }

    /// Forgets a thread whose root is gone; closes its pane if open.
    pub fn remove_thread(&mut self, root_id: &str) {
        self.drop_from_inbox(root_id);
        self.threads.remove(root_id);
        self.thread_posts.remove(root_id);
        if self.open_thread.as_deref() == Some(root_id) {
            self.open_thread = None;
        }
    }

    /// Drops every loaded post and list, for a change of reply mode. Keeps
    /// `counted_posts` (refetched posts are never counted twice), thread
    /// summaries, users and the inbox.
    pub fn clear_loaded_posts(&mut self) {
        self.channel_posts.clear();
        self.thread_posts.clear();
        self.posts.clear();
        self.rich.clear();
    }

    fn remember_users(&mut self, users: &[User]) {
        for user in users {
            // Non-extended responses carry bare ids; keep the full record.
            if !user.id.is_empty() && !user.username.is_empty() {
                self.users.insert(user.id.clone(), user.clone());
            }
        }
    }

    /// (has unread replies, unread mentions) of a thread.
    fn unread_of(&self, thread_id: &str) -> (bool, i64) {
        self.threads
            .get(thread_id)
            .map_or((false, 0), |t| (t.unread_replies > 0, t.unread_mentions))
    }

    /// Puts a thread at its place in the inbox by `last_reply_at`. Returns
    /// whether it was already listed (false without an inbox).
    fn place_in_inbox(&mut self, thread_id: &str) -> bool {
        let Some(inbox) = self.inbox.as_mut() else {
            return false;
        };
        let before = inbox.order.len();
        inbox.order.retain(|id| id != thread_id);
        let was_listed = inbox.order.len() != before;
        let threads = &self.threads;
        let at = |id: &str| threads.get(id).map_or(0, |t| t.last_reply_at);
        let mine = at(thread_id);
        let pos = inbox.order.partition_point(|id| at(id) >= mine);
        inbox.order.insert(pos, thread_id.to_string());
        was_listed
    }

    /// Takes a thread out of the inbox and its unread counts off the totals.
    fn drop_from_inbox(&mut self, thread_id: &str) {
        let Some(inbox) = self.inbox.as_mut() else {
            return;
        };
        let before = inbox.order.len();
        inbox.order.retain(|id| id != thread_id);
        if inbox.order.len() == before {
            return;
        }
        self.adjust_inbox_totals(self.unread_of(thread_id), (false, 0));
    }

    /// Moves the inbox totals from one thread's old (unread, mentions) to new.
    fn adjust_inbox_totals(&mut self, was: (bool, i64), now: (bool, i64)) {
        let Some(inbox) = self.inbox.as_mut() else {
            return;
        };
        inbox.total_unread_threads =
            (inbox.total_unread_threads + i64::from(now.0) - i64::from(was.0)).max(0);
        inbox.total_unread_mentions = (inbox.total_unread_mentions + now.1 - was.1).max(0);
    }
}

fn insert_by_time(
    list: &mut Vec<String>,
    posts: &std::collections::HashMap<String, Post>,
    reply: &Post,
) {
    list.retain(|id| *id != reply.id);
    let key = (reply.create_at, reply.id.as_str());
    let pos = list.partition_point(|id| {
        let at = posts.get(id).map_or(0, |p| p.create_at);
        (at, id.as_str()) < key
    });
    list.insert(pos, reply.id.clone());
}

#[cfg(test)]
mod tests;
