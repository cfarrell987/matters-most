//! Threads: the thread pane and its read state, the Threads inbox, follow
//! state and switching the reply mode.

use std::collections::{HashMap, HashSet};

use mm_api::{ApiError, Client, Preference, WsEvent};
use tokio::time::Instant;

use super::Engine;
use super::effects::now_ms;
use crate::settings::{ModeScope, ReplyMode};
use crate::threads::Inbox;

const CRT_CATEGORY: &str = "display_settings";
const CRT_NAME: &str = "collapsed_reply_threads";

/// Thread reads the user saw while focused that the throttle held back.
#[derive(Default)]
pub(super) struct HeldReads {
    /// When each throttled thread was last read locally (ms since epoch):
    /// the timestamp sent if the pane has closed by the time it goes out.
    seen_at: HashMap<String, i64>,
    /// Throttled reads that came due while unfocused: sent when focus
    /// returns, pane open or not.
    unfocused: HashSet<String>,
}

impl HeldReads {
    fn sent(&mut self, root_id: &str) {
        self.seen_at.remove(root_id);
        self.unfocused.remove(root_id);
    }
}

impl Engine {
    fn me_id(&self) -> Option<String> {
        self.store.me.as_ref().map(|m| m.id.clone())
    }

    /// The team a thread's read and follow state live in: its channel's, or
    /// the current team for a DM/GM or a root not stored.
    fn thread_team(&self, root_id: &str) -> Option<String> {
        self.store
            .posts
            .get(root_id)
            .and_then(|p| self.store.channels.get(&p.channel_id))
            .map(|c| c.team_id.clone())
            .filter(|t| !t.is_empty())
            .or_else(|| self.store.current_team.clone())
    }

