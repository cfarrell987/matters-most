# Plan 4a: Threads and Reply Modes

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:**
- Open any thread in a side panel, read it, and reply.
- Show replies collapsed (reply count and participants under the root, plus a Threads inbox with unread counts) or inline (replies in the channel), as the user chooses, whatever the server's admin setting.

**Architecture:**
- **mm-api** gains the thread endpoints, the thread fields on `Post`, a preferences write, and the three thread WebSocket events.
- **mm-core:**
  - `Store::reply_mode()` replaces the boolean `crt_enabled()`. It resolves the mode from the server setting, the account preference and a new local choice. `crt_enabled()` stays as a thin wrapper, so every existing unread rule keeps working.
  - Thread bookkeeping lives in a new `mm-core/src/threads.rs`: per-root summaries, thread post lists and the inbox. `view.rs` derives the channel rows, the thread pane and the inbox from it.
  - The engine's thread work goes in `engine/threads.rs`.
  - The local choice persists through a new `SettingsStore` beside `TokenStore`.
- **mm-desktop** gets a right-hand thread pane and a Threads view, each in its own module, plus a reply-mode toggle in the sidebar footer.

**Tech Stack:** as Plan 3b, plus `dirs` 6 (config directory for the settings file).

**Spec:** docs/superpowers/specs/2026-12-24-native-mattermost-client-design.md: read "Threads" and "Collapsed Reply Threads (CRT), both modes" in v1 scope, including the 2026-12-24 revision. Plans 2 and 3b are the base; Plan 2 built the CRT-aware unread rules in `mm-core/src/unread.rs`.

## Global Constraints

- **Reply mode resolution** (`Store::reply_mode()`), by server `CollapsedThreads`:
  - `default_on`: the account preference `display_settings`/`collapsed_reply_threads` decides; anything but `"off"` means Collapsed.
  - `default_off`: the account preference decides; only `"on"` means Collapsed.
  - `always_on`: the local choice if set, else Collapsed.
  - `disabled`, empty or unknown: the local choice if set, else Inline.
- **Writing the choice:**
  - Under `default_on`/`default_off`, the toggle writes the account preference (values `"on"`/`"off"`) with `PUT /users/{me}/preferences` and also records it locally.
  - Under `always_on`/`disabled`, it is recorded locally only.
  - The local record is keyed by normalised server URL + user id, so another account or server never inherits it.
- **Unread rules follow the effective mode, not the server setting:** Collapsed uses the `_root` counts, Inline the full counts (the existing `crt_enabled()` callers).
- **Switching mode needs no restart:**
  - clears every channel's loaded post lists and paging;
  - refetches the open channel in the new mode;
  - refreshes or hides the inbox;
  - rebuilds derived unread state.
- **Server fetch flags:**
  - In Collapsed mode, channel post fetches (page and since) send `collapsedThreads=true&collapsedThreadsExtended=true`.
  - In Inline mode, they send neither.
  - Thread fetches always use `GET /posts/{root}/thread` (whole thread, oldest first).
- **Inbox:**
  - `GET /users/{me}/teams/{team}/threads?extended=true&per_page=25`, paged with `before=<last thread id>`.
  - Totals for the sidebar badge come from the same response, or from a `totalsOnly=true` request throttled to once per 5 s.
  - Shown only in Collapsed mode. Hidden, without an error banner, if the server refuses it.
- **Mark thread read:**
  - Opening a thread pane while the window is focused calls `PUT …/threads/{id}/read/{now_ms}`, at most once per thread per 5 s (the existing `Throttle`), and zeroes that thread's unread counts locally first.
  - Unfocused, nothing is marked until focus returns with the pane still open.
- **Follow state is never changed implicitly by this app.** It changes only through the Follow/Unfollow button. Mattermost's server-side auto-follow on reply is the server's business.
- **Sizes and dependencies:** `engine.rs` stays ≤ 700 lines, `events.rs` ≤ 700, and `app.rs` must not grow past 1,600. New code goes in new modules.
- mm-api and mm-core have no iced dependency. `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --all --check` are clean.
- **Security:**
  - No web views.
  - The token lives only in the OS keychain. The settings file holds no secrets.
  - Test credentials live only in `scripts/test-server.sh`. Never print or log passwords or tokens.
