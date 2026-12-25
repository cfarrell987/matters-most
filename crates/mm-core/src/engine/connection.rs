//! The WebSocket lifecycle: connect, `Hello`, drops and reconnects, the
//! revoked-token probe, and catching up on posts missed while disconnected.

use std::collections::HashSet;

use mm_api::{ApiError, Channel, ChannelMember, Client, WsConnection, WsEvent, websocket_url};
use tokio::time::Instant;

use super::effects::now_ms;
use super::{Engine, TimerKind};
use crate::events::{Effect, apply_event};
use crate::view::ConnState;

impl Engine {
    pub(super) async fn connect_ws(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.reconnect_attempt == 0 {
            self.set_conn(ConnState::Connecting);
        }
        let Some(token) = client.token() else {
            return self.expire();
        };
        let url = match &self.config.ws_url_override {
            Some(url) => url.clone(),
            None => websocket_url(client.server_url()),
        };
        match WsConnection::connect_url_with(&url, token, self.config.ws).await {
            Ok(ws) => {
                self.ws = Some(ws);
                self.hello_seen = false;
            }
            // The upgrade was refused with a 401: same as a REST 401.
            Err(ApiError::Unauthorized) => self.expire(),
            Err(error) => {
                tracing::warn!(%error, "websocket connect failed");
                self.connection_lost();
            }
        }
    }

    /// Drops the socket and schedules a reconnect with the backoff.
    fn connection_lost(&mut self) {
        self.ws = None;
        self.presence_at = None;
        self.fresh_load = false;
        let seen = self.store.newest_seen_at;
        self.catch_up_since = Some(self.catch_up_since.map_or(seen, |since| since.min(seen)));
        // The next `Hello` catches up; a pending retry is moot.
        self.catch_up_timer = None;
        self.reconnect_attempt += 1;
        let attempt = self.reconnect_attempt;
        let delay = self.config.backoff.delay(attempt);
        tracing::info!(attempt, ?delay, "websocket down; reconnecting");
        self.timer = Some((Instant::now() + delay, TimerKind::Reconnect));
        self.set_conn(ConnState::Reconnecting { attempt });
    }

    /// The socket closed. Sockets that keep closing before `Hello` may mean
    /// a revoked token: after 3, probe `users/me` and expire on a 401.
    async fn ws_dropped(&mut self) {
        if !self.hello_seen {
            self.drops_before_hello += 1;
        }
        if self.drops_before_hello >= 3
            && let Some(client) = self.client.clone()
        {
            match client.me().await {
                Err(ApiError::Unauthorized) => return self.expire(),
                Ok(_) => self.drops_before_hello = 0,
                Err(error) => tracing::warn!(%error, "session probe failed"),
            }
        }
        self.connection_lost();
    }

