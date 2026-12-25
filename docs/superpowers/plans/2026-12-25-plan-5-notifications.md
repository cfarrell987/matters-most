# Plan 5: Desktop Notifications

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:**
- Show a native desktop notification for a new post that mentions me, arrives in a DM, or arrives in a channel or followed thread I've asked to hear about, deciding the way the webapp's `sendDesktopNotification` does.
- Follow my server-side notification preferences: user and channel `notify_props`, channel mute, DND and out-of-office status, CRT thread following, and sound on or off.
- Clicking a notification raises the window and opens the channel (and the thread, for a reply in collapsed mode), switching team if needed.

**Architecture:**
- **mm-api** gains the notify props on `User` and `ChannelMember`, the extra `posted` fields the decision needs (`followers`, `channel_type`, `channel_display_name`, `sender_name`), and the `user_updated` and `channel_member_updated` events.
- **mm-core:**
  - The decision, the title and body text, and the mention-key matcher live in a new `mm-core/src/notify.rs`. They are pure functions of the `Store`, the post and the event's fields.
  - `events.rs`'s `posted` asks `notify.rs` and returns `Effect::Notify(Notice)`. A post in a channel that isn't loaded returns `Effect::NotifyUnloaded`, and the engine fetches my membership first, as the webapp does.
  - The engine turns a `Notice` into `Output::Notify(Notice)`. A new `Intent::OpenNotice` opens what a clicked notification points at. Both live in a new `engine/notify.rs`.
- **mm-desktop:** a new `notifier.rs` shows a `Notice` with `notify-rust` as an iced `Task`. On Linux the task waits for the click; elsewhere it only shows.

**Tech Stack:** as Plan 4b, plus `notify-rust` 4.19 with `default-features = false, features = ["z-with-tokio"]`:
- Linux and the BSDs (X11 and Wayland alike): the freedesktop notification D-Bus spec through `zbus`, pure Rust, on the tokio runtime the app already runs. No extra runtime threads, no libdbus.
- Windows 10+: WinRT toasts (`tauri-winrt-notification`).
- macOS 12+: `NSUserNotificationCenter` (`mac-notification-sys`).
- Rejected: `user-notify` (newer, async, but younger and heavier on macOS); hand-rolled D-Bus (more code for the same thing on Linux and nothing elsewhere).

**Spec:** docs/superpowers/specs/2026-12-24-native-mattermost-client-design.md. Read the v1 Goal "Native desktop notifications for mentions and DMs, honouring the user's server-side notification preferences where practical", the "Decided how" line naming `notify-rust`, and the anti-goals on memory. The behaviour reference is the 11.4.0 webapp's `actions/notification_actions.tsx` (`shouldSkipNotification`, `getNotificationTitle`, `getNotificationBody`, `isDesktopSoundEnabled`) and `actions/new_post.ts`. No code is reused.

## Global Constraints

- **Server shapes**, probed against the 11.4 test server on 2026-12-25:
  - `GET /users/me` carries `notify_props`, all strings: `desktop` (`all`/`mention`/`none`), `desktop_sound` (`"true"`/`"false"`), `desktop_threads`, `channel` (`"true"` means `@channel`, `@all` and `@here` mention me), `first_name` (`"true"` means my first name mentions me), `mention_keys` (comma-separated). Other users' profiles come without them.
  - `GET /channels/{id}/members/me` carries `notify_props`: `desktop` (`default`/`all`/`mention`/`none`), `desktop_sound` (`default`/`on`/`off`, may be absent), `mark_unread` (`all`, or `mention` when muted), `ignore_channel_mentions` (`default`/`on`/`off`).
  - The `posted` event's `data` holds `channel_display_name`, `channel_name`, `channel_type` (`O`/`P`/`D`/`G`), `sender_name` (`"@admin"`), `team_id`, `set_online`, and when set, `mentions` and `followers`. Both are JSON-array strings of user ids.
    - `mentions` holds my id for an explicit mention and for every DM. **For a GM it holds every member, mentioned or not.**
    - `followers` holds the followers of the thread for a reply in a followed thread, when the server has CRT on. It is absent for a thread nobody follows (seen live for an unfollowed thread under `always_on`).
    - A DM's `channel_display_name` is the sender's `@username`.
  - `status_change` (`data.user_id`, `data.status`) reaches me for my own status: `online`, `away`, `dnd`, `offline`, `ooo`.
  - `user_updated`: `data.user` is a JSON object, with `notify_props` when it is me.
  - `channel_member_updated`: `data.channelMember` is a JSON string holding a full `ChannelMember` with `notify_props`.
  - Client config: `EnablePostUsernameOverride` is `"true"` or `"false"`.
