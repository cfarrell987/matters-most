# matters-most Plan 1: Walking Skeleton Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A native app that signs in to a Mattermost 11.4 server, remembers the session, shows teams and channels, and reads and sends plain-text messages live over the WebSocket.

**Architecture:** Cargo workspace with three crates. `mm-api` is a typed REST + WebSocket client. `mm-core` owns all state in an async engine task: it takes `Intent`s and publishes `Arc<ViewModel>` snapshots. `mm-desktop` is an iced app that renders the latest `ViewModel` and sends `Intent`s. No UI code in `mm-api`/`mm-core`.

**Tech Stack:** Rust 1.90 (edition 2024), iced 0.14 (features `tokio`), tokio 1.55, reqwest 0.13 (`json`, `rustls`), tokio-tungstenite 0.30 (`rustls-tls-native-roots`), serde/serde_json, url 2.5, thiserror 2, tracing 0.1, keyring 3.6 (`apple-native`, `windows-native`, `sync-secret-service`, `crypto-rust`), futures-util 0.3. Dev: wiremock 0.6, tokio-test where needed.

**Spec:** `docs/superpowers/specs/2026-12-24-native-mattermost-client-design.md`

## Milestone roadmap (this plan is milestone 1)

1. **Walking skeleton** (this plan): login, session persistence, teams, flat channel list, plain-text messages, send, live updates, reconnect.
2. **Sidebar & unreads:** server sidebar categories, channel members, unread and mention badges, mark-as-read, DM/GM labels with status.
3. **Rich messages:** Markdown (Mattermost flavour), emoji incl. custom, syntax highlighting, inline images, system messages, bot attachments, file placeholders, virtualised message list.
4. **Threads & interactions:** thread panel, CRT on (Threads view, follow/unfollow) then CRT off, in-app CRT toggle, reactions, edit/delete, typing indicators, optimistic sends.
5. **Cache, notifications, performance:** SQLite cache (1,000 posts/channel, wiped on sign-out), native notifications, memory and latency measurement against spec targets on all three OSes.

Each milestone gets its own plan, written after the previous one ships.

## Global Constraints

- No web view or embedded browser engine of any kind (spec anti-goal).
- Target server: Mattermost **v11.4.0**; test image `mattermost/mattermost-preview:11.4.0`. Older servers are not a goal.
- Platforms: Linux (X11 + Wayland), Windows 10+, macOS 12+. No OS-specific code outside `keyring` features in this plan.
- No Mattermost logos or branding. App name: **matters-most**. Window title: `matters-most`.
- `mm-api` and `mm-core` must not depend on iced.
- Auth: `Authorization: Bearer <token>` on every REST call and on the WebSocket upgrade.
- Token lives only in the OS keychain (service `matters-most`, account `session`), never on disk or in logs.
- Rust stable 1.90; `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --check` pass at every commit.

## Review Focus

1. **Server URL typed loosely** (`chat.example.com`, `https://chat.example.com/`, `https://example.com/mattermost`): a person expects it to just work, subpath kept. → Task 2 test `normalizes_server_urls`.
2. **Saved token expired or revoked** at startup: expect the login screen with "Session expired, please sign in again", the bad token cleared, no retry loop. → Task 7 test `resume_with_revoked_token_clears_and_asks_login`.
3. **Network drops / laptop sleeps** while the app is open: expect "Reconnecting…", then the missed messages appear without duplicates. → Task 7 test `reconnect_catches_up_missed_posts`.
4. **Own message arrives twice** (REST response and WebSocket `posted`): expect one copy. → Task 5 test `upsert_same_post_twice_keeps_one`.
5. **Send fails** (offline, 403 in a read-only channel): expect an error line and the typed text kept in the compose box. → Task 7 test `send_failure_reports_error_and_returns_text`; Task 8 keeps the draft until a `SendOk`.

---

### Task 1: Repository, workspace and API models

**Files:**
- Create: `.gitignore`, `Cargo.toml` (workspace), `rust-toolchain.toml`, `crates/mm-api/Cargo.toml`, `crates/mm-api/src/lib.rs`, `crates/mm-api/src/models.rs`, `crates/mm-core/Cargo.toml`, `crates/mm-core/src/lib.rs`, `crates/mm-desktop/Cargo.toml`, `crates/mm-desktop/src/main.rs`
- Test: `crates/mm-api/tests/models.rs`, `crates/mm-api/tests/fixtures/*.json`