    pub(super) async fn handle_ws(&mut self, event: Option<Result<WsEvent, ApiError>>) {
        let event = match event {
            Some(Ok(event)) => event,
            Some(Err(ApiError::Decode(error))) => {
                tracing::warn!(%error, "ignoring undecodable websocket frame");
                return;
            }
            Some(Err(error)) => {
                tracing::warn!(%error, "websocket error");
                return self.ws_dropped().await;
            }
            None => return self.ws_dropped().await,
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        let mut synced = false;
        if matches!(event, WsEvent::Hello { .. }) {
            // The event itself still applies when the catch-up fails.
            match self.hello(&client).await {
                Ok(()) => synced = true,
                Err(error) => self.rest_failed(error),
            }
            if self.client.is_none() {
                return;
            }
        }
        self.note_thread_reply(&event);
        let mode = self.store.reply_mode();
        let mut effects = apply_event(&mut self.store, event);
        if synced {
            // The resync just fetched the team unreads.
            effects.retain(|e| *e != Effect::RefreshTeamUnreads);
        }
        // A preference changed elsewhere can flip the mode.
        if self.store.reply_mode() != mode
            && let Err(error) = self.mode_changed(&client).await
        {
            self.rest_failed(error);
            if self.client.is_none() {
                return;
            }
        }
        self.emit();
        if let Err(error) = self.run_effects(&client, effects).await {
            self.rest_failed(error);
        }
    }

    async fn hello(&mut self, client: &Client) -> Result<(), ApiError> {
        self.reconnect_attempt = 0;
        self.catch_up_attempt = 0;
        self.hello_seen = true;
        self.drops_before_hello = 0;
        self.error = None;
        self.presence_at = Some(Instant::now() + self.config.presence_interval);
        // Images that failed while offline get another try when next shown.
        self.media.cache.clear_failed();
        self.set_conn(ConnState::Connected);
        // The first `Hello` after the initial load needs only the counts.
        let fresh = std::mem::take(&mut self.fresh_load);
        let caught_up = self.run_catch_up(client, fresh).await;
        let mode = self.store.reply_mode();
        if self.store.crt_server.is_empty() {
            // Failed at startup; retried on every `Hello` until it works.
            if let Some(config) = self.optional(client.client_config().await)? {
                self.store.apply_client_config(&config);
                self.store.crt_server = config.collapsed_threads;
            }
        }
        if self.store.reply_mode() != mode {
            // Everything so far was loaded in the mode guessed without it.
            let reloaded = self.mode_changed(client).await;
            return caught_up.and(reloaded);
        }
        let inbox = self.sync_inbox(client, fresh).await;
        caught_up.and(inbox)
    }

    /// The catch-up retry timer fired: try again if the socket is still up.
    pub(super) async fn retry_catch_up(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.ws.is_none() || self.conn != ConnState::Connected {
            return;
        }
        if let Err(error) = self.run_catch_up(&client, false).await {
            self.rest_failed(error);
        }
    }

    /// Resyncs the sidebar state (if `fresh`, only what counts unreads)
    /// and catches up posts from `catch_up_since`, if set. Clears the mark on
    /// success; on failure keeps it and schedules a (full) retry with the
    /// backoff.
    async fn run_catch_up(&mut self, client: &Client, fresh: bool) -> Result<(), ApiError> {
        let since = self.catch_up_since.unwrap_or(0);
        match self.catch_up(client, since, fresh).await {
            Ok(()) => {
                self.catch_up_since = None;
                self.catch_up_attempt = 0;
                self.error = None;
                Ok(())
            }
            Err(error) => {
                self.catch_up_attempt += 1;
                let delay = self.config.backoff.delay(self.catch_up_attempt);
                tracing::warn!(%error, ?delay, "catch-up failed; will retry");
                self.catch_up_timer = Some(Instant::now() + delay);
                Err(error)
            }
        }
    }

    /// Refetches every loaded team's channels, members and categories, and
    /// the team unreads: their counters include anything missed while
    /// disconnected. When `fresh` (the first `Hello` after the initial load,
    /// however long the socket took) only the current team's channels and
    /// members and the team unreads are refetched: the counts and recency of
    /// anything posted between the load and the `Hello`. Its categories (and
    /// other teams' channels) were loaded moments ago. Then fetches posts
    /// created since `since` (when non-zero) for every channel with loaded
    /// posts; those are already counted.
    async fn catch_up(&mut self, client: &Client, since: i64, fresh: bool) -> Result<(), ApiError> {
        let had_open = self.store.open_channel.is_some();
        if fresh {
            if let Some(team) = self.store.current_team.clone() {
                let channels = client.my_channels(&team).await?;
                let members = client.my_channel_members(&team).await?;
                self.apply_team_state(&team, channels, members);
            }
        } else {
            let mut teams: Vec<String> = self.store.team_channels.keys().cloned().collect();
            teams.sort();
            for team in teams {
                self.sync_team(client, &team).await?;
            }
        }
        self.unreads_throttle.note((), Instant::now());
        self.fetch_team_unreads(client).await?;
        if since > 0 {
            let collapsed = self.store.crt_enabled();
            let mut channels: HashSet<String> = self.paging.keys().cloned().collect();
            channels.extend(self.store.channel_posts.keys().cloned());
            channels.retain(|id| self.store.channels.contains_key(id));
            let mut channels: Vec<String> = channels.into_iter().collect();
            channels.sort();
            for channel_id in channels {
                let list = client
                    .channel_posts_since(&channel_id, since, collapsed)
                    .await?;
                self.store.merge_post_list(&channel_id, list);
            }
            // Replies in the open thread never come with a channel's posts.
            self.refetch_open_thread(client).await?;
        }
        self.emit();
        self.fetch_missing_users(client).await?;
        match self.store.open_channel.clone() {
            // The open channel is gone (left or archived meanwhile).
            None if had_open => self.open_default(client).await,
            Some(open) if self.store.focused => {
                let unread = self.store.channel_unread(&open);
                if unread.unread || unread.mentions > 0 {
                    self.store.apply_viewed(&open, now_ms());
                    self.emit();
                    self.mark_viewed(client, open).await?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Fetches a team's channels, my memberships and its categories, and
    /// replaces them in the store. Clears `open_channel` if it was dropped.
    pub(super) async fn sync_team(
        &mut self,
        client: &Client,
        team_id: &str,
    ) -> Result<(), ApiError> {
        let me = self
            .store
            .me
            .as_ref()
            .map(|m| m.id.clone())
            .unwrap_or_default();
        let channels = client.my_channels(team_id).await?;
        let members = client.my_channel_members(team_id).await?;
        let categories = client.sidebar_categories(&me, team_id).await?;
        self.store
            .categories
            .insert(team_id.to_string(), categories);
        self.apply_team_state(team_id, channels, members);
        Ok(())
    }

    /// Replaces a team's channels and my memberships in the store. Clears
    /// `open_channel` if it was dropped.
    fn apply_team_state(
        &mut self,
        team_id: &str,
        channels: Vec<Channel>,
        members: Vec<ChannelMember>,
    ) {
        self.store.set_channels(team_id, channels);
        for member in members {
            self.store.members.insert(member.channel_id.clone(), member);
        }
        if let Some(open) = &self.store.open_channel
            && !self.store.channels.contains_key(open)
        {
            self.store.open_channel = None;
        }
        self.emit();
    }
}