- **When to notify.** Only for a new post from the `posted` event; nothing fetched by REST (initial load, catch-up, paging) ever notifies. Skip, in this order:
  1. **Own post**: my post, unless `props.from_webhook == "true"`.
  2. **System message**: `type` starts with `system_`, except a `system_add_to_channel` whose `props.addedUserId` is me.
  3. **No member**: no `ChannelMember` for the channel after the fetch.
  4. **Muted**: the member's `mark_unread == "mention"`.
  5. **Status**: my status is `dnd` or `ooo`. `away` and `offline` still notify.
  6. **Level**: the level is the member's `desktop`. When that is `default` or empty, the level is my user's `desktop`, else `all`. A GM whose member level is `default`, while my user level is `mention`, uses `all`.
     - `none`: skip.
     - A GM at `mention`: notify only if my mention keys match the post's text (below).
     - `mention`: notify only if my id is in `mentions` or `followers`, or the channel is a DM.
     - `all`, for a reply in collapsed mode: notify only if my id is in `followers`. The server leaves `followers` out when nobody follows, so absent means empty. The check is skipped only when the server's `CollapsedThreads` is `disabled` (no following at all; the collapsed view is local). *(Revised after the smoke test: treating absent `followers` as "unknown" notified for unfollowed threads.)*
  7. **Focus**: the window is focused and either:
     - the post is a reply in collapsed mode and its thread is open in the side pane; or
     - it isn't, and its channel is the open channel (not the Threads view).
- **Mention keys** (GMs at `mention` only):
  - The keys:
    - `@username`, case-insensitive;
    - each trimmed, non-empty `mention_keys` entry, case-insensitive;
    - my first name, case-sensitive, when `first_name == "true"` and it is non-empty;
    - `@channel`, `@all` and `@here`, case-insensitive, unless ignored. They are ignored when the member's `ignore_channel_mentions` is `on`, or when it is `default` or empty and my user's `channel` is `"false"`.
  - A key matches when it is preceded by the start or a non-word character, and followed by the end, a non-word character, or underscores then one of those. Word characters are alphanumerics and `_`.
  - The text is the message, then each attachment's `pretext`, `title`, `text`, `footer` and each field's `title` and string `value`, joined with newlines.
  - Deviation: the webapp first drops code spans and blocks; this client matches the raw text.
- **Title**: `"Direct Message"` for a DM. Otherwise the store's channel `display_name`, falling back to the event's `channel_display_name`, then `"Posted"`. A reply in collapsed mode gets `"Reply in {title}"`.
- **Body**: `"@{name}: {text}"`.
  - `name`:
    - `props.override_username` when the post is from a webhook and `EnablePostUsernameOverride` is `"true"`;
    - else the loaded user's `username`;
    - else `sender_name` without its leading `@`;
    - else `"Someone"`.
  - `text` is the message with Markdown stripped: inline text and code text kept, line breaks as spaces, runs of whitespace collapsed. An empty message takes the first non-empty attachment `fallback`, `pretext` or `text`.
  - Empty text gives one of:
    - `"@{name} uploaded an image"` when a file is an image;
    - `"@{name} uploaded a file"` for another file;
    - `"@{name} posted an image"` when an attachment has an `image_url`;
    - `"@{name} posted a message"` otherwise.
  - The body is cut to 300 characters, ending in `…` when cut.