**Interfaces:**
- Produces (in `mm_api::models`, all `#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]`, unknown fields ignored, missing fields `#[serde(default)]`):
  - `User { id: String, username: String, first_name: String, last_name: String, nickname: String }`
  - `Team { id: String, name: String, display_name: String }`
  - `enum ChannelType { Open /*"O"*/, Private /*"P"*/, Direct /*"D"*/, Group /*"G"*/ }`
  - `Channel { id: String, team_id: String, #[serde(rename="type")] kind: ChannelType, name: String, display_name: String, last_post_at: i64 }`
  - `Post { id: String, create_at: i64, update_at: i64, delete_at: i64, user_id: String, channel_id: String, root_id: String, message: String, #[serde(rename="type")] kind: String, props: serde_json::Value }`
  - `PostList { order: Vec<String>, posts: HashMap<String, Post>, next_post_id: String, prev_post_id: String }`
  - `ApiErrorBody { id: String, message: String, status_code: u16 }`

- [ ] **Step 1:** `git init`, add `.gitignore` (`/target`), workspace `Cargo.toml` with `resolver = "3"`, `members = ["crates/*"]`, shared `[workspace.dependencies]` pinned to the versions in Tech Stack, `rust-toolchain.toml` with `channel = "1.90"` and `components = ["clippy","rustfmt"]`. `mm-desktop` main prints nothing yet (`fn main() {}`); `mm-core` depends on `mm-api`; `mm-desktop` on both.
- [ ] **Step 2: Write failing tests** in `crates/mm-api/tests/models.rs` deserializing fixtures captured from the API docs shapes:
  - `channel_types_deserialize`: `"O","P","D","G"` → the four variants.
  - `post_list_deserializes`: fixture with 2 posts → `order.len()==2`, `posts["p1"].message=="hello"`, `posts["p1"].root_id==""`.
  - `user_ignores_unknown_fields`: fixture with extra fields (`props`, `timezone`, `notify_props`) parses; `nickname` missing → `""`.
- [ ] **Step 3:** Run `cargo test -p mm-api --test models` → FAIL (types missing).
- [ ] **Step 4:** Implement the models in `crates/mm-api/src/models.rs`, re-exported from `lib.rs`.
- [ ] **Step 5:** Run `cargo test -p mm-api && cargo clippy --workspace --all-targets -- -D warnings && cargo fmt --check` → PASS.
- [ ] **Step 6: Commit** — also add the spec and this plan: `git add -A && git commit -m "Workspace scaffold and Mattermost API models"`.

### Task 2: REST client core — URLs, auth, errors

**Files:**
- Create: `crates/mm-api/src/client.rs`, `crates/mm-api/src/error.rs`
- Test: `crates/mm-api/tests/client_auth.rs`

**Interfaces:**
- Produces:
  - `enum ApiError { Http { status: u16, id: String, message: String }, MfaRequired, Unauthorized, Network(String), Decode(String), InvalidUrl(String) }` (`thiserror`, `Clone`). `Unauthorized` = any 401 except MFA.
  - `pub const MFA_REQUIRED_ERROR_ID: &str = "mfa.validate_token.authenticate.app_error";` — a 401 with this `id` maps to `MfaRequired`. Verify the id against the 11.4 server in Task 9 and fix the constant if it differs.
  - `pub fn normalize_server_url(input: &str) -> Result<Url, ApiError>` — trims whitespace, adds `https://` if no scheme, keeps subpath, guarantees a trailing `/`.
  - `#[derive(Clone)] pub struct Client` with `Client::new(server: &str) -> Result<Client, ApiError>` (API base = server + `api/v4/`), `fn server_url(&self) -> &Url`, `fn with_token(self, token: String) -> Client`, `fn token(&self) -> Option<&str>`.
  - `async fn login(&mut self, login_id: &str, password: &str, mfa_token: Option<&str>) -> Result<User, ApiError>` — `POST users/login` with JSON `{login_id, password, token}`; reads the `Token` response header into `self`.
  - Private helpers `get<T>`, `post<B,T>` that attach the bearer token and map non-2xx bodies via `ApiErrorBody`.

