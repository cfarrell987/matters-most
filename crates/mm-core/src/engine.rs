//! The engine: one tokio task that owns all state, turns `Intent`s into REST
//! and WebSocket work, and publishes `ViewModel` snapshots.

mod connection;
mod effects;
mod intents;
mod interactions;
mod media;
mod notify;
mod session;
mod threads;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use mm_api::{ApiError, Client, WsConfig, WsConnection, WsEvent};
use tokio::sync::mpsc;
use tokio::time::Instant;
use url::Url;

use crate::session::TokenStore;
use crate::settings::SettingsStore;
use crate::store::Store;
use crate::threads::INBOX_PAGE_SIZE;
use crate::view::{ConnState, SessionState, ViewModel, build_view};
use effects::{Throttle, now_ms};
pub use intents::{Intent, Output};

const EXPIRED_NOTICE: &str = "Session expired, please sign in again";
const UNREACHABLE: &str = "Can't reach server";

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
    /// This app's own choices, such as the reply mode.
    pub settings: Arc<dyn SettingsStore>,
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
    /// At most one mark-thread-read call per thread per this interval.
    pub thread_read_interval: Duration,
    /// At most one inbox-totals refresh per this interval.
    pub thread_totals_interval: Duration,
    /// Threads per inbox page. The store counts a page shorter than
    /// `INBOX_PAGE_SIZE` as the last, so keep the two equal.
    pub inbox_page_size: u32,
}

impl EngineConfig {
    /// Defaults: 60 posts per page, 1 s to 30 s backoff, default `WsConfig`,
    /// no WS override, presence every 60 s, mark-as-read at most every 2 s
    /// per channel, team unreads at most every 5 s, thread reads (per
    /// thread) and inbox totals at most every 5 s, 25 threads per inbox page.
    pub fn new(token_store: Arc<dyn TokenStore>, settings: Arc<dyn SettingsStore>) -> EngineConfig {
        EngineConfig {
            token_store,
            settings,
            page_size: 60,
            backoff: Backoff::default(),
            ws: WsConfig::default(),
            ws_url_override: None,
            presence_interval: Duration::from_secs(60),
            mark_viewed_interval: Duration::from_secs(2),
            team_unreads_interval: Duration::from_secs(5),
            thread_read_interval: Duration::from_secs(5),
            thread_totals_interval: Duration::from_secs(5),
            inbox_page_size: INBOX_PAGE_SIZE,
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
    /// Set when the initial load opens the socket; the first `Hello` after
    /// it takes it and refreshes only what counts unreads.
    fresh_load: bool,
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
    thread_read_throttle: Throttle<String>,
    totals_throttle: Throttle<()>,
    /// The open thread has replies not yet marked read: the window was
    /// unfocused when it opened or when a reply arrived.
    thread_read_due: bool,
    thread_reads: threads::HeldReads,
    media: media::Media,
    interactions: interactions::Interactions,
    notified: notify::Notified,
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
            thread_read_throttle: Throttle::new(config.thread_read_interval),
            totals_throttle: Throttle::new(config.thread_totals_interval),
            thread_read_due: false,
            thread_reads: Default::default(),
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
            fresh_load: false,
            last_view: None,
            last_server: None,
            hello_seen: false,
            drops_before_hello: 0,
            presence_at: None,
            media: media::Media::new(),
            interactions: Default::default(),
            notified: Default::default(),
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
            // Typing changes nothing in the store, so it needs no new view.
            let quiet = matches!(&event, Event::Intent(Intent::Typing { .. }));
            match event {
                Event::Intent(intent) => self.handle_intent(intent).await,
                Event::Ws(event) => self.handle_ws(*event).await,
                Event::Timer(kind) => self.timer_fired(kind).await,
                Event::Media(event) => self.media.handle(event),
                Event::Shutdown => break,
            }
            if !quiet {
                self.emit();
            }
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
            self.media.cache.snapshot(),
        );
        view.last_server = self.last_server.clone();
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
            Intent::Send {
                channel_id,
                text,
                root_id,
            } => self.send(channel_id, text, root_id).await,
            Intent::Logout => self.logout().await,
            Intent::WindowFocused(focused) => self.window_focused(focused).await,
            Intent::ToggleCategory(id) => self.toggle_category(id).await,
            Intent::LoadMedia(keys) => self.load_media(&keys),
            Intent::OpenChannelByName(name) => self.open_channel_by_name(&name).await,
            Intent::SetScale(scale) => self.media.set_scale(scale),
            Intent::OpenThread(root_id) => self.open_thread(root_id).await,
            Intent::CloseThread => {
                self.store.open_thread = None;
                self.thread_read_due = false;
            }
            Intent::ShowThreads => self.show_threads().await,
            Intent::LoadMoreThreads => self.load_more_threads().await,
            Intent::FollowThread { root_id, follow } => self.follow_thread(root_id, follow).await,
            Intent::SetReplyMode(mode) => self.set_reply_mode(mode).await,
            Intent::AddReaction { post_id, emoji } => self.react(post_id, emoji, true).await,
            Intent::RemoveReaction { post_id, emoji } => self.react(post_id, emoji, false).await,
            Intent::EditPost { post_id, text } => self.edit_post(post_id, text).await,
            Intent::DeletePost(post_id) => self.delete_post(post_id).await,
            Intent::Typing {
                channel_id,
                root_id,
            } => self.typing(channel_id, root_id).await,
            Intent::LoadCustomEmoji => self.load_custom_emoji().await,
            Intent::OpenNotice {
                channel_id,
                team_id,
                root_id,
            } => self.open_notice(channel_id, team_id, root_id).await,
        }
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
        let collapsed = self.store.crt_enabled();
        let list = client
            .channel_posts(channel_id, page, self.config.page_size, collapsed)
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
            self.load_inbox(&client).await?;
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
        self.store.threads_view = false;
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

    async fn send(&mut self, channel_id: String, text: String, root_id: Option<String>) {
        let Some(client) = self.client.clone() else {
            let _ = self.out.send(Output::SendFailed {
                text,
                error: "Not sent: not signed in".to_string(),
                root_id,
            });
            return;
        };
        match client
            .create_post(&channel_id, &text, root_id.as_deref())
            .await
        {
            Ok(post) => {
                // Its WebSocket event will find it stored and count nothing.
                if self.store.upsert_post(post.clone()) {
                    self.store.apply_posted(&post, &[]);
                    self.store.apply_reply(&post, 1);
                }
                self.emit();
                let _ = self.out.send(Output::SendOk { root_id });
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
                    root_id,
                });
            }
        }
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