- **Commits:**
  - Commits are signed: `SSH_AUTH_SOCK=/run/user/1000/matters-most-ssh.sock git commit …`. Never disable signing.
  - Message trailer: `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. **Inline mode under `always_on`:** a reply in another channel marks that channel unread, and a mention in a reply counts toward its badge, because the full counts are used. Test it in Task 2.
2. **Switching mode with a channel half paged:** the channel never shows a mixture of the two modes. Replies vanish or appear at once, and paging restarts from page 0 with the new flag. Test it in Task 4.
3. **A live reply to a root that isn't loaded** (old thread):
   - Collapsed: nothing new appears in the channel, the inbox entry updates from `thread_updated`, and opening it from the inbox fetches the root.
   - Inline: the reply row shows a reply label without a snippet.
   - Test it in Tasks 3 and 4.
4. **Deleting posts:**
   - Deleting a reply decrements the root's reply count and removes it from an open pane.
   - Deleting the root closes the pane.
   - Test it in Task 2 (store) and Task 4 (pane closes).
5. **A reply arriving while the pane is open and the window unfocused** does not mark the thread read. Focus coming back does, once. Test it in Task 4.

---

### Task 1: Thread API surface in mm-api

**Files:**
- Modify: `crates/mm-api/src/models.rs`, `crates/mm-api/src/client.rs`, `crates/mm-api/src/ws.rs`, `crates/mm-api/src/lib.rs` (re-exports)
- Test: `crates/mm-api/tests/client_endpoints.rs`, `crates/mm-api/tests/models.rs`, `crates/mm-api/tests/ws.rs`, `crates/mm-api/tests/live.rs`

**Interfaces:**
- Produces, in models:
  - `Post` gains `reply_count: i64`, `last_reply_at: i64`, `is_following: Option<bool>` and `participants: Vec<User>`. A JSON `null` or missing participants field gives an empty Vec, via a `null_as_default` deserializer helper in models.rs.
  - `PostList` gains `has_next: bool`.
  - `UserThread { id, reply_count, last_reply_at, last_viewed_at, unread_replies, unread_mentions, delete_at: i64, is_urgent: bool, participants: Vec<User>, post: Post }`.
  - `UserThreadList { total, total_unread_threads, total_unread_mentions: i64, threads: Vec<UserThread> }`. All fields use `#[serde(default)]`.
- Produces, in the client:
  - `channel_posts(channel_id, page, per_page, collapsed: bool)`
  - `channel_posts_since(channel_id, since_ms, collapsed: bool)`
  - `post_thread(root_id) -> PostList`
  - `user_threads(user_id, team_id, before: Option<&str>, per_page: u32, totals_only: bool) -> UserThreadList`
  - `user_thread(user_id, team_id, thread_id) -> UserThread`
  - `set_thread_following(user_id, team_id, thread_id, follow: bool) -> ()` (PUT to follow, DELETE to stop)
  - `mark_thread_read(user_id, team_id, thread_id, at_ms: i64) -> UserThread`
  - `save_preferences(user_id, &[Preference]) -> ()`
- Produces, in `WsEvent`:
  - `ThreadUpdated { team_id: String, thread: UserThread }`. `data.thread` is a JSON string; also accept an object.
  - `ThreadFollowChanged { team_id, thread_id: String, following: bool, reply_count: i64 }`, from `data.state`.
  - `ThreadReadChanged { team_id, thread_id: Option<String>, timestamp, unread_replies, unread_mentions: i64 }`. `thread_id` is `None` when the event marks all threads read. `team_id` comes from `broadcast.team_id`, falling back to `data.team_id`.

These shapes were probed against the 11.4 test server on 2026-12-24 (thread, collapsed and inline channel posts, threads list, single thread, follow and unfollow, read, preferences PUT). The threads API answered even with `CollapsedThreads=disabled`. The WebSocket payloads were not probed: the live test below pins them.