- [ ] **Step 1: Write failing tests** (wiremock):
  - `normalizes_server_urls`: `"chat.example.com"` → `https://chat.example.com/`; `"https://chat.example.com"` and `"https://chat.example.com/"` → same; `"https://example.com/mattermost"` → `https://example.com/mattermost/`; `"http://localhost:8065"` → `http://localhost:8065/`; `""` → `InvalidUrl`.
  - `login_stores_token_from_header`: mock returns 200, user JSON, header `Token: abc` → `client.token()==Some("abc")`, returned `user.username` matches; request body has `login_id` and `password`.
  - `login_mfa_required`: 401 with body id = `MFA_REQUIRED_ERROR_ID` → `Err(MfaRequired)`.
  - `login_bad_password_is_unauthorized`: 401 with another id → `Err(Unauthorized)`.
  - `server_error_maps_to_http`: 500 `{id:"x",message:"boom",status_code:500}` → `Http{status:500,id:"x",message:"boom"}`.
- [ ] **Step 2:** `cargo test -p mm-api --test client_auth` → FAIL.
- [ ] **Step 3:** Implement `error.rs` and `client.rs`. One shared `reqwest::Client` per `Client` (cloned cheaply); user agent `matters-most/<crate version>`.
- [ ] **Step 4:** Run tests, clippy, fmt → PASS.
- [ ] **Step 5: Commit** `"REST client: URL normalization, login, error mapping"`.

### Task 3: REST endpoints for the skeleton

**Files:**
- Modify: `crates/mm-api/src/client.rs`
- Test: `crates/mm-api/tests/client_endpoints.rs`

**Interfaces:**
- Produces (methods on `Client`, all `async`, `Result<_, ApiError>`):
  - `me() -> User` — `GET users/me`
  - `my_teams() -> Vec<Team>` — `GET users/me/teams`
  - `my_channels(team_id: &str) -> Vec<Channel>` — `GET users/me/teams/{team_id}/channels`
  - `users_by_ids(ids: &[String]) -> Vec<User>` — `POST users/ids` (body: JSON array); empty input returns `vec![]` without a request
  - `channel_posts(channel_id: &str, page: u32, per_page: u32) -> PostList` — `GET channels/{id}/posts?page=&per_page=`
  - `channel_posts_since(channel_id: &str, since_ms: i64) -> PostList` — `GET channels/{id}/posts?since=`
  - `create_post(channel_id: &str, message: &str, root_id: Option<&str>) -> Post` — `POST posts`
  - `logout() -> ()` — `POST users/logout`, errors ignored by callers

- [ ] **Step 1: Write failing tests**, one per endpoint: path, method and `Authorization: Bearer t` header match; the decoded result equals the fixture. Plus `users_by_ids_empty_makes_no_request` (wiremock `expect(0)`) and `requests_use_server_subpath` (client built with `{mock}/mattermost` hits `/mattermost/api/v4/users/me`).
- [ ] **Step 2:** `cargo test -p mm-api --test client_endpoints` → FAIL.
- [ ] **Step 3:** Implement the methods using the Task 2 helpers.
- [ ] **Step 4:** Tests, clippy, fmt → PASS.
- [ ] **Step 5: Commit** `"REST endpoints: me, teams, channels, users, posts"`.

### Task 4: WebSocket client

**Files:**
- Create: `crates/mm-api/src/ws.rs`
- Test: `crates/mm-api/tests/ws.rs`

**Interfaces:**
- Produces:
  - `enum WsEvent { Hello { server_version: String, connection_id: String }, Posted(Post), PostEdited(Post), PostDeleted(Post), Other(String) }`
  - `fn parse_event(text: &str) -> Result<Option<WsEvent>, ApiError>` — returns `None` for action replies (messages with `seq_reply` and no `event`). In `posted`/`post_edited`/`post_deleted`, `data.post` is a **JSON string containing the post**: decode twice.
  - `fn websocket_url(server: &Url) -> Url` — `https→wss`, `http→ws`, path + `api/v4/websocket`.
  - `struct WsConnection` with `async fn connect(server: &Url, token: &str) -> Result<WsConnection, ApiError>` (bearer header on the upgrade request) and `async fn next_event(&mut self) -> Option<Result<WsEvent, ApiError>>` — `None` when the socket closes; skips non-text frames and `None` parses; pings are answered by tungstenite.
  - `Client::websocket(&self) -> Result<WsConnection, ApiError>` convenience wrapper (needs a token, else `Unauthorized`).

