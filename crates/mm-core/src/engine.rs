//! The engine: one tokio task that owns all state, turns `Intent`s into REST
//! and WebSocket work, and publishes `ViewModel` snapshots.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use mm_api::{ApiError, ChannelType, Client, User, WsConnection, WsEvent};
use tokio::sync::mpsc;
use tokio::time::Instant;
use url::Url;

use crate::session::{SavedSession, TokenStore};
use crate::store::Store;
use crate::view::{ConnState, SessionState, ViewModel, build_view};

const EXPIRED_NOTICE: &str = "Session expired, please sign in again";
const WRONG_PASSWORD_NOTICE: &str = "Wrong username or password";
const UNREACHABLE: &str = "Can't reach server";

#[derive(Debug, Clone)]
pub enum Intent {
    Login {
        server: String,
        login_id: String,
        password: String,
        mfa: Option<String>,
    },
    SelectTeam(String),
    OpenChannel(String),
    LoadOlder,
    Send {
        channel_id: String,
        text: String,
    },
    Logout,
}

#[derive(Debug, Clone)]
pub enum Output {
    View(Arc<ViewModel>),
    SendOk,
    SendFailed { text: String, error: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backoff {
    pub initial: Duration,
    pub max: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Backoff {
            initial: Duration::from_secs(1),
            max: Duration::from_secs(30),
        }
    }
}

impl Backoff {
    /// `min(initial * 2^(attempt-1), max)`; attempt counts from 1.
    pub fn delay(&self, attempt: u32) -> Duration {
        let factor = 1u32
            .checked_shl(attempt.saturating_sub(1))
            .unwrap_or(u32::MAX);
        self.initial.saturating_mul(factor).min(self.max)
    }
}

pub struct EngineConfig {
    pub token_store: Arc<dyn TokenStore>,
    pub page_size: u32,
    pub backoff: Backoff,
    /// Test-only: connect the WebSocket here instead of the server's URL.
    pub ws_url_override: Option<Url>,
}

impl EngineConfig {
    /// Defaults: 60 posts per page, 1 s to 30 s backoff, no WS override.
    pub fn new(token_store: Arc<dyn TokenStore>) -> EngineConfig {
        EngineConfig {
            token_store,
            page_size: 60,
            backoff: Backoff::default(),
            ws_url_override: None,
        }
    }
}

/// Spawns the engine task. It runs until the intent sender is dropped.
pub fn spawn(
    config: EngineConfig,
) -> (
    mpsc::UnboundedSender<Intent>,
    mpsc::UnboundedReceiver<Output>,
) {
    let (intent_tx, intent_rx) = mpsc::unbounded_channel();
    let (out_tx, out_rx) = mpsc::unbounded_channel();
    tokio::spawn(Engine::new(config, out_tx).run(intent_rx));
    (intent_tx, out_rx)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimerKind {
    /// Retry `users/me` plus the initial load (startup or after a failure).
    Resume,
    /// Reopen the WebSocket.
    Reconnect,
}

enum Event {
    Intent(Intent),
    Ws(Option<Result<WsEvent, ApiError>>),
    Timer(TimerKind),
    Shutdown,
}

/// Paging state of one channel's history.
#[derive(Default)]
struct Paging {
    next_page: u32,
    exhausted: bool,
}

struct Engine {
    config: EngineConfig,
    out: mpsc::UnboundedSender<Output>,
    client: Option<Client>,
    store: Store,
    session: SessionState,
    conn: ConnState,
    error: Option<String>,
    paging: HashMap<String, Paging>,
    ws: Option<WsConnection>,
    timer: Option<(Instant, TimerKind)>,
    resume_attempt: u32,
    reconnect_attempt: u32,
    /// Set when the socket drops; the next `Hello` triggers catch-up.
    needs_catch_up: bool,
    last_view: Option<ViewModel>,
}

/// Waits for the next WebSocket event, or forever when there is no socket.
async fn next_ws(ws: &mut Option<WsConnection>) -> Option<Result<WsEvent, ApiError>> {
    match ws {
        Some(ws) => ws.next_event().await,
        None => std::future::pending().await,
    }
}

async fn wait_timer(timer: Option<(Instant, TimerKind)>) -> TimerKind {
    match timer {
        Some((at, kind)) => {
            tokio::time::sleep_until(at).await;
            kind
        }
        None => std::future::pending().await,
    }
}

/// A person-readable description of a REST failure.
fn describe(error: &ApiError) -> String {
    match error {
        ApiError::Network(_) => UNREACHABLE.to_string(),
        ApiError::Unauthorized => EXPIRED_NOTICE.to_string(),
        ApiError::MfaRequired => "Multi-factor code required".to_string(),
        ApiError::Http { message, .. } if !message.is_empty() => message.clone(),
        ApiError::Http { status, .. } => format!("Server error {status}"),
        ApiError::Decode(_) => "Unexpected response from server".to_string(),
        ApiError::InvalidUrl(_) => "Invalid server address".to_string(),
    }
}

fn describe_send_error(error: &ApiError) -> String {
    match error {
        ApiError::Http { status: 403, .. } => "You can't post in this channel".to_string(),
        ApiError::Network(_) => "Not sent: offline".to_string(),
        other => format!("Not sent: {}", describe(other)),
    }
}

impl Engine {
    fn new(config: EngineConfig, out: mpsc::UnboundedSender<Output>) -> Engine {
        Engine {
            config,
            out,
            client: None,
            store: Store::default(),
            session: SessionState::Starting,
            conn: ConnState::Offline,
            error: None,
            paging: HashMap::new(),
            ws: None,
            timer: None,
            resume_attempt: 0,
            reconnect_attempt: 0,
            needs_catch_up: false,
            last_view: None,
        }
    }

    async fn run(mut self, mut intents: mpsc::UnboundedReceiver<Intent>) {
        self.emit();
        self.startup().await;
        self.emit();
        loop {
            let event = tokio::select! {
                intent = intents.recv() => match intent {
                    Some(intent) => Event::Intent(intent),
                    None => Event::Shutdown,
                },
                ws = next_ws(&mut self.ws) => Event::Ws(ws),
                kind = wait_timer(self.timer) => Event::Timer(kind),
            };
            match event {
                Event::Intent(intent) => self.handle_intent(intent).await,
                Event::Ws(event) => self.handle_ws(event).await,
                Event::Timer(kind) => {
                    self.timer = None;
                    match kind {
                        TimerKind::Resume => self.resume().await,
                        TimerKind::Reconnect => self.connect_ws().await,
                    }
                }
                Event::Shutdown => break,
            }
            self.emit();
        }
        tracing::debug!("engine stopped");
    }

    /// Sends a view snapshot if it differs from the last one sent.
    fn emit(&mut self) {
        let view = build_view(
            &self.store,
            &self.session,
            &self.conn,
            self.error.as_deref(),
        );
        if self.last_view.as_ref() == Some(&view) {
            return;
        }
        self.last_view = Some(view.clone());
        let _ = self.out.send(Output::View(Arc::new(view)));
    }

    fn set_session(&mut self, session: SessionState) {
        self.session = session;
        self.emit();
    }

    fn set_conn(&mut self, conn: ConnState) {
        self.conn = conn;
        self.emit();
    }

    /// Forgets everything about the signed-in session (not the saved token).
    fn reset(&mut self) {
        self.client = None;
        self.store = Store::default();
        self.paging.clear();
        self.ws = None;
        self.timer = None;
        self.resume_attempt = 0;
        self.reconnect_attempt = 0;
        self.needs_catch_up = false;
        self.error = None;
        self.conn = ConnState::Offline;
    }

    /// The token was rejected: clear it and ask for a new sign-in.
    fn expire(&mut self) {
        tracing::info!("session rejected by server; signing out");
        self.config.token_store.clear();
        self.reset();
        self.set_session(SessionState::LoggedOut {
            notice: Some(EXPIRED_NOTICE.to_string()),
        });
    }

    /// Handles a failed REST call outside login/send: 401 signs out,
    /// anything else becomes the view's error.
    fn rest_failed(&mut self, error: ApiError) {
        tracing::warn!(%error, "request failed");
        if error == ApiError::Unauthorized {
            self.expire();
        } else {
            self.error = Some(describe(&error));
            self.emit();
        }
    }

    fn set_me(&mut self, me: User) {
        self.store.users.insert(me.id.clone(), me.clone());
        self.session = SessionState::LoggedIn {
            username: me.username.clone(),
        };
        self.store.me = Some(me);
    }

    async fn startup(&mut self) {
        let Some(saved) = self.config.token_store.load() else {
            self.session = SessionState::LoggedOut { notice: None };
            return;
        };
        match Client::new(&saved.server) {
            Ok(client) => {
                self.client = Some(client.with_token(saved.token));
                self.resume().await;
            }
            Err(error) => {
                tracing::warn!(%error, "saved session has an unusable server url");
                self.config.token_store.clear();
                self.session = SessionState::LoggedOut { notice: None };
            }
        }
    }

    /// Fetches `users/me` (unless signed in already) and runs the initial
    /// load; on a non-401 failure retries with the backoff.
    async fn resume(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if !matches!(self.session, SessionState::LoggedIn { .. }) {
            match client.me().await {
                Ok(me) => self.set_me(me),
                Err(error) => return self.resume_failed(error),
            }
        }
        if let Err(error) = self.initial_load().await {
            self.resume_failed(error);
        }
    }

    fn resume_failed(&mut self, error: ApiError) {
        if error == ApiError::Unauthorized {
            return self.expire();
        }
        tracing::warn!(%error, "initial load failed; will retry");
        self.error = Some(describe(&error));
        self.resume_attempt += 1;
        let delay = self.config.backoff.delay(self.resume_attempt);
        self.timer = Some((Instant::now() + delay, TimerKind::Resume));
    }

    async fn handle_intent(&mut self, intent: Intent) {
        match intent {
            Intent::Login {
                server,
                login_id,
                password,
                mfa,
            } => {
                self.login(&server, &login_id, &password, mfa.as_deref())
                    .await
            }
            Intent::SelectTeam(team_id) => self.select_team(team_id).await,
            Intent::OpenChannel(channel_id) => self.open_channel(channel_id).await,
            Intent::LoadOlder => self.load_older().await,
            Intent::Send { channel_id, text } => self.send(channel_id, text).await,
            Intent::Logout => self.logout().await,
        }
    }

    async fn login(&mut self, server: &str, login_id: &str, password: &str, mfa: Option<&str>) {
        self.reset();
        self.set_session(SessionState::LoggingIn);
        let mut client = match Client::new(server) {
            Ok(client) => client,
            Err(error) => {
                return self.set_session(SessionState::LoggedOut {
                    notice: Some(describe(&error)),
                });
            }
        };
        let me = match client.login(login_id, password, mfa).await {
            Ok(me) => me,
            Err(ApiError::MfaRequired) => return self.set_session(SessionState::MfaNeeded),
            Err(ApiError::Unauthorized) => {
                return self.set_session(SessionState::LoggedOut {
                    notice: Some(WRONG_PASSWORD_NOTICE.to_string()),
                });
            }
            Err(error) => {
                tracing::warn!(%error, "login failed");
                return self.set_session(SessionState::LoggedOut {
                    notice: Some(describe(&error)),
                });
            }
        };
        let saved = SavedSession {
            server: client.server_url().to_string(),
            token: client.token().unwrap_or_default().to_string(),
        };
        if let Err(error) = self.config.token_store.save(&saved) {
            tracing::warn!(%error, "could not save the session");
        }
        self.client = Some(client);
        self.set_me(me);
        self.emit();
        self.resume().await;
    }

    async fn initial_load(&mut self) -> Result<(), ApiError> {
        let client = self.client.clone().ok_or(ApiError::Unauthorized)?;
        let mut teams = client.my_teams().await?;
        teams.sort_by(|a, b| {
            a.display_name
                .to_lowercase()
                .cmp(&b.display_name.to_lowercase())
                .then_with(|| a.id.cmp(&b.id))
        });
        self.store.teams = teams;
        let current_ok = self
            .store
            .current_team
            .as_ref()
            .is_some_and(|id| self.store.teams.iter().any(|t| &t.id == id));
        if !current_ok {
            self.store.current_team = self.store.teams.first().map(|t| t.id.clone());
        }
        self.emit();
        if let Some(team_id) = self.store.current_team.clone() {
            self.load_team(&client, &team_id).await?;
        }
        self.fetch_missing_users(&client).await?;
        self.error = None;
        self.resume_attempt = 0;
        self.emit();
        if self.ws.is_none() && self.timer.is_none() {
            self.connect_ws().await;
        }
        Ok(())
    }

    /// Loads a team's channels if needed and opens its first Open channel.
    async fn load_team(&mut self, client: &Client, team_id: &str) -> Result<(), ApiError> {
        if !self.store.team_channels.contains_key(team_id) {
            let channels = client.my_channels(team_id).await?;
            self.store.set_channels(team_id, channels);
            self.emit();
        }
        let ids = &self.store.team_channels[team_id];
        let first = ids
            .iter()
            .find(|id| {
                self.store
                    .channels
                    .get(*id)
                    .is_some_and(|c| c.kind == ChannelType::Open)
            })
            .or_else(|| ids.first())
            .cloned();
        if let Some(channel_id) = first {
            self.show_channel(client, channel_id).await?;
        }
        Ok(())
    }

    /// Opens a channel and fetches its first page if it was never loaded.
    async fn show_channel(&mut self, client: &Client, channel_id: String) -> Result<(), ApiError> {
        self.store.open_channel = Some(channel_id.clone());
        self.emit();
        if !self.paging.contains_key(&channel_id) {
            self.fetch_page(client, &channel_id).await?;
        }
        Ok(())
    }

    /// Fetches the channel's next history page; marks it exhausted when empty.
    async fn fetch_page(&mut self, client: &Client, channel_id: &str) -> Result<(), ApiError> {
        let page = self.paging.get(channel_id).map_or(0, |p| p.next_page);
        let list = client
            .channel_posts(channel_id, page, self.config.page_size)
            .await?;
        let paging = self.paging.entry(channel_id.to_string()).or_default();
        if list.order.is_empty() {
            paging.exhausted = true;
        } else {
            paging.next_page = page + 1;
        }
        self.store.merge_post_list(channel_id, list);
        self.emit();
        Ok(())
    }

    async fn fetch_missing_users(&mut self, client: &Client) -> Result<(), ApiError> {
        let missing = self.store.missing_user_ids();
        if missing.is_empty() {
            return Ok(());
        }
        for user in client.users_by_ids(&missing).await? {
            self.store.users.insert(user.id.clone(), user);
        }
        self.emit();
        Ok(())
    }

    async fn select_team(&mut self, team_id: String) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if !self.store.teams.iter().any(|t| t.id == team_id) {
            return;
        }
        self.store.current_team = Some(team_id.clone());
        self.emit();
        let result = async {
            self.load_team(&client, &team_id).await?;
            self.fetch_missing_users(&client).await
        }
        .await;
        if let Err(error) = result {
            self.rest_failed(error);
        }
    }

    async fn open_channel(&mut self, channel_id: String) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let result = async {
            self.show_channel(&client, channel_id).await?;
            self.fetch_missing_users(&client).await
        }
        .await;
        if let Err(error) = result {
            self.rest_failed(error);
        }
    }

