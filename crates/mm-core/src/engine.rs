//! The engine: one tokio task that owns all state, turns `Intent`s into REST
//! and WebSocket work, and publishes `ViewModel` snapshots.

mod connection;
mod effects;
mod media;

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use mm_api::{ApiError, Client, User, WsConfig, WsConnection, WsEvent};
use tokio::sync::mpsc;
use tokio::time::Instant;
use url::Url;

use crate::rich::MediaKey;
use crate::session::{SavedSession, TokenStore};
use crate::store::Store;
use crate::view::{ConnState, SessionState, ViewModel, build_view};
use effects::{Throttle, now_ms};

const EXPIRED_NOTICE: &str = "Session expired, please sign in again";
const WRONG_PASSWORD_NOTICE: &str = "Wrong username or password";
const UNREACHABLE: &str = "Can't reach server";

#[derive(Clone)]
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
    /// The app window gained (`true`) or lost focus.
    WindowFocused(bool),
    /// Flip a sidebar category's collapsed flag (category id).
    ToggleCategory(String),
    /// Fetch images for posts coming into view.
    LoadMedia(Vec<MediaKey>),
    /// Open the current team's channel with this `name`, if a member.
    OpenChannelByName(String),
}

/// Hand-written so the password and MFA code never show up in `Debug` output.
impl fmt::Debug for Intent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Intent::Login {
                server,
                login_id,
                password: _,
                mfa,
            } => f
                .debug_struct("Login")
                .field("server", server)
                .field("login_id", login_id)
                .field("password", &"<redacted>")
                .field("mfa", &mfa.as_ref().map(|_| "<redacted>"))
                .finish(),
            Intent::SelectTeam(id) => f.debug_tuple("SelectTeam").field(id).finish(),
            Intent::OpenChannel(id) => f.debug_tuple("OpenChannel").field(id).finish(),
            Intent::LoadOlder => f.write_str("LoadOlder"),
            Intent::Send { channel_id, text } => f
                .debug_struct("Send")
                .field("channel_id", channel_id)
                .field("text", text)
                .finish(),
            Intent::Logout => f.write_str("Logout"),
            Intent::WindowFocused(on) => f.debug_tuple("WindowFocused").field(on).finish(),
            Intent::ToggleCategory(id) => f.debug_tuple("ToggleCategory").field(id).finish(),
            Intent::LoadMedia(keys) => f.debug_tuple("LoadMedia").field(keys).finish(),
            Intent::OpenChannelByName(n) => f.debug_tuple("OpenChannelByName").field(n).finish(),
        }
    }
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
    /// WebSocket heartbeat and connect timeouts.
    pub ws: WsConfig,
    /// Test-only: connect the WebSocket here instead of the server's URL.
    pub ws_url_override: Option<Url>,
    /// How often to poll DM partners' presence while connected.
    pub presence_interval: Duration,
    /// At most one mark-as-read call per channel per this interval.
    pub mark_viewed_interval: Duration,
    /// At most one team-unreads refresh per this interval.
    pub team_unreads_interval: Duration,
}

impl EngineConfig {
    /// Defaults: 60 posts per page, 1 s to 30 s backoff, default `WsConfig`,
    /// no WS override, presence every 60 s, mark-as-read at most every 2 s
    /// per channel, team unreads at most every 5 s.
    pub fn new(token_store: Arc<dyn TokenStore>) -> EngineConfig {
        EngineConfig {
            token_store,
            page_size: 60,
            backoff: Backoff::default(),
            ws: WsConfig::default(),
            ws_url_override: None,
            presence_interval: Duration::from_secs(60),
            mark_viewed_interval: Duration::from_secs(2),
            team_unreads_interval: Duration::from_secs(5),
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
    /// Retry a failed catch-up while the socket is up.
    CatchUp,
    /// Presence poll or a throttled call is due.
    Tick,
}

enum Event {
    Intent(Intent),
    Ws(Box<Option<Result<WsEvent, ApiError>>>),
    Timer(TimerKind),
    Media(media::MediaEvent),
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
    /// The `Resume` or `Reconnect` timer.
    timer: Option<(Instant, TimerKind)>,
    /// When to retry a failed catch-up.
    catch_up_timer: Option<Instant>,
    resume_attempt: u32,
    reconnect_attempt: u32,
    catch_up_attempt: u32,
    /// Set when the socket drops: posts newer than this may have been missed.
    /// Kept (and only ever lowered) until a catch-up succeeds, because REST
    /// results seen in the meantime move `Store::newest_seen_at` past the gap.
    catch_up_since: Option<i64>,
    /// When the initial load finished; the first `Hello` takes it.
    loaded_at: Option<Instant>,
    last_view: Option<ViewModel>,
    /// Server to prefill on the login form; kept across sign-outs.
    last_server: Option<String>,
    /// Whether the current socket has said `Hello`.
    hello_seen: bool,
    /// Consecutive sockets that closed before `Hello`.
    drops_before_hello: u32,
    /// When to poll presence next (only while connected).
    presence_at: Option<Instant>,
    view_throttle: Throttle<String>,
    unreads_throttle: Throttle<()>,
    media: media::Media,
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
            view_throttle: Throttle::new(config.mark_viewed_interval),
            unreads_throttle: Throttle::new(config.team_unreads_interval),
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
            catch_up_timer: None,
            resume_attempt: 0,
            reconnect_attempt: 0,
            catch_up_attempt: 0,
            catch_up_since: None,
            loaded_at: None,
            last_view: None,
            last_server: None,
            hello_seen: false,
            drops_before_hello: 0,
            presence_at: None,
            media: media::Media::new(),
        }
    }