- [ ] **Step 1: Write failing tests:**
  - `parses_posted_with_double_encoded_post`: `{"event":"posted","data":{"post":"{\"id\":\"p1\",\"message\":\"hi\",...}"},"broadcast":{},"seq":3}` → `Posted(post)` with `post.id=="p1"`.
  - `parses_hello`, `parses_edited_and_deleted`, `unknown_event_is_other` (`"typing"` → `Other("typing")`), `action_reply_is_none` (`{"status":"OK","seq_reply":1}`).
  - `websocket_url_maps_schemes`: `https://a.b/mm/` → `wss://a.b/mm/api/v4/websocket`; `http://localhost:8065/` → `ws://localhost:8065/api/v4/websocket`.
  - `connects_and_streams_events`: spin up a `tokio_tungstenite::accept_hdr_async` server on `127.0.0.1:0`. Assert the upgrade request carries `Authorization: Bearer t`. The server sends hello then posted then closes; `next_event` yields `Hello`, `Posted`, then `None`.
- [ ] **Step 2:** `cargo test -p mm-api --test ws` → FAIL.
- [ ] **Step 3:** Implement `ws.rs`.
- [ ] **Step 4:** Tests, clippy, fmt → PASS.
- [ ] **Step 5: Commit** `"WebSocket client and event parsing"`.

### Task 5: Core store and view model

**Files:**
- Create: `crates/mm-core/src/store.rs`, `crates/mm-core/src/view.rs`
- Test: unit tests in `store.rs` and `view.rs` (`#[cfg(test)]`)

**Interfaces:**
- Consumes: `mm_api::models::*`.
- Produces:
  - `#[derive(Default)] pub struct Store { pub me: Option<User>, pub teams: Vec<Team>, pub current_team: Option<String>, pub channels: HashMap<String, Channel>, pub team_channels: HashMap<String, Vec<String>>, pub users: HashMap<String, User>, pub posts: HashMap<String, Post>, pub channel_posts: HashMap<String, Vec<String>>, pub open_channel: Option<String>, pub newest_seen_at: i64 }`
  - `Store::set_channels(&mut self, team_id: &str, channels: Vec<Channel>)` — order: Open/Private by `display_name` (case-insensitive), then Direct/Group by `last_post_at` descending.
  - `Store::merge_post_list(&mut self, channel_id: &str, list: PostList)` and `Store::upsert_post(&mut self, post: Post)`. Rules: `channel_posts[c]` is ascending by `create_at`, ties broken by id; an id is never present twice; an incoming post replaces the stored one only if `update_at >=` the stored one's; `delete_at > 0` removes it from `channel_posts`; `newest_seen_at = max(newest_seen_at, create_at, update_at)`.
  - `Store::missing_user_ids(&self) -> Vec<String>` — authors of stored posts plus the other members of DM channels (parsed from `name` = `"<id>__<id>"`) that are not in `users`; sorted and deduplicated.
  - `Store::channel_label(&self, channel: &Channel) -> String` — DM: the other user's `username` (yourself: `"<username> (you)"`; unknown: `"Direct message"`); Group: `display_name`; otherwise `display_name`.
  - In `view.rs`: `#[derive(Debug, Clone, PartialEq)] pub struct ViewModel { pub session: SessionState, pub connection: ConnState, pub teams: Vec<TeamItem>, pub current_team: Option<String>, pub channels: Vec<ChannelItem>, pub open_channel: Option<String>, pub posts: Vec<PostItem>, pub error: Option<String> }`
  - `enum SessionState { Starting, LoggedOut { notice: Option<String> }, MfaNeeded, LoggingIn, LoggedIn { username: String } }`; `enum ConnState { Offline, Connecting, Connected, Reconnecting { attempt: u32 } }`
  - `TeamItem { id, display_name }`, `ChannelItem { id, label: String, kind: ChannelType }`, `PostItem { id, author: String, create_at: i64, message: String, is_system: bool }` (`is_system` = `kind` starts with `"system_"`; author = username or `"…"` if unknown)
  - `pub fn build_view(store: &Store, session: &SessionState, conn: &ConnState, error: Option<&str>) -> ViewModel` — posts are those of `open_channel`, in order, replies included (threads arrive in milestone 4).

