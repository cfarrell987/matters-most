//! The WebSocket lifecycle: connect, `Hello`, drops and reconnects, the
//! revoked-token probe, and catching up on posts missed while disconnected.

use std::collections::HashSet;

use mm_api::{ApiError, Client, WsConnection, WsEvent, websocket_url};
use tokio::time::Instant;

use super::{Engine, TimerKind};
use crate::events::apply_event;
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
        let result = async {
            if matches!(event, WsEvent::Hello { .. }) {
                self.hello(&client).await?;
            }
            let effects = apply_event(&mut self.store, event);
            self.emit();
            self.run_effects(&client, effects).await
        }
        .await;
        if let Err(error) = result {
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
        self.set_conn(ConnState::Connected);
        self.run_catch_up(client).await
    }

    /// The catch-up retry timer fired: try again if the socket is still up.
    pub(super) async fn retry_catch_up(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.ws.is_none() || self.conn != ConnState::Connected {
            return;
        }
        if let Err(error) = self.run_catch_up(&client).await {
            self.rest_failed(error);
        }
    }

    /// Catches up from `catch_up_since`, if set. Clears the mark on success;
    /// on failure keeps it and schedules a retry with the backoff.
    async fn run_catch_up(&mut self, client: &Client) -> Result<(), ApiError> {
        let Some(since) = self.catch_up_since else {
            return Ok(());
        };
        if since == 0 {
            // Nothing was loaded before the drop, so nothing can be missing.
            self.catch_up_since = None;
            return Ok(());
        }
        match self.catch_up(client, since).await {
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

    /// Fetches posts created since `since`, for every channel with loaded
    /// posts.
    async fn catch_up(&mut self, client: &Client, since: i64) -> Result<(), ApiError> {
        let mut channels: HashSet<String> = self.paging.keys().cloned().collect();
        channels.extend(self.store.channel_posts.keys().cloned());
        let mut channels: Vec<String> = channels.into_iter().collect();
        channels.sort();
        for channel_id in channels {
            let list = client.channel_posts_since(&channel_id, since).await?;
            self.store.merge_post_list(&channel_id, list);
        }
        self.emit();
        self.fetch_missing_users(client).await
    }
}