- [ ] **Step 1: Write the failing tests**
  - `client_endpoints.rs`:
    - `channel_posts_collapsed_sends_crt_flags`: a wiremock matcher requires `collapsedThreads=true` and `collapsedThreadsExtended=true`.
    - `channel_posts_inline_sends_no_crt_flags`: the request has no `collapsedThreads` query parameter. Check it through `received_requests()`.
    - `post_thread_decodes_root_and_replies`: `order` has 2 ids, and the root's `reply_count == 1`.
    - `user_threads_pages_with_before`: the matcher requires `before=t9`, `per_page=25` and `extended=true`. Totals decode.
    - `follow_puts_and_unfollow_deletes`
    - `mark_thread_read_puts_timestamp_path`: path `…/threads/r1/read/1700000000000`.
    - `save_preferences_puts_array`: `body_json` equals the preference array.
  - `models.rs`:
    - `post_participants_null_is_empty`
    - `post_thread_fields_default_when_absent`
  - `ws.rs`:
    - `thread_updated_decodes_string_payload`: `data.thread` is a JSON string of a UserThread with `unread_replies: 2`.
    - `thread_updated_decodes_object_payload`
    - `thread_follow_changed_decodes`: `state: false` gives `following == false`.
    - `thread_read_changed_without_thread_id_is_all`: `thread_id == None`.
  - `live.rs`, `#[ignore]` like the others:
    - `live_thread_roundtrip`: as alice, create a root and a reply. `post_thread` returns both. `user_threads` lists the root with `reply_count >= 1`. Follow, then unfollow, then follow returns Ok. `mark_thread_read` returns `unread_replies == 0`.
    - `live_thread_ws_events`: open a WebSocket as alice. Admin replies in alice's followed thread. Within 10 s, a `ThreadUpdated` arrives for that root. Credentials and setup as in the existing live tests.
- [ ] **Step 2: Run them to make sure they fail.** Run: `cargo test -p mm-api`. Expected: compile errors for the missing items.
- [ ] **Step 3: Implement.** Update every existing caller of `channel_posts`/`channel_posts_since` in mm-core to pass `false` for now; Task 4 threads the real mode through.
- [ ] **Step 4: Run the tests.** Run: `cargo test -p mm-api`, then `scripts/test-server.sh` and `cargo test -p mm-api --test live -- --ignored live_thread`. Expected: all pass.
- [ ] **Step 5: Commit.** Message: "mm-api: thread endpoints, thread fields and thread events".

### Task 2: Reply mode, local settings and thread bookkeeping in mm-core

**Files:**
- Create: `crates/mm-core/src/threads.rs` (inline `#[cfg(test)] mod tests`, or `threads/tests.rs` if past ~400 lines), `crates/mm-core/src/settings.rs`
- Modify: `crates/mm-core/src/unread.rs`, `crates/mm-core/src/store.rs`, `crates/mm-core/src/events.rs`, `crates/mm-core/src/lib.rs`, `Cargo.toml` (workspace `dirs = "6"`), `crates/mm-core/Cargo.toml`

**Interfaces:**
- Produces, in `settings.rs`:
  - `pub enum ReplyMode { Collapsed, Inline }`, `Copy`, with serde using lowercase names.
  - `pub struct LocalSettings { reply_modes: HashMap<String, ReplyMode> }`. The key is `"{normalised server url}|{user id}"`. Methods: `reply_mode(server, user) -> Option<ReplyMode>` and `set_reply_mode(server, user, ReplyMode)`.
  - `pub trait SettingsStore: Send + Sync + 'static { fn load(&self) -> LocalSettings; fn save(&self, s: &LocalSettings) -> Result<(), String>; }`.
  - `FileSettings` stores `dirs::config_dir()/matters-most/settings.json`. It writes atomically (temp file plus rename); a missing or corrupt file loads as default.
  - `MemorySettings` (Clone, shared) is for tests.
- Produces, in `Store`:
  - `pub local_reply_mode: Option<ReplyMode>`, set by the engine after login from `LocalSettings`.
  - `pub fn reply_mode(&self) -> ReplyMode`, per Global Constraints. `crt_enabled()` returns `reply_mode() == Collapsed`.
  - `pub fn reply_mode_scope(&self) -> ModeScope`, with `pub enum ModeScope { Account, ThisApp }`. Account for `default_on`/`default_off`, else ThisApp.