    async fn load_older(&mut self) {
        let (Some(client), Some(channel_id)) =
            (self.client.clone(), self.store.open_channel.clone())
        else {
            return;
        };
        if self.paging.get(&channel_id).is_some_and(|p| p.exhausted) {
            return;
        }
        let result = async {
            self.fetch_page(&client, &channel_id).await?;
            self.fetch_missing_users(&client).await
        }
        .await;
        if let Err(error) = result {
            self.rest_failed(error);
        }
    }

    async fn send(&mut self, channel_id: String, text: String) {
        let Some(client) = self.client.clone() else {
            let _ = self.out.send(Output::SendFailed {
                text,
                error: "Not sent: not signed in".to_string(),
            });
            return;
        };
        match client.create_post(&channel_id, &text, None).await {
            Ok(post) => {
                self.store.upsert_post(post);
                self.emit();
                let _ = self.out.send(Output::SendOk);
            }
            Err(error) => {
                tracing::warn!(%error, "send failed");
                let message = describe_send_error(&error);
                if error == ApiError::Unauthorized {
                    self.expire();
                }
                let _ = self.out.send(Output::SendFailed {
                    text,
                    error: message,
                });
            }
        }
    }

    async fn logout(&mut self) {
        if let Some(client) = self.client.clone()
            && let Err(error) = client.logout().await
        {
            tracing::debug!(%error, "logout request failed; signing out locally");
        }
        self.config.token_store.clear();
        self.reset();
        self.set_session(SessionState::LoggedOut { notice: None });
    }