- **Sound**: silent when the member's `desktop_sound` is `off`, or it is not `on` and my user's `desktop_sound` is `"false"`. Otherwise use the platform's default sound: Linux `message-new-instant` (with `SuppressSound` when silent), macOS `default`, Windows `Default`.
- **Click**: raises the window with `window::gain_focus` (best effort; Wayland compositors may refuse). It sends `Intent::OpenNotice`, which:
  - selects the notice's team first if it is non-empty and not current;
  - opens the channel;
  - opens the thread when the notice has a `root_id`.
  - Only Linux reports clicks. On Windows and macOS clicking just raises the app, through the OS.
- **Notify props changes** apply live:
  - `user_updated` for me replaces `store.me`'s `notify_props`; for anyone, it replaces their names in `users`.
  - `channel_member_updated` replaces the stored member's `notify_props` only. The counts stay under the existing unread rules.
  - My status: the presence poll includes my own id, and `status_change` already updates `statuses`.
- **Memory**: no notification state in mm-core beyond the `Notice` in flight. At most 5 notifications wait for a click on Linux; showing a sixth aborts the oldest wait (the notification stays on screen). The app name is `matters-most`, with no icon file (no branding).
- **Sizes and dependencies:**
  - `events.rs` ≤ 700 lines, `engine.rs` ≤ 700, `app.rs` ≤ 1,100.
  - New code goes in new modules.
  - mm-api and mm-core have no iced or `notify-rust` dependency.
  - `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --all --check` are clean.
- **Security:** no web views. The token lives only in the OS keychain. Test credentials live only in `scripts/test-server.sh`. Never print or log passwords or tokens. Notification text is never logged above `debug`.
- **Commits:** signed, `SSH_AUTH_SOCK=/run/user/1000/matters-most-ssh.sock git commit …`; never disable signing. Trailer: `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. **The first message of a brand-new DM** (or a post in another team's channel). Its channel isn't loaded, so `posted` returns early. It must still notify once, after my membership is fetched, and a muted channel in another team must stay silent. Test it in Task 3 (`new_dm_notifies_after_member_fetch`, `other_team_muted_channel_stays_silent`).
2. **A GM at channel level `mention`.** The server's `mentions` lists every member, so trusting it would notify for every GM message. Only a real mention key match notifies. Test it in Task 2 (`gm_mention_level_needs_key_match`).
3. **The same post twice** (a duplicate `posted` frame, or the WebSocket echo after a catch-up already fetched it). It never notifies twice, and a post fetched by REST never notifies. Test it in Task 3 (`duplicate_posted_notifies_once`, `caught_up_post_does_not_notify`).
4. **DND set from another client while this one runs.** The next mention is silent with no restart, and turning DND off restores notifications. Test it in Task 3 (`status_change_dnd_silences`).
5. **A notification daemon that isn't there** (a bare Wayland session with no daemon, or D-Bus refusing). Showing fails with a `warn!` and nothing else: no banner, no panic, no stuck task. Test it in Task 4 (`show_failure_is_logged_not_fatal`, with the backend behind a function pointer).

---

### Task 1: Notify props and posted fields in mm-api

**Files:**
- Modify: `crates/mm-api/src/models.rs`, `crates/mm-api/src/ws.rs`, `crates/mm-api/src/lib.rs` (re-exports)
- Test: `crates/mm-api/tests/models.rs`, `crates/mm-api/tests/ws.rs`, `crates/mm-api/tests/live.rs`

**Interfaces:**
- Produces, in models (all `#[serde(default)]`, all `String`):
  - `UserNotifyProps { desktop, desktop_sound, desktop_threads, channel, first_name, mention_keys }`, as `User.notify_props`.
  - `ChannelNotifyProps` gains `desktop`, `desktop_sound` and `ignore_channel_mentions`.
  - `ClientConfig.enable_post_username_override` (`EnablePostUsernameOverride`).