- Produces, in `threads.rs`:
  - `pub struct ThreadInfo { reply_count, last_reply_at, last_viewed_at, unread_replies, unread_mentions: i64, following: Option<bool>, participants: Vec<String> /* user ids, newest first, deduped */ }`.
  - `pub struct Inbox { team_id: String, order: Vec<String> /* root ids, by last_reply_at desc */, total_unread_threads: i64, total_unread_mentions: i64, exhausted: bool, available: bool }`.
  - Store fields: `threads: HashMap<String, ThreadInfo>`, `thread_posts: HashMap<String, Vec<String>>` (root id to reply ids by create_at), `inbox: Option<Inbox>`, `open_thread: Option<String>`, `threads_view: bool`.
  - `Store` methods:
    - `apply_thread_fields(&Post)`: takes `reply_count`, `last_reply_at`, `is_following` and participants from a fetched root, and inserts participants into `users`.
    - `apply_reply(&Post, delta: i64)`: a live reply arrived (+1) or was deleted (−1). It adjusts the root's count, `last_reply_at` and participants, and the reply list.
    - `merge_thread(root_id, PostList)`
    - `apply_user_thread(&UserThread)`: an inbox item or event. Upserts the root post and ThreadInfo, and places the item in `inbox.order`.
    - `apply_inbox_page(team_id, UserThreadList, first: bool)`
    - `apply_thread_read(thread_id: Option<&str>, unread_replies, unread_mentions, timestamp)`
    - `apply_follow(thread_id, following, reply_count)`
    - `clear_loaded_posts()`: drops every `channel_posts` list, every `thread_posts` list, and all `posts`/`rich` entries. It keeps `counted_posts` (so refetched posts are never counted twice), `threads`, `users` and the inbox.
- Consumes: `events.rs`:
  - `posted` calls `apply_reply(+1)` for replies.
  - `PostDeleted` of a reply calls `apply_reply(-1)`. A deleted root drops its ThreadInfo and thread_posts and sets `open_thread = None` if it was open.
  - The three thread events go to the methods above when their `team_id` is the current team or empty.

- [ ] **Step 1: Write the failing tests.**
  - `unread.rs`: extend `crt_resolution_table` into `reply_mode_resolution_table`, covering server × preference × local choice. At least these rows:
    - `always_on`/none/none gives Collapsed;
    - `always_on`/none/Inline gives Inline;
    - `disabled`/none/Collapsed gives Collapsed;
    - `default_on`/"off"/Collapsed gives Inline (the preference wins under the default modes);
    - `default_off`/"on"/none gives Collapsed;
    - ""/none/none gives Inline.
  - `unread.rs`:
    - `inline_under_always_on_uses_full_counts`: with `crt_server = "always_on"`, local Inline and a reply from someone else in an unopened channel, `channel_unread(c).unread == true`. A mention in the reply gives `mentions == 1`. This is Review Focus 1.
    - `reply_mode_scope_by_server`
  - `settings.rs`:
    - `local_choice_is_per_server_and_user`
    - `file_settings_roundtrip_and_corrupt_file_is_default` (tempdir under `std::env::temp_dir()`)
    - `save_is_atomic_rename`: no partial file is left after a save.
  - `threads.rs`:
    - `fetched_root_sets_summary_and_participants`
    - `live_reply_increments_root_and_adds_participant_first`
    - `deleted_reply_decrements_and_leaves_pane_list`
    - `deleted_root_closes_open_thread`
    - `reply_to_unknown_root_creates_summary_without_root_post`
    - `user_thread_places_inbox_by_last_reply_desc`
    - `inbox_page_appends_and_marks_exhausted_on_short_page`
    - `thread_read_zeroes_counts_and_all_variant_zeroes_every_thread`
    - `follow_changed_updates_flag_and_count`
    - `clear_loaded_posts_empties_lists`
  - `events.rs`:
    - `thread_event_for_other_team_is_ignored`
    - `reply_posted_updates_thread_summary`
- [ ] **Step 2: Run them to make sure they fail.** Run: `cargo test -p mm-core --lib`. Expected: compile errors.
- [ ] **Step 3: Implement.** Keep `events.rs` ≤ 700 lines: the thread-event arms call into `threads.rs`.
- [ ] **Step 4: Run the tests.** Run: `cargo test -p mm-core --lib`. Expected: all pass, and the existing CRT tests still pass unchanged.
- [ ] **Step 5: Commit.** Message: "mm-core: reply mode, local settings and thread bookkeeping".