    async fn connect_ws(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.reconnect_attempt == 0 {
            self.set_conn(ConnState::Connecting);
        }
        let result = match (&self.config.ws_url_override, client.token()) {
            (Some(url), Some(token)) => WsConnection::connect_url(url, token).await,
            _ => client.websocket().await,
        };
        match result {
            Ok(ws) => self.ws = Some(ws),
            Err(error) => {
                tracing::warn!(%error, "websocket connect failed");
                self.connection_lost();
            }
        }
    }

    /// Drops the socket and schedules a reconnect with the backoff.
    fn connection_lost(&mut self) {
        self.ws = None;
        self.needs_catch_up = true;
        self.reconnect_attempt += 1;
        let attempt = self.reconnect_attempt;
        let delay = self.config.backoff.delay(attempt);
        tracing::info!(attempt, ?delay, "websocket down; reconnecting");
        self.timer = Some((Instant::now() + delay, TimerKind::Reconnect));
        self.set_conn(ConnState::Reconnecting { attempt });
    }

    async fn handle_ws(&mut self, event: Option<Result<WsEvent, ApiError>>) {
        let event = match event {
            Some(Ok(event)) => event,
            Some(Err(ApiError::Decode(error))) => {
                tracing::warn!(%error, "ignoring undecodable websocket frame");
                return;
            }
            Some(Err(error)) => {
                tracing::warn!(%error, "websocket error");
                return self.connection_lost();
            }
            None => return self.connection_lost(),
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        let result = match event {
            WsEvent::Hello { .. } => {
                self.reconnect_attempt = 0;
                self.set_conn(ConnState::Connected);
                if self.needs_catch_up {
                    let result = self.catch_up(&client).await;
                    // On failure, the next reconnect tries again.
                    self.needs_catch_up = result.is_err();
                    result
                } else {
                    Ok(())
                }
            }
            WsEvent::Posted(post) | WsEvent::PostEdited(post) | WsEvent::PostDeleted(post) => {
                self.store.upsert_post(post);
                self.emit();
                self.fetch_missing_users(&client).await
            }
            WsEvent::Other(_) => Ok(()),
        };
        if let Err(error) = result {
            self.rest_failed(error);
        }
    }

    /// Fetches posts created while the socket was down, for every channel
    /// with loaded posts.
    async fn catch_up(&mut self, client: &Client) -> Result<(), ApiError> {
        let since = self.store.newest_seen_at;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_up_to_max() {
        let b = Backoff::default();
        let secs: Vec<u64> = (1..=7).map(|a| b.delay(a).as_secs()).collect();
        assert_eq!(secs, [1, 2, 4, 8, 16, 30, 30]);
        assert_eq!(b.delay(100), Duration::from_secs(30));
    }
}