- [ ] **Step 1: Write failing tests:** `upsert_same_post_twice_keeps_one`, `upsert_orders_by_create_at`, `older_edit_does_not_overwrite_newer`, `deleted_post_removed_from_channel`, `merge_post_list_dedupes_with_existing`, `newest_seen_at_tracks_max`, `channels_sorted_named_then_dms_by_recency`, `dm_label_uses_other_username`, `dm_label_unknown_user_placeholder`, `self_dm_label`, `missing_user_ids_includes_dm_partners`, `build_view_shows_open_channel_posts_with_authors`.
- [ ] **Step 2:** `cargo test -p mm-core` → FAIL.
- [ ] **Step 3:** Implement `store.rs` and `view.rs`.
- [ ] **Step 4:** Tests, clippy, fmt → PASS.
- [ ] **Step 5: Commit** `"Core store, ordering rules and view model"`.

### Task 6: Token storage

**Files:**
- Create: `crates/mm-core/src/session.rs`
- Test: unit tests in `session.rs`

**Interfaces:**
- Produces:
  - `#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)] pub struct SavedSession { pub server: String, pub token: String }`
  - `pub trait TokenStore: Send + Sync + 'static { fn load(&self) -> Option<SavedSession>; fn save(&self, s: &SavedSession) -> Result<(), String>; fn clear(&self); }`
  - `pub struct KeyringStore;` — keyring entry service `"matters-most"`, account `"session"`, secret = `SavedSession` as JSON; `load` returns `None` on any error or bad JSON.
  - `#[derive(Default, Clone)] pub struct MemoryStore(Arc<Mutex<Option<SavedSession>>>)` for tests.

- [ ] **Step 1: Write failing tests** for `MemoryStore`: `save_then_load_roundtrips`, `clear_removes`. Add `keyring_roundtrip` marked `#[ignore]` (it needs a desktop keychain; run manually in Task 9).
- [ ] **Step 2:** `cargo test -p mm-core session` → FAIL.
- [ ] **Step 3:** Implement `session.rs`.
- [ ] **Step 4:** Tests, clippy, fmt → PASS. Then run `cargo test -p mm-core keyring_roundtrip -- --ignored` on the dev machine → PASS.
- [ ] **Step 5: Commit** `"Session token storage in OS keychain"`.

### Task 7: Engine — login, initial load, live sync, reconnect

**Files:**
- Create: `crates/mm-core/src/engine.rs`
- Test: `crates/mm-core/tests/engine.rs` (wiremock for REST plus the local tungstenite server helper from Task 4, copied into `crates/mm-core/tests/support/mod.rs`)

**Interfaces:**
- Consumes: `Client`, `WsConnection`, `WsEvent` (Tasks 2–4), `Store`, `build_view`, `ViewModel` (Task 5), `TokenStore`, `SavedSession` (Task 6).
- Produces:
  - `pub enum Intent { Login { server: String, login_id: String, password: String, mfa: Option<String> }, SelectTeam(String), OpenChannel(String), LoadOlder, Send { channel_id: String, text: String }, Logout }`
  - `pub enum Output { View(Arc<ViewModel>), SendOk, SendFailed { text: String, error: String } }`
  - `pub struct EngineConfig { pub token_store: Arc<dyn TokenStore>, pub page_size: u32 /*60*/, pub backoff: Backoff }`, `pub struct Backoff { pub initial: Duration /*1s*/, pub max: Duration /*30s*/ }`
  - `pub fn spawn(config: EngineConfig) -> (mpsc::UnboundedSender<Intent>, mpsc::UnboundedReceiver<Output>)` — spawns one tokio task. That task is the only owner of `Store`. It emits `Output::View` after every change that alters the view model; it compares against the last one sent and skips duplicates.