### Task 3: View model for both reply modes

**Files:**
- Modify: `crates/mm-core/src/view.rs`, `crates/mm-core/src/sidebar.rs` (Threads entry badge only)
- Create: `crates/mm-core/src/view/threads.rs` if `view.rs` would pass 600 lines

**Interfaces:**
- `PostItem` gains:
  - `thread: Option<ThreadSummary>`: Collapsed mode, roots with `reply_count > 0`.
  - `reply_to: Option<ReplyContext>`: Inline mode, replies.
  - `root_id: String`
- `pub struct ThreadSummary { reply_count: i64, participants: Vec<String> /* usernames, at most 3 */, last_reply_at: i64, unread: bool, mentions: i64 }`.
- `pub struct ReplyContext { root_id: String, root_author: Option<String>, snippet: Option<String> /* first 80 chars of the root's plain text, single line */ }`. `None` fields when the root isn't loaded.
- `ViewModel` gains:
  - `reply_mode: ReplyMode`
  - `reply_mode_scope: ModeScope`
  - `thread_pane: Option<ThreadPane>`
  - `threads_view: Option<ThreadsView>`
  - `threads_entry: Option<ThreadsEntry>`: `None` in Inline mode or when `inbox.available` is false.
- `pub struct ThreadPane { root_id, channel_label: String, root: Option<PostItem>, replies: Vec<PostItem>, following: Option<bool>, loading: bool }`.
- `pub struct ThreadsView { items: Vec<ThreadListItem>, has_more: bool }`, with `pub struct ThreadListItem { root_id, channel_label, author, snippet: String, reply_count: i64, participants: Vec<String>, last_reply_at: i64, unread: bool, mentions: i64 }`.
- `pub struct ThreadsEntry { unread: bool, mentions: i64, selected: bool }`.
- Rules:
  - In Collapsed mode the channel rows exclude posts with a non-empty `root_id`.
  - Continuation grouping is computed over the rows actually shown.
  - Replies in the pane use the same continuation rule.

- [ ] **Step 1: Write the failing tests** in the view module's tests:
  - `collapsed_hides_replies_and_summarises_root`
  - `inline_shows_replies_with_reply_context`
  - `inline_reply_to_unloaded_root_has_empty_context` (Review Focus 3)
  - `continuation_skips_hidden_replies`: two roots by the same author with a hidden reply between them still group.
  - `thread_pane_lists_root_then_replies_oldest_first`
  - `threads_entry_absent_in_inline_mode_and_when_unavailable`
  - `threads_view_items_follow_inbox_order`
  - `summary_participants_capped_at_three_usernames`
- [ ] **Step 2: Run them to make sure they fail.** Run: `cargo test -p mm-core --lib view`. Expected: compile errors.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the tests.** Run: `cargo test -p mm-core --lib`. Expected: all pass.
- [ ] **Step 5: Commit.** Message: "mm-core: thread pane, inbox and reply rows in the view model".

### Task 4: Engine intents for threads and mode switching

**Files:**
- Create: `crates/mm-core/src/engine/threads.rs`
- Modify: `crates/mm-core/src/engine.rs`, `crates/mm-core/src/engine/effects.rs`, `crates/mm-core/src/engine/connection.rs`, `crates/mm-core/src/engine/session.rs`, `crates/mm-core/src/events.rs` (new `Effect`s)
- Test: `crates/mm-core/tests/engine.rs`, or a new `crates/mm-core/tests/engine_threads.rs` sharing `tests/support`.

**Interfaces:**
- `EngineConfig` gains:
  - `settings: Arc<dyn SettingsStore>`. `EngineConfig::new` takes it as a second argument; the desktop passes `FileSettings`.
  - `thread_read_interval: Duration` (5 s)
  - `thread_totals_interval: Duration` (5 s)
  - `inbox_page_size: u32` (25)
- New `Intent`s:
  - `OpenThread(String)`
  - `CloseThread`
  - `ShowThreads`: opens the inbox view, fetching its first page.
  - `LoadMoreThreads`
  - `FollowThread { root_id: String, follow: bool }`
  - `SetReplyMode(ReplyMode)`