    async fn run(mut self, mut intents: mpsc::UnboundedReceiver<Intent>) {
        self.emit();
        self.startup().await;
        self.emit();
        loop {
            let tick = self.next_tick();
            let event = tokio::select! {
                intent = intents.recv() => match intent {
                    Some(intent) => Event::Intent(intent),
                    None => Event::Shutdown,
                },
                ws = next_ws(&mut self.ws) => Event::Ws(Box::new(ws)),
                media = self.media.next() => Event::Media(media),
                kind = wait_timer(self.timer) => Event::Timer(kind),
                kind = wait_timer(self.catch_up_timer.map(|at| (at, TimerKind::CatchUp))) => {
                    Event::Timer(kind)
                }
                kind = wait_timer(tick.map(|at| (at, TimerKind::Tick))) => {
                    Event::Timer(kind)
                }
            };
            match event {
                Event::Intent(intent) => self.handle_intent(intent).await,
                Event::Ws(event) => self.handle_ws(*event).await,
                Event::Timer(kind) => self.timer_fired(kind).await,
                Event::Media(event) => self.media.handle(event),
                Event::Shutdown => break,
            }
            self.emit();
        }
        tracing::debug!("engine stopped");
    }

    async fn timer_fired(&mut self, kind: TimerKind) {
        match kind {
            TimerKind::Resume => {
                self.timer = None;
                self.resume().await;
            }
            TimerKind::Reconnect => {
                self.timer = None;
                self.connect_ws().await;
            }
            TimerKind::CatchUp => {
                self.catch_up_timer = None;
                self.retry_catch_up().await;
            }
            TimerKind::Tick => self.tick().await,
        }
    }