- Behaviour:
  - Startup: `TokenStore::load` → if `Some`, `Client::with_token` + `me()`. `Unauthorized` → `clear()`, `LoggedOut { notice: Some("Session expired, please sign in again") }`. `None` → `LoggedOut { notice: None }`. Network error → stay `Starting`, keep retrying with the backoff, `error = "Can't reach server"`.
  - `Login`: `LoggingIn` → `login`. `MfaRequired` → `MfaNeeded`. `Unauthorized` → `LoggedOut { notice: Some("Wrong username or password") }`. Success → `save` the session, then the initial load.
  - Initial load: `my_teams`; select the first team (by `display_name`) if none is selected; `my_channels`; open the first Open channel; fetch `channel_posts(page 0)`, then `users_by_ids(missing_user_ids)`; then start the WebSocket.
  - `SelectTeam`: load that team's channels if not loaded and open its first channel. `OpenChannel`: set it open; fetch page 0 only if not loaded. `LoadOlder`: fetch the next page for the open channel; per-channel page counter; stop when `order` is empty.
  - WebSocket: `Connecting` → `Connected` on `Hello`. Feed `Posted`/`PostEdited`/`PostDeleted` into `upsert_post`, then fetch missing users. On close or error: `Reconnecting { attempt }`, wait `min(initial * 2^(attempt-1), max)`, reconnect. After each successful reconnect, call `channel_posts_since(newest_seen_at)` for every channel with loaded posts. A REST 401 at any time → `clear()`, logged out with the expired notice.
  - `Send`: `create_post`; on success `upsert_post` + `Output::SendOk`; on error `Output::SendFailed { text, error }` with a person-readable `error` (403 → `"You can't post in this channel"`, network → `"Not sent: offline"`).
  - `Logout`: `logout()` (ignore errors), `clear()`, reset `Store`, close the WebSocket, `LoggedOut { notice: None }`.
- Tests use `Backoff { initial: 10ms, max: 50ms }` and read outputs until a predicate holds, with a 5 s timeout.

- [ ] **Step 1: Write failing tests:** `no_saved_session_shows_login`, `login_success_saves_token_and_loads_first_channel`, `login_mfa_required_sets_mfa_needed`, `login_wrong_password_notice`, `resume_with_saved_token_skips_login`, `resume_with_revoked_token_clears_and_asks_login`, `websocket_posted_appears_in_view`, `reconnect_catches_up_missed_posts` (server closes the socket; the post created while it was down is served by the `since` mock; it appears exactly once), `send_success_emits_send_ok`, `send_failure_reports_error_and_returns_text`, `logout_clears_token_and_state`.
- [ ] **Step 2:** `cargo test -p mm-core --test engine` → FAIL.
- [ ] **Step 3:** Implement `engine.rs`. Single `tokio::select!` loop over intents, the WebSocket's `next_event`, and the reconnect timer. REST calls are awaited inside the loop. This is fine for the skeleton; parallel fetches come in milestone 5.
- [ ] **Step 4:** Tests, clippy, fmt → PASS.
- [ ] **Step 5: Commit** `"Engine: login, initial load, live sync, reconnect"`.

### Task 8: Desktop app

**Files:**
- Create: `crates/mm-desktop/src/main.rs`, `crates/mm-desktop/src/app.rs`, `crates/mm-desktop/src/login.rs`, `crates/mm-desktop/src/main_view.rs`, `crates/mm-desktop/src/bridge.rs`
- Test: unit tests in `app.rs` for `update` (pure state transitions; no rendering)

**Interfaces:**
- Consumes: `mm_core::{spawn, EngineConfig, Backoff, Intent, Output, ViewModel, SessionState, ConnState, KeyringStore}`.
- Produces:
  - `bridge.rs`: `pub fn engine_subscription() -> iced::Subscription<Message>` built with `Subscription::run` over `iced::stream::channel`. It spawns the engine with `KeyringStore`, first emits `Message::EngineReady(mpsc::UnboundedSender<Intent>)`, then maps each `Output` to `Message::Engine(Output)`.
  - `app.rs`: `pub struct App { intents: Option<UnboundedSender<Intent>>, view: Arc<ViewModel>, login: LoginForm, draft: String, sending: bool }`; `pub enum Message { EngineReady(..), Engine(Output), LoginServer(String), LoginUser(String), LoginPassword(String), LoginMfa(String), LoginSubmit, TeamClicked(String), ChannelClicked(String), DraftChanged(String), DraftSubmit, ScrolledToTop, LogoutClicked }`; `fn update(&mut self, m: Message) -> iced::Task<Message>`; `fn view(&self) -> iced::Element<'_, Message>`.
  - `main.rs`: `iced::application(App::new, App::update, App::view).title("matters-most").subscription(|_| engine_subscription()).theme(follow OS light/dark).run()`.