    /// Shows a thread in the side pane, fetches all of it and its authors,
    /// then marks it read if the window is focused.
    pub(super) async fn open_thread(&mut self, root_id: String) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.store.open_thread = Some(root_id.clone());
        // Unfocused, focus coming back marks it read, even if the fetch fails.
        self.thread_read_due = !self.store.focused;
        self.emit();
        let result = async {
            let list = client.post_thread(&root_id).await?;
            self.store.merge_thread(&root_id, list);
            self.emit();
            self.fetch_follow_state(&client, &root_id).await?;
            self.fetch_missing_users(&client).await?;
            self.read_open_thread(&client).await.map(|_| ())
        }
        .await;
        self.rest_done(result);
    }

    /// Marks the open thread read: locally first, then on the server
    /// (throttled per thread). Unfocused, it waits for focus to return.
    async fn read_open_thread(&mut self, client: &Client) -> Result<bool, ApiError> {
        let Some(root_id) = self.store.open_thread.clone() else {
            return Ok(false);
        };
        if !self.store.focused {
            self.thread_read_due = true;
            return Ok(false);
        }
        self.thread_read_due = false;
        let seen_at = now_ms();
        self.store.apply_thread_read(Some(&root_id), 0, 0, seen_at);
        self.emit();
        self.thread_reads.seen_at.insert(root_id.clone(), seen_at);
        if !self
            .thread_read_throttle
            .admit(root_id.clone(), Instant::now())
        {
            return Ok(false);
        }
        let sent = self
            .send_thread_read(client, root_id.clone(), seen_at)
            .await?;
        self.thread_reads.sent(&root_id);
        Ok(sent)
    }

    /// The server call of a mark-thread-read. A refusal (threads turned off
    /// on the server, a thread gone) is only logged: the pane still works.
    async fn send_thread_read(
        &mut self,
        client: &Client,
        root_id: String,
        at: i64,
    ) -> Result<bool, ApiError> {
        let (Some(me), Some(team)) = (self.me_id(), self.thread_team(&root_id)) else {
            return Ok(false);
        };
        match client.mark_thread_read(&me, &team, &root_id, at).await {
            Ok(_) => Ok(true),
            Err(error @ ApiError::Http { .. }) => {
                tracing::warn!(%error, "mark thread read refused");
                Ok(false)
            }
            Err(error) => {
                self.thread_read_throttle.retry(root_id);
                Err(error)
            }
        }
    }

    /// `Effect::MarkThreadRead`: a reply arrived in the open thread.
    pub(super) async fn mark_thread_read(
        &mut self,
        client: &Client,
        root_id: &str,
    ) -> Result<bool, ApiError> {
        if self.store.open_thread.as_deref() != Some(root_id) {
            return Ok(false);
        }
        self.read_open_thread(client).await
    }

    /// Focus came back: mark the open thread read if anything in it is
    /// unread or arrived while unfocused, then send the held reads of
    /// threads since closed, as of when they were seen.
    pub(super) async fn focus_open_thread(&mut self, client: &Client) -> Result<(), ApiError> {
        if let Some(root_id) = self.store.open_thread.as_deref() {
            let unread = self
                .store
                .threads
                .get(root_id)
                .is_some_and(|t| t.unread_replies > 0 || t.unread_mentions > 0);
            if self.thread_read_due || unread {
                self.read_open_thread(client).await?;
            }
        }
        let held: Vec<String> = self.thread_reads.unfocused.iter().cloned().collect();
        for root_id in held {
            self.send_held_read(client, root_id).await?;
        }
        Ok(())
    }

    /// Sends a throttled read as of when the user saw it. A network failure
    /// queues it again (see [`Engine::send_thread_read`]).
    async fn send_held_read(&mut self, client: &Client, root_id: String) -> Result<(), ApiError> {
        self.thread_reads.unfocused.remove(&root_id);
        let at = self.thread_reads.seen_at.get(&root_id).copied();
        let at = at.unwrap_or_else(now_ms);
        self.send_thread_read(client, root_id.clone(), at).await?;
        self.thread_reads.sent(&root_id);
        Ok(())
    }

    /// Notes a reply to the open thread arriving while unfocused, so focus
    /// coming back marks it read.
    pub(super) fn note_thread_reply(&mut self, event: &WsEvent) {
        let WsEvent::Posted { post, .. } = event else {
            return;
        };
        let mine = self.store.me.as_ref().is_some_and(|m| m.id == post.user_id);
        if !self.store.focused && !mine && self.store.open_thread.as_ref() == Some(&post.root_id) {
            self.thread_read_due = true;
        }
    }

    /// Runs throttled thread calls that came due.
    pub(super) async fn flush_thread_calls(
        &mut self,
        client: &Client,
        now: Instant,
    ) -> Result<(), ApiError> {
        for root_id in self.thread_read_throttle.take_due(now) {
            let open = self.store.open_thread.as_deref() == Some(root_id.as_str());
            if !self.store.focused {
                // Nothing is marked while unfocused: focus returning sends
                // it (the open thread then as of that moment).
                self.thread_read_throttle.forget(&root_id);
                self.thread_read_due |= open;
                self.thread_reads.unfocused.insert(root_id);
            } else if open {
                self.send_thread_read(client, root_id.clone(), now_ms())
                    .await?;
                self.thread_reads.sent(&root_id);
            } else {
                // Seen while focused, closed since: sent all the same.
                self.send_held_read(client, root_id).await?;
            }
        }
        if !self.totals_throttle.take_due(now).is_empty() {
            self.fetch_thread_totals(client).await?;
        }
        Ok(())
    }

    /// The server refused an inbox request: hide the inbox, without an error
    /// line. A 401 still signs out; a network failure is only logged.
    fn inbox_failed(&mut self, team_id: &str, error: ApiError) -> Result<(), ApiError> {
        match error {
            ApiError::Unauthorized => Err(error),
            ApiError::Http { .. } | ApiError::Decode(_) => {
                tracing::warn!(%error, "threads inbox refused; hiding it");
                self.store.inbox = Some(Inbox {
                    team_id: team_id.to_string(),
                    available: false,
                    ..Default::default()
                });
                self.store.threads_view = false;
                self.emit();
                Ok(())
            }
            error => {
                tracing::warn!(%error, "threads inbox request failed");
                Ok(())
            }
        }
    }

    /// Collapsed mode: loads the current team's first inbox page. Inline
    /// mode has no inbox.
    pub(super) async fn load_inbox(&mut self, client: &Client) -> Result<(), ApiError> {
        if !self.store.crt_enabled() {
            self.store.inbox = None;
            self.store.threads_view = false;
            return Ok(());
        }
        let (Some(me), Some(team)) = (self.me_id(), self.store.current_team.clone()) else {
            return Ok(());
        };
        let size = self.config.inbox_page_size;
        match client.user_threads(&me, &team, None, size, false).await {
            Ok(list) => {
                self.store.apply_inbox_page(&team, list, true);
                self.emit();
                self.fetch_missing_users(client).await
            }
            Err(error) => self.inbox_failed(&team, error),
        }
    }

    /// On `Hello`: the first one (or one with no inbox yet) loads the first
    /// page; a reconnect refreshes the totals.
    pub(super) async fn sync_inbox(
        &mut self,
        client: &Client,
        fresh: bool,
    ) -> Result<(), ApiError> {
        if fresh || self.store.inbox.is_none() {
            self.load_inbox(client).await
        } else {
            self.refresh_thread_totals(client).await.map(|_| ())
        }
    }

    pub(super) async fn show_threads(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if !self.store.crt_enabled() {
            return;
        }
        self.store.threads_view = true;
        self.emit();
        let result = self.load_inbox(&client).await;
        self.rest_done(result);
    }

    pub(super) async fn load_more_threads(&mut self) {
        let (Some(client), Some(me)) = (self.client.clone(), self.me_id()) else {
            return;
        };
        let Some(inbox) = self.store.inbox.as_ref() else {
            return;
        };
        if !inbox.available
            || inbox.exhausted
            || self.store.current_team.as_deref() != Some(inbox.team_id.as_str())
        {
            return;
        }
        let team = inbox.team_id.clone();
        let before = inbox.order.last().cloned();
        let size = self.config.inbox_page_size;
        let result = async {
            match client
                .user_threads(&me, &team, before.as_deref(), size, false)
                .await
            {
                Ok(list) => {
                    self.store.apply_inbox_page(&team, list, false);
                    self.emit();
                    self.fetch_missing_users(&client).await
                }
                Err(error) => self.inbox_failed(&team, error),
            }
        }
        .await;
        self.rest_done(result);
    }

    /// `Effect::RefreshThreadTotals`, throttled.
    pub(super) async fn refresh_thread_totals(
        &mut self,
        client: &Client,
    ) -> Result<bool, ApiError> {
        let shown = self.store.inbox.as_ref().is_some_and(|i| i.available);
        if !shown || !self.store.crt_enabled() {
            return Ok(false);
        }
        if !self.totals_throttle.admit((), Instant::now()) {
            return Ok(false);
        }
        self.fetch_thread_totals(client).await.map(|()| true)
    }

    async fn fetch_thread_totals(&mut self, client: &Client) -> Result<(), ApiError> {
        let team = self
            .store
            .inbox
            .as_ref()
            .filter(|i| i.available)
            .map(|i| i.team_id.clone());
        let (Some(me), Some(team)) = (self.me_id(), team) else {
            return Ok(());
        };
        let size = self.config.inbox_page_size;
        match client.user_threads(&me, &team, None, size, true).await {
            Ok(list) => {
                self.store.apply_inbox_totals(
                    &team,
                    list.total_unread_threads,
                    list.total_unread_mentions,
                );
                self.emit();
                Ok(())
            }
            Err(error) => self.inbox_failed(&team, error),
        }
    }

    /// `Effect::FetchThread`: a followed thread whose root isn't stored.
    pub(super) async fn fetch_thread(
        &mut self,
        client: &Client,
        root_id: &str,
    ) -> Result<bool, ApiError> {
        if self.store.posts.contains_key(root_id) {
            return Ok(false);
        }
        let (Some(me), Some(team)) = (self.me_id(), self.store.current_team.clone()) else {
            return Ok(false);
        };
        match client.user_thread(&me, &team, root_id).await {
            Ok(thread) => {
                self.store.apply_user_thread(&thread);
                self.emit();
                self.fetch_missing_users(client).await.map(|()| true)
            }
            Err(error @ ApiError::Http { .. }) => {
                tracing::warn!(%error, "thread fetch refused");
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    /// The pane's Follow button needs a follow state, which a bare thread
    /// fetch doesn't carry (Inline mode, or a root fetched unextended). It
    /// is asked for when unknown: a record means following unless it says
    /// otherwise, a 404 (no record) means not following. Other failures
    /// only log (no banner; a 401 still signs out); the button then offers
    /// Follow.
    async fn fetch_follow_state(&mut self, client: &Client, root_id: &str) -> Result<(), ApiError> {
        if self
            .store
            .threads
            .get(root_id)
            .is_some_and(|i| i.following.is_some())
        {
            return Ok(());
        }
        let (Some(me), Some(team)) = (self.me_id(), self.thread_team(root_id)) else {
            return Ok(());
        };
        match client.user_thread(&me, &team, root_id).await {
            Ok(thread) => self.store.apply_thread_membership(&thread),
            Err(ApiError::Http { status: 404, .. }) => self.store.mark_not_following(root_id),
            Err(error @ ApiError::Unauthorized) => return Err(error),
            Err(error) => {
                tracing::warn!(%error, "thread follow state not fetched");
                return Ok(());
            }
        }
        self.emit();
        Ok(())
    }

    /// The Follow/Unfollow button: the only way this app changes it.
    pub(super) async fn follow_thread(&mut self, root_id: String, follow: bool) {
        let (Some(client), Some(me)) = (self.client.clone(), self.me_id()) else {
            return;
        };
        let Some(team) = self.thread_team(&root_id) else {
            return;
        };
        let result = client
            .set_thread_following(&me, &team, &root_id, follow)
            .await;
        if result.is_ok() {
            let replies = self
                .store
                .threads
                .get(&root_id)
                .map_or(0, |t| t.reply_count);
            self.store.apply_follow(&root_id, follow, replies);
        }
        self.rest_done(result);
    }

    /// Records the choice (locally, and on the account where the server
    /// lets the user choose), then reloads what the mode shapes: posts from
    /// page 0, the open thread, the inbox.
    pub(super) async fn set_reply_mode(&mut self, mode: ReplyMode) {
        let (Some(client), Some(me)) = (self.client.clone(), self.me_id()) else {
            return;
        };
        let mut settings = self.config.settings.load();
        settings.set_reply_mode(client.server_url().as_str(), &me, mode);
        if let Err(error) = self.config.settings.save(&settings) {
            tracing::warn!(%error, "could not save the reply mode");
        }
        let before = self.store.reply_mode();
        let account = self.store.reply_mode_scope() == ModeScope::Account;
        let value = match mode {
            ReplyMode::Collapsed => "on",
            ReplyMode::Inline => "off",
        };
        if account {
            let key = (CRT_CATEGORY.to_string(), CRT_NAME.to_string());
            self.store.preferences.insert(key, value.to_string());
        }
        self.store.local_reply_mode = Some(mode);
        let changed = self.store.reply_mode() != before;
        if changed {
            self.clear_for_mode();
        }
        self.emit();
        if account {
            let preference = Preference {
                user_id: me.clone(),
                category: CRT_CATEGORY.to_string(),
                name: CRT_NAME.to_string(),
                value: value.to_string(),
            };
            if let Err(error) = client.save_preferences(&me, &[preference]).await {
                // The choice stands for this session and this app.
                if error == ApiError::Unauthorized {
                    return self.expire();
                }
                tracing::warn!(%error, "could not save the reply mode preference");
                self.error = Some(super::describe(&error));
                self.emit();
            }
        }
        if changed && let Err(error) = self.reload_and_view(&client).await {
            self.rest_failed(error);
        }
    }

    /// The effective reply mode changed: drops what the old mode shaped.
    /// Call before the next emit, so no view mixes the two modes.
    fn clear_for_mode(&mut self) {
        self.store.clear_loaded_posts();
        self.paging.clear();
        if !self.store.crt_enabled() {
            self.store.inbox = None;
            self.store.threads_view = false;
        }
    }

    /// The effective mode changed other than through the toggle (the account
    /// preference changed elsewhere, or the server's setting arrived late):
    /// clears and reloads as a switch does.
    pub(super) async fn mode_changed(&mut self, client: &Client) -> Result<(), ApiError> {
        self.clear_for_mode();
        self.emit();
        self.reload_and_view(client).await
    }

    async fn reload_and_view(&mut self, client: &Client) -> Result<(), ApiError> {
        self.reload_for_mode(client).await?;
        self.view_open_channel(client).await
    }

    /// After a mode change the other mode's counts apply: a reply counted
    /// only in full while Collapsed would show the open channel unread.
    /// Marks it viewed as `show_channel` does; unfocused, the regained focus
    /// does it.
    async fn view_open_channel(&mut self, client: &Client) -> Result<(), ApiError> {
        let Some(channel_id) = self.store.open_channel.clone() else {
            return Ok(());
        };
        if !self.store.focused {
            return Ok(());
        }
        self.store.apply_viewed(&channel_id, now_ms());
        self.emit();
        self.view_throttle.note(channel_id.clone(), Instant::now());
        client.view_channel(&channel_id, None).await
    }

    /// Refetches the whole open thread. A refusal (the thread is gone) is
    /// only logged, so a catch-up never retries forever over it.
    pub(super) async fn refetch_open_thread(&mut self, client: &Client) -> Result<(), ApiError> {
        let Some(root_id) = self.store.open_thread.clone() else {
            return Ok(());
        };
        match client.post_thread(&root_id).await {
            Ok(list) => {
                self.store.merge_thread(&root_id, list);
                self.emit();
                self.fetch_follow_state(client, &root_id).await
            }
            Err(error @ ApiError::Http { .. }) => {
                tracing::warn!(%error, "open thread refetch refused");
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    async fn reload_for_mode(&mut self, client: &Client) -> Result<(), ApiError> {
        if let Some(channel_id) = self.store.open_channel.clone() {
            self.fetch_page(client, &channel_id).await?;
        }
        self.refetch_open_thread(client).await?;
        self.load_inbox(client).await?;
        self.fetch_missing_users(client).await
    }
}