- `Intent::Send` gains `root_id: Option<String>`.
- `Output::SendOk` becomes `SendOk { root_id: Option<String> }`, and `SendFailed` gains `root_id: Option<String>`, so the app restores the right draft.
- New `Effect`s:
  - `MarkThreadRead(String)`: throttled like `MarkViewed`.
  - `RefreshThreadTotals`: throttled.
  - `FetchThread(String)`: used when a thread event names a root that isn't stored.
- Behaviour:
  - `OpenThread` sets `open_thread`, emits, calls `post_thread`, merges, and fetches missing users. When focused, it marks read (locally first, then the server).
  - `OpenChannel` leaves `threads_view` and keeps any open pane. `ShowThreads` sets `threads_view = true`.
  - Window focus regained while a pane is open triggers `MarkThreadRead`, as channel viewing does today.
  - `posted` on the open thread while focused yields `MarkThreadRead`.
  - `SetReplyMode`:
    1. records the choice in `LocalSettings` and saves it;
    2. under `ModeScope::Account`, saves the preference and updates `store.preferences` locally first;
    3. sets `store.local_reply_mode`;
    4. calls `clear_loaded_posts()` and resets paging;
    5. refetches the open channel's first page with the new flag, and the open thread if any;
    6. refreshes the inbox (Collapsed) or drops it (Inline);
    7. emits.
  - A failed preference save keeps the local choice, logs a warning and shows the existing error line.
  - `fetch_page` and `catch_up` pass `collapsed = store.crt_enabled()`.
  - On login or restore, after `me` is known, load `LocalSettings` into `store.local_reply_mode`.
  - On the first Hello and on team switch, fetch the inbox's first page in Collapsed mode. A 4xx/5xx sets `inbox.available = false` without the error banner.
  - Logout clears all thread state.

- [ ] **Step 1: Write the failing tests** with the existing wiremock-plus-fake-WebSocket harness:
  - `open_thread_fetches_and_marks_read_when_focused`
  - `open_thread_unfocused_does_not_mark_read_until_focus` (Review Focus 5): a reply arrives while unfocused, so no read call is made. Focus comes back, so exactly one read call is made.
  - `reply_send_posts_with_root_and_reports_root_on_ok`
  - `reply_send_failure_returns_text_and_root`
  - `switch_mode_mid_paging_restarts_with_new_flag` (Review Focus 2): page 0 and page 1 load Inline. `SetReplyMode(Collapsed)` makes the next request `page=0` with `collapsedThreads=true`, and the view has no reply rows.
  - `switch_mode_under_default_on_saves_preference_and_local`
  - `switch_mode_under_always_on_saves_local_only`: no preferences request is received.
  - `local_mode_restored_on_restart_for_same_user_only`
  - `inbox_fetched_on_first_hello_in_collapsed_mode_only`
  - `inbox_error_hides_entry_without_banner`
  - `thread_event_for_unknown_root_fetches_it` (Review Focus 3)
  - `deleting_open_root_closes_pane` (Review Focus 4)
  - `follow_button_calls_put_then_delete`
  - `logout_clears_thread_state`
- [ ] **Step 2: Run them to make sure they fail.** Run: `cargo test -p mm-core`. Expected: compile errors or failures.
- [ ] **Step 3: Implement.** Keep `engine.rs` ≤ 700 lines; intent handlers for threads live in `engine/threads.rs`.
- [ ] **Step 4: Run the tests.** Run: `cargo test -p mm-core` three times in a row. Expected: all pass every time, with no timing flake.
- [ ] **Step 5: Commit.** Message: "Engine: thread pane, inbox, replies and reply-mode switching".

### Task 5: Desktop thread pane, Threads view and mode toggle

**Files:**
- Create: `crates/mm-desktop/src/thread_view.rs` (pane), `crates/mm-desktop/src/threads_list.rs` (inbox)
- Modify: `crates/mm-desktop/src/app.rs`, `crates/mm-desktop/src/main_view.rs`, `crates/mm-desktop/src/main.rs` (pass `FileSettings`)

**Interfaces:**
- Consumes: the ViewModel fields from Task 3 and the intents and outputs from Task 4.
- New `Message`s:
  - `OpenThread(String)`
  - `CloseThread`
  - `ShowThreads`
  - `LoadMoreThreads`
  - `ToggleFollow(String, bool)`
  - `SetReplyMode(ReplyMode)`
  - `ThreadDraftChanged(String)`
  - `SubmitReply`
  - pane visibility and measure messages mirroring the channel list's