- Produces, in `ws.rs`:
  - `pub struct PostedMeta { pub followers: Option<Vec<String>>, pub channel_type: String, pub channel_display_name: String, pub sender_name: String }`, deriving `Default`, `Clone`, `PartialEq`, `Eq` and `Debug`.
  - `WsEvent::Posted` gains `meta: PostedMeta`. An undecodable `followers` counts as absent, as `mentions` does.
  - `WsEvent::UserUpdated(User)` from `user_updated`'s `data.user` (an object, or a JSON string).
  - `WsEvent::ChannelMemberUpdated(ChannelMember)` from `channel_member_updated`'s `data.channelMember` (a JSON string, or an object).

- [ ] **Step 1: Write the failing tests**
  - `models.rs`:
    - `user_notify_props_decode`: the probe's `notify_props` gives `desktop == "mention"`, `channel == "true"` and `mention_keys == ""`.
    - `member_notify_props_decode`: `desktop == "default"`, `mark_unread == "all"` and `ignore_channel_mentions == "default"`.
  - `ws.rs`:
    - `posted_meta_decodes`: a frame with `followers` `"[\"u1\"]"`, `channel_type` `"D"`, `channel_display_name` `"@admin"` and `sender_name` `"@admin"`.
    - `posted_without_followers_is_none`
    - `posted_bad_followers_is_none_and_keeps_post`
    - `user_updated_decodes`
    - `channel_member_updated_decodes_string_payload`: `notify_props.desktop == "mention"`.
  - `live.rs`, `#[ignore]` like the others: `live_posted_meta_and_member_events`. Alice's WebSocket is open; admin replies in a thread alice follows. The `Posted` has `followers == Some([alice])`. Alice's `PUT /channels/{id}/members/{alice}/notify_props` with `{"desktop":"mention"}` yields `ChannelMemberUpdated` with that `desktop`. Restore `default` afterwards. Add a client call `update_channel_notify_props(channel_id, user_id, props: &serde_json::Value)` for the test.
- [ ] **Step 2: Run them to make sure they fail.** Run: `cargo test -p mm-api`. Expected: compile errors for the missing items.
- [ ] **Step 3: Implement.** Update every `WsEvent::Posted { .. }` construction and pattern in the workspace (14 sites) with `meta` or `..`.
- [ ] **Step 4: Run the tests.** Run: `cargo test --workspace`, then `scripts/test-server.sh up` and `cargo test -p mm-api --test live -- --ignored live_posted_meta`. Expected: all pass.
- [ ] **Step 5: Commit.** Message: "mm-api: notify props, posted metadata, user and member update events".

### Task 2: The notification decision in mm-core

**Files:**
- Create: `crates/mm-core/src/notify.rs`, and `crates/mm-core/src/notify/tests.rs` if it passes about 400 lines
- Modify: `crates/mm-core/src/lib.rs`, `crates/mm-core/src/store.rs` (`username_override: bool`, set from the client config beside `typing_enabled` in `engine/session.rs` and `engine/connection.rs`)

**Interfaces:**
- Consumes: Task 1's props and `PostedMeta`.
- Produces:
  - `pub struct Notice { pub post_id: String, pub channel_id: String, pub team_id: String, pub root_id: Option<String>, pub title: String, pub body: String, pub silent: bool }`, deriving `Debug`, `Clone`, `PartialEq` and `Eq`. `root_id` is set only for a reply in collapsed mode.
  - `pub enum Skip { OwnPost, SystemMessage, NoMember, Muted, Status, LevelNone, NotMentioned, NotFollowing, ChannelOpen, ThreadOpen }`
  - `pub fn decide(store: &Store, post: &Post, mentions: &[String], meta: &PostedMeta, member: Option<&ChannelMember>, team_id: &str) -> Result<Notice, Skip>`. `team_id` is the event's (`""` for DMs and GMs).
  - `pub fn mentions_me(text: &str, keys: &[MentionKey]) -> bool` and `pub struct MentionKey { pub key: String, pub case_sensitive: bool }`
  - `pub fn mention_keys(me: &User, member: Option<&ChannelMember>) -> Vec<MentionKey>`
  - `pub fn plain_text(markdown: &str) -> String`, using `pulldown-cmark`.