    /// Sends a view snapshot if it differs from the last one sent.
    fn emit(&mut self) {
        let mut view = build_view(
            &self.store,
            &self.session,
            &self.conn,
            self.error.as_deref(),
        );
        view.last_server = self.last_server.clone();
        view.media = self.media.cache.snapshot();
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
        self.catch_up_timer = None;
        self.resume_attempt = 0;
        self.reconnect_attempt = 0;
        self.catch_up_attempt = 0;
        self.catch_up_since = None;
        self.loaded_at = None;
        self.error = None;
        self.conn = ConnState::Offline;
        self.hello_seen = false;
        self.drops_before_hello = 0;
        self.presence_at = None;
        self.view_throttle.clear();
        self.unreads_throttle.clear();
        self.media.reset();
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

    /// Ends a user-triggered REST action: success clears a previous error.
    fn rest_done(&mut self, result: Result<(), ApiError>) {
        match result {
            Ok(()) => self.error = None,
            Err(error) => self.rest_failed(error),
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
        self.last_server = Some(saved.server.clone());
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
            Intent::WindowFocused(focused) => self.window_focused(focused).await,
            Intent::ToggleCategory(id) => self.toggle_category(id).await,
            Intent::LoadMedia(keys) => self.load_media(&keys),
            Intent::OpenChannelByName(name) => self.open_channel_by_name(&name).await,
        }
    }

    async fn login(&mut self, server: &str, login_id: &str, password: &str, mfa: Option<&str>) {
        self.reset();
        self.set_session(SessionState::LoggingIn);
        let mut client = match Client::new(server) {
            Ok(client) => {
                self.last_server = Some(client.server_url().to_string());
                client
            }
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
        self.error = None;
        // Only teams and the current team's channels, members and categories
        // are required; any other failure shows an error and is skipped.
        if let Some(config) = self.optional(client.client_config().await)? {
            self.store.crt_server = config.collapsed_threads;
        }
        for p in self
            .optional(client.my_preferences().await)?
            .unwrap_or_default()
        {
            self.store.preferences.insert((p.category, p.name), p.value);
        }
        if let Some(team_id) = self.store.current_team.clone() {
            self.sync_team(&client, &team_id).await?;
        }
        self.resume_attempt = 0;
        let opened = self.open_default(&client).await;
        self.optional(opened)?;
        self.unreads_throttle.note((), Instant::now());
        let unreads = self.fetch_team_unreads(&client).await;
        self.optional(unreads)?;
        let presence = self.poll_presence(&client).await;
        self.optional(presence)?;
        let users = self.fetch_missing_users(&client).await;
        self.optional(users)?;
        self.emit();
        self.loaded_at = Some(Instant::now());
        if self.ws.is_none() && self.timer.is_none() {
            // Posts between the load and the first `Hello` would be missed.
            let seen = self.store.newest_seen_at;
            self.catch_up_since = (seen > 0).then_some(seen);
            self.connect_ws().await;
        }
        Ok(())
    }

    /// Loads a team's channels, members and categories if needed, then opens
    /// its default channel.
    async fn load_team(&mut self, client: &Client, team_id: &str) -> Result<(), ApiError> {
        if !self.store.team_channels.contains_key(team_id) {
            self.sync_team(client, team_id).await?;
        }
        self.open_default(client).await
    }

    /// Opens a channel, marks it read if focused (locally and on the server,
    /// before the page fetch so a failed fetch can't leave them disagreeing)
    /// and fetches its first page if it was never loaded.
    async fn show_channel(&mut self, client: &Client, channel_id: String) -> Result<(), ApiError> {
        let prev = self.store.open_channel.replace(channel_id.clone());
        let prev = prev.filter(|p| *p != channel_id);
        // An engine-made switch in the background (the open channel went
        // away) stays unread until the window regains focus.
        let focused = self.store.focused;
        if focused {
            self.store.apply_viewed(&channel_id, now_ms());
        }
        self.emit();
        let mut viewed = Ok(());
        if focused {
            self.view_throttle.note(channel_id.clone(), Instant::now());
            viewed = client.view_channel(&channel_id, prev.as_deref()).await;
        }
        if !self.paging.contains_key(&channel_id) {
            self.fetch_page(client, &channel_id).await?;
        }
        viewed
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
            self.fetch_missing_users(&client).await?;
            // The team just left now shows the server's badge.
            self.refresh_team_unreads(&client).await.map(|_| ())
        }
        .await;
        self.rest_done(result);
    }

    async fn open_channel(&mut self, channel_id: String) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.media.cache.clear_failed();
        let result = async {
            self.show_channel(&client, channel_id).await?;
            self.fetch_missing_users(&client).await
        }
        .await;
        self.rest_done(result);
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
        self.rest_done(result);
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
                if self.store.upsert_post(post.clone()) {
                    self.store.apply_posted(&post, &[]);
                }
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
        if let Some(client) = self.client.clone() {
            let revoke = async move {
                if let Err(error) = client.logout().await {
                    tracing::debug!(%error, "logout request failed; signing out locally");
                }
            };
            if matches!(self.session, SessionState::LoggedIn { .. }) {
                revoke.await;
            } else {
                // Still starting: the server is unreachable or failing, so
                // revoke in the background and sign out locally now.
                tokio::spawn(revoke);
            }
        }
        self.config.token_store.clear();
        self.reset();
        self.set_session(SessionState::LoggedOut { notice: None });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_debug_redacts_password_and_mfa() {
        let s = format!(
            "{:?}",
            Intent::Login {
                server: "https://mm.example.com".into(),
                login_id: "alice".into(),
                password: "hunter2".into(),
                mfa: Some("123456".into()),
            }
        );
        assert!(!s.contains("hunter2") && !s.contains("123456"), "{s}");
        assert!(s.contains("alice") && s.contains("mm.example.com"), "{s}");
        let s = format!("{:?}", Intent::OpenChannel("c1".into()));
        assert_eq!(s, r#"OpenChannel("c1")"#);
        let s = format!("{:?}", Intent::WindowFocused(true));
        assert_eq!(s, "WindowFocused(true)");
        let s = format!("{:?}", Intent::ToggleCategory("cat".into()));
        assert_eq!(s, r#"ToggleCategory("cat")"#);
    }

    #[test]
    fn backoff_doubles_up_to_max() {
        let b = Backoff::default();
        let secs: Vec<u64> = (1..=7).map(|a| b.delay(a).as_secs()).collect();
        assert_eq!(secs, [1, 2, 4, 8, 16, 30, 30]);
        assert_eq!(b.delay(100), Duration::from_secs(30));
    }
}