- App state:
  - `thread_draft: String`, cleared when the pane opens on a different root;
  - `thread_heights`, a separate height map for the pane's virtual list.
- Layout:
  - The pane is a fixed 400 px right column with a header (channel label, Follow/Unfollow button, close ×), the root, a divider with the reply count, the replies, and a compose box.
  - The channel list's width source becomes window width − sidebar − pane (when open). A width change goes through the existing invalidation path.
- Rows:
  - **Collapsed:** a root with a summary shows "N replies" plus up to 3 participant names under its body. The line is bold with a mention pill when unread, and clicking it opens the thread.
  - **Inline:** a reply row shows a small "Replying to @author: snippet" line above its body ("Replying to a thread" when unknown), and clicking it opens the thread.
  - **Both modes:** every row shows a "Reply" button while hovered (iced `hover` or an equivalent `mouse_area` state) that opens the thread.
- Sidebar:
  - **Threads entry:** shown above the first section when `threads_entry` is Some, bold when unread, with a mention pill. Clicking it sends `ShowThreads`.
  - **Footer toggle:** a two-way "Threads: Collapsed | Inline" control beside Sign out, with the caption "Saved to your account" or "This app only" from `reply_mode_scope`.
- Threads view: replaces the channel area. Each item shows the channel label, author, snippet, reply count, participants and unread or mention state. Clicking one opens the pane; scrolling near the bottom sends `LoadMoreThreads` once per page.
- Reply submit mirrors the channel draft rules:
  - a blank draft doesn't send;
  - the text is kept until `SendOk { root_id }` for this root;
  - `SendFailed` restores it into an empty thread draft;
  - Enter sends.

- [ ] **Step 1: Write the failing tests** in `app.rs` tests, or a sibling tests module if `app.rs` would pass 1,600 lines:
  - `summary_click_sends_open_thread`
  - `threads_entry_click_sends_show_threads`
  - `reply_submit_sends_send_with_root`
  - `blank_reply_does_not_send`
  - `reply_failed_restores_thread_draft_only`
  - `thread_draft_cleared_when_other_root_opens`
  - `mode_toggle_sends_set_reply_mode`
  - `follow_toggle_sends_follow_intent`
  - `load_more_threads_sent_once_per_page`
  - `pane_open_narrows_list_width_and_invalidates_heights`
- [ ] **Step 2: Run them to make sure they fail.** Run: `cargo test -p mm-desktop`. Expected: compile errors.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the checks.** Run: `cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings && cargo fmt --all --check && cargo build --release -p mm-desktop`. Expected: all clean.
- [ ] **Step 5: Commit.** Message: "Desktop: thread pane, Threads view and reply-mode toggle".

### Task 6 (controller): smoke, baseline and docs

- [ ] Seed threads with `scripts/seed-posts.sh` or curl:
  - in Off-Topic, a root with 30 replies from admin and bob that mention alice;
  - in Image Test, a thread holding images;
  - a reply to a root more than 200 posts back in Scroll Test.
- [ ] Smoke on the release build, checking each item:
  - **Collapsed mode:** replies are hidden, summaries show, and the Threads badge counts.
  - **Opening a thread:** the badge clears and a reply sends.
  - **Live updates:** a live reply from admin updates both the summary and the open pane.
  - **Unfocused window:** the thread doesn't mark read until focus returns.
  - **Follow button:** Unfollow and Follow both work.
  - **Switching to Inline:** replies appear with context lines, and unreads switch to full counts.
  - **Persistence:** a restart keeps Inline, because the test server is `always_on` and the choice is stored locally.
  - **Account-scoped mode:** with the server temporarily on `default_on`, the toggle writes the preference, and the isolated official app follows after a reload. Restore `always_on` afterwards.
- [ ] Re-run `scripts/bench-vs-official.sh` for both clients. Add a "thread open" scenario to the script (open the 30-reply thread, scroll it, close it) and run it on both.
- [ ] Record the smoke table and the baseline rows in `docs/dev/testing.md`. Commit them signed.