- [ ] **Step 1: Write the failing tests** (in `notify`; a `store_with(me_desktop, member_desktop)` helper builds a store with me, a channel `c1` and its member)
  - `own_post_skipped_unless_webhook`
  - `system_message_skipped_except_added_me`
  - `no_member_skipped`
  - `muted_channel_skipped`: `mark_unread == "mention"` → `Skip::Muted`, even when I'm mentioned.
  - `dnd_and_ooo_skip_away_notifies`
  - `level_resolution`: member `default` with user `all` → notifies; member `none` → `LevelNone`; member `all` with user `none` → notifies; both empty → `all`.
  - `mention_level_needs_my_id_or_dm`: `mentions` without me in an `O` channel → `NotMentioned`; with me → notifies; a `D` channel with empty `mentions` → notifies.
  - `gm_mention_level_needs_key_match`: a GM, member `mention`, `mentions` holding every member and message `"gm hello"` → `NotMentioned`; `"hi @Alice"` → notifies.
  - `gm_default_member_with_user_mention_is_all`: member `default`, user `mention`, a GM → notifies without a mention.
  - `crt_reply_all_level_needs_following`: collapsed mode, member `all`, a reply with `followers: Some([])` → `NotFollowing`; `Some([me])` → notifies with `root_id == Some(root)` and title `"Reply in Town Square"`; `followers: None` → `NotFollowing`.
  - `crt_reply_without_server_threads_skips_follow_check`: server `disabled`, local Collapsed mode, `followers: None` → notifies.
  - `inline_mode_reply_is_a_channel_post`: Inline mode, the same reply → notifies with `root_id == None`.
  - `focus_rules`: focused, with `c1` open → `ChannelOpen`; unfocused → notifies; focused with the Threads view shown → notifies; a collapsed reply with its thread open → `ThreadOpen`; a collapsed reply with only its channel open → notifies.
  - `mention_key_boundaries`: `"@alice,"`, `"(@alice)"`, `"@alice_"` and `"@ALICE"` match `@alice`; `"@alicex"` and `"x@alice"` don't. The first-name key `Alice` doesn't match `"alice"`.
  - `channel_wide_keys_respect_ignore`: user `channel == "false"` with member `default` → `@here` doesn't match; member `ignore_channel_mentions == "off"` → it matches.
  - `title_rules`: a DM → `"Direct Message"`; a channel missing from the store → the event's `channel_display_name`; both empty → `"Posted"`.
  - `body_rules`: `"**hi** `x` [l](http://a)"` → `"@admin: hi x l"`; an empty message with an image file → `"@admin uploaded an image"`; an empty message with an attachment whose `fallback` is `"alert"` → `"@admin: alert"`; a 400-character message → 300 characters ending in `…`; an unloaded user with `sender_name` `"@bob"` → `"@bob: …"`; a webhook `override_username` is used only when `username_override` is set.
  - `sound_rules`: member `off` → silent; member `on` with user `"false"` → not silent; member `default` with user `"false"` → silent; all empty → not silent.
- [ ] **Step 2: Run them to make sure they fail.** Run: `cargo test -p mm-core notify`. Expected: compile errors.
- [ ] **Step 3: Implement `decide` in the order of the Global Constraints.** The reply mode is `store.crt_enabled()`, my status is `store.statuses[me.id]`, focus is `store.focused`, the open channel is `store.open_channel` unless `store.threads_view`, and the open thread is `store.open_thread`.
- [ ] **Step 4: Run the tests.** Run: `cargo test -p mm-core`. Expected: all pass.
- [ ] **Step 5: Commit.** Message: "Core: decide desktop notifications the way the webapp does".

### Task 3: Notifications from the engine