- UI:
  - **Login screen:** shown for `LoggedOut`/`MfaNeeded`/`LoggingIn`. Fields: server URL, username or email, password (secure), plus an MFA code field only when `MfaNeeded`. The notice is shown above the fields. The submit button is disabled while `LoggingIn`. The password is cleared from `LoginForm` after submit.
  - **Main screen:**
    - Narrow left column of team buttons (initials).
    - Channel sidebar (~240 px) listing `ChannelItem.label`, with the open one highlighted.
    - Centre: a header with the channel label, then a `scrollable` message list anchored to the bottom. Each row shows the author (bold), local `HH:MM` time and message text. System posts are muted/italic.
    - Below the list, a compose `text_input` that sends on Enter.
    - Footer status line: the connection state ("Connected", "Reconnecting (attempt n)…", "Offline") and `error`.
    - A "Sign out" button in the sidebar footer.
  - Draft rules: `DraftSubmit` with non-blank text sends `Intent::Send`, sets `sending = true` and keeps the draft. `SendOk` clears the draft. `SendFailed { text, .. }` restores `text` into the draft if the draft is empty.
  - `ScrolledToTop`: scrolling within 0.02 of the top (relative offset) sends `Intent::LoadOlder`, at most once until the next `View` arrives.
  - `Starting` shows a centred "Connecting…" placeholder.

- [ ] **Step 1: Write failing tests** on `App::update` (construct `App` with a test intents channel): `draft_kept_until_send_ok`, `send_failed_restores_text_into_empty_draft`, `blank_draft_does_not_send`, `login_submit_sends_intent_and_clears_password`, `scrolled_to_top_sends_load_older_once`.
- [ ] **Step 2:** `cargo test -p mm-desktop` → FAIL.
- [ ] **Step 3:** Implement the modules.
- [ ] **Step 4:** Tests, clippy, fmt → PASS; `cargo run -p mm-desktop` opens the login window.
- [ ] **Step 5: Commit** `"Desktop app: login, sidebar, message list, compose"`.

### Task 9: Live verification against Mattermost 11.4

**Files:**
- Create: `scripts/test-server.sh`, `crates/mm-api/tests/live.rs`, `docs/dev/testing.md`

**Interfaces:**
- Consumes: everything above.
- `scripts/test-server.sh up|down`:
  - `up`: runs `docker run -d --name mm-test -p 8065:8065 mattermost/mattermost-preview:11.4.0` and waits for `GET /api/v4/system/ping` to return 200.
  - It then uses `docker exec mm-test mmctl --local` to create the admin user `admin` / `Admin-Passw0rd!`, the user `alice`, the team `test`, and add both users to the team. These are test-only credentials; document them in `docs/dev/testing.md`.
- `live.rs`: every test returns early unless `MM_LIVE_URL` is set.

- [ ] **Step 1: Write live tests:** `live_login_and_list_channels` (login admin → `my_teams` contains `test` → `my_channels` contains `town-square`), `live_post_roundtrip_over_websocket` (open the WS, `create_post` → a `Posted` event with the same id within 5 s), `live_mfa_error_id` (enable MFA enforcement for a user via `mmctl` if feasible, else assert only that a bad-password 401 maps to `Unauthorized`; correct `MFA_REQUIRED_ERROR_ID` if the server's id differs).
- [ ] **Step 2:** `scripts/test-server.sh up && MM_LIVE_URL=http://localhost:8065 cargo test -p mm-api --test live` → PASS (fix any API mismatches found, with a regression test in the relevant unit suite).
- [ ] **Step 3: Manual smoke test** with `cargo run --release -p mm-desktop`. Record the results in `docs/dev/testing.md`:
  - Log in as alice; see the team and channels; read and send messages.
  - Post as admin from the web UI at `localhost:8065`; it appears live.
  - Run `docker network disconnect bridge mm-test`; the status line shows Reconnecting. While cut off, post with `docker exec mm-test mmctl --local post create test:town-square --message missed` (the local socket still works). Run `docker network connect bridge mm-test`; the missed post appears exactly once.
  - Restart the app and confirm it skips the login.
  - Revoke alice's sessions in the web UI, restart, and confirm the expired notice.
  - Sign out and confirm the keychain entry is gone.
- [ ] **Step 4:** Record a baseline: idle RSS after 2 minutes with town-square open (`ps -o rss= -p <pid>` on Linux), noted in `docs/dev/testing.md`. This is the starting point for the spec's ~150 MB target, not a gate yet.
- [ ] **Step 5:** `scripts/test-server.sh down`; full `cargo test --workspace`, clippy, fmt → PASS.
- [ ] **Step 6: Commit** `"Live tests against Mattermost 11.4 and testing notes"`.