**Files:**
- Create: `crates/mm-core/src/engine/notify.rs`
- Modify: `crates/mm-core/src/events.rs` (`posted` returns the notify effects; `UserUpdated` and `ChannelMemberUpdated` arms), `crates/mm-core/src/engine/intents.rs` (`Intent::OpenNotice`, `Output::Notify`), `crates/mm-core/src/engine.rs` (dispatch only), `crates/mm-core/src/engine/effects.rs` (the effect arms; `poll_presence` includes my id)
- Test: `crates/mm-core/tests/engine_notify.rs` (uses `tests/support/harness.rs`; give `harness::posted` a sibling `posted_with(p, data: serde_json::Value)` that merges extra `data` fields)

**Interfaces:**
- Consumes: Tasks 1 and 2.
- Produces:
  - `Effect::Notify(Notice)` and `Effect::NotifyUnloaded { post: Box<Post>, mentions: Vec<String>, meta: PostedMeta, team_id: String }`.
  - `posted` calls `decide` only when `is_new && !counted`, so a post a catch-up already fetched stays quiet. For an unloaded channel it returns `NotifyUnloaded` beside the existing `FetchChannel` or `RefreshTeamUnreads`.
  - `Intent::OpenNotice { channel_id: String, team_id: String, root_id: Option<String> }`
  - `Output::Notify(Notice)`
  - `Engine::notify_unloaded`: use the stored member if `FetchChannel` already loaded one, else `client.my_channel_member(channel_id)`. A 403 or 404 means no member, which is a skip. Then `decide`, and send `Output::Notify` on `Ok`. Log each `Skip` at `debug!` with the post id only.

- [ ] **Step 1: Write the failing tests** (`engine_notify.rs`; the logged-in harness with alice's `notify_props.desktop = "mention"`)
  - `mention_in_other_channel_notifies`: a `posted` frame in `c2` with `mentions` `["me"]`, while `c1` is open → one `Output::Notify` with title `"Town Square"`-style display name and body `"@bob: hi @me"`.
  - `plain_post_at_mention_level_is_silent`: no `Output::Notify` within 300 ms.
  - `open_channel_focused_is_silent_unfocused_notifies`: `WindowFocused(false)` then the same frame → notifies.
  - `duplicate_posted_notifies_once`
  - `caught_up_post_does_not_notify`: a post with `create_at <= channel.last_post_at` → no notification.
  - `new_dm_notifies_after_member_fetch`: an unknown `D` channel; the mounted `GET /channels/dm1/members/me` and `GET /channels/dm1` → one notification titled `"Direct Message"`.
  - `other_team_muted_channel_stays_silent`: the fetched member has `mark_unread: "mention"` → none.
  - `status_change_dnd_silences`: a `status_change` frame for me with `dnd` → the next mention is silent; `online` → the one after notifies.
  - `member_updated_mutes_live`: a `channel_member_updated` with `mark_unread: "mention"` → the next mention is silent.
  - `user_updated_changes_level_live`: a `user_updated` for me with `desktop: "all"` → the next plain post notifies.
  - `open_notice_switches_team_and_opens_thread`: `OpenNotice` for a channel in team `t2` with a root → the view's current team is `t2`, the open channel is the notice's, and the thread pane shows the root.
  - `presence_poll_includes_me`: the mounted `POST /users/status/ids` body contains my id.
- [ ] **Step 2: Run them to make sure they fail.** Run: `cargo test -p mm-core --test engine_notify`. Expected: compile errors.
- [ ] **Step 3: Implement.** `Notify` sends at once and needs no client. Neither effect changes the view.
- [ ] **Step 4: Run the tests.** Run `cargo test -p mm-core` three times, then `cargo clippy --workspace --all-targets -- -D warnings`. Expected: all pass, `events.rs` ≤ 700 and `engine.rs` ≤ 700.
- [ ] **Step 5: Commit.** Message: "Engine: notifications for new posts, live notify props, open from a notice".

### Task 4: Desktop: show notifications and open them on click

**Files:**
- Create: `crates/mm-desktop/src/notifier.rs`
- Modify: `Cargo.toml` (workspace dependency `notify-rust = { version = "4.19", default-features = false, features = ["z-with-tokio"] }`), `crates/mm-desktop/Cargo.toml`, `crates/mm-desktop/src/main.rs` (`mod notifier`), `crates/mm-desktop/src/app.rs`
- Test: tests inside `notifier.rs`, and `crates/mm-desktop/src/app/tests.rs`

**Interfaces:**
- Consumes: Task 3's `Output::Notify(Notice)` and `Intent::OpenNotice`.
- Produces:
  - `pub struct Notifier { waits: VecDeque<iced::task::Handle>, backend: Backend }`, where `pub type Backend = fn(Notice) -> BoxFuture<'static, Result<bool, String>>`. The bool is "clicked". `Notifier::default()` uses the `notify-rust` backend.
  - `pub fn show(&mut self, notice: Notice) -> Task<Message>`: runs the backend as an abortable task. `Ok(true)` maps to `Message::NoticeClicked(notice)`. `Ok(false)` maps to nothing. `Err(e)` logs `warn!` and maps to nothing. It keeps at most `MAX_WAITS = 5` handles, aborting the oldest.
  - `Message::NoticeClicked(Notice)`: sends `OpenNotice` and returns `window::latest().and_then(window::gain_focus)`.
  - The real backend:
    - Linux: `Notification::new().appname("matters-most").summary(title).body(body).action("default", "Open")`, plus the sound or `Hint::SuppressSound(true)`, then `show_async().await?` and `wait_for_action_async`. `"default"` means clicked.
    - Windows and macOS: `show()` on `tokio::task::spawn_blocking`, then `Ok(false)`.
  - Notifications are not shown while signed out: a `Notify` that arrives after `Logout` is dropped.

- [ ] **Step 1: Write the failing tests**
  - In `notifier.rs`, with a stub backend:
    - `show_keeps_at_most_five_waits`
    - `show_failure_is_logged_not_fatal`: the backend returns `Err` → the task yields no message.
  - In `app/tests.rs`:
    - `engine_notify_starts_show_task`: the notifier's wait count goes from 0 to 1.
    - `notice_clicked_sends_open_notice`: the intent carries the notice's channel, team and root.
    - `notify_after_logout_is_dropped`
- [ ] **Step 2: Run them to make sure they fail.** Run: `cargo test -p mm-desktop`. Expected: compile errors.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the tests.** Run: `cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings && cargo fmt --all --check && cargo build --release -p mm-desktop`. Expected: all pass, and `app.rs` ≤ 1,100 lines.
- [ ] **Step 5: Commit.** Message: "Desktop: native notifications with notify-rust; click opens the channel".

### Task 5 (controller): Smoke test and testing.md

Not dispatched. The controller runs it after the final review.

- [ ] **Step 1: Smoke test the release build as alice** on this machine's Linux desktop, with admin acting through the REST API. Read each notification from the session bus with `dbus-monitor "interface='org.freedesktop.Notifications',member='Notify'"`.
  - A plain post in an unopened channel is silent at alice's `mention` level.
  - `@alice` in another channel notifies, with the title and body from the Global Constraints.
  - A DM notifies `"Direct Message"`. The first DM from a new partner also notifies.
  - A GM at channel level `default` notifies for `"gm hello"` (the webapp's GM rule, with alice's user level `mention`). With the GM's level set to `mention`, `"gm hello"` is silent and `"@alice"` notifies.
  - Mute the channel from the REST API; a mention is silent. Unmute it.
  - Set DND; a mention is silent. Set online.
  - A reply in a followed thread at channel level `all` notifies `"Reply in …"`; an unfollowed one doesn't.
  - With the window focused on the channel, a mention there is silent. Unfocused, it notifies.
  - Clicking a notification raises the window and opens the channel (and the thread).
  - The RSS after ten notifications is within 1 MB of before.
- [ ] **Step 2: Record the results.** Add the smoke table to `docs/dev/testing.md`, then make a signed commit.
