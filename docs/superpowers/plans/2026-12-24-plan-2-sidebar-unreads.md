# matters-most Plan 2: Sidebar & Unreads Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The sidebar matches the one the owner uses daily. It shows the server's categories in their saved order, with unread, mention and muted states, DM presence, live updates for new DMs and membership changes, and mark-as-read. It also fixes the two parked sync gaps from Plan 1.

**Architecture:**
- Sidebar data (categories, channel members, statuses, preferences, team unreads) joins the `Store`.
- Two new pure modules hold the logic:
  - `mm-core/src/sidebar.rs` turns the store into sections.
  - `mm-core/src/events.rs` applies a WebSocket event to the store and returns follow-up `Effect`s.
- The engine only orchestrates: it runs effects as REST calls. That keeps `engine.rs` from growing past its current 831 lines.

**Tech Stack:** unchanged from Plan 1 (Rust 1.90, iced 0.14, tokio, reqwest 0.13, tokio-tungstenite 0.30, wiremock).

**Spec:** `docs/superpowers/specs/2026-12-24-native-mattermost-client-design.md` (Goals: Sidebar; CRT both modes; live updates).

## Global Constraints

- Everything in Plan 1's Global Constraints still binds: no web view, server v11.4.0, token only in the keychain, `mm-api`/`mm-core` free of iced, Bearer auth on REST and WS, clippy `-D warnings` and `fmt --check` clean, signed commits.
- Sidebar = the server's **sidebar categories** (Favorites, Channels, Direct Messages, custom), **in their saved order** (spec).
- Editing categories is **out of scope**. The one write allowed is the collapsed flag, which the webapp also persists. Moving channels between categories, renaming, creating and deleting are milestone 3+.
- **CRT:** unread and mention counts use the `_root` fields when CRT is in effect, the plain fields otherwise.
  - The effective mode comes from the server's `CollapsedThreads` client-config value (`disabled` | `default_off` | `default_on` | `always_on`) and the user preference `display_settings` / `collapsed_reply_threads` (`on` | `off`).
  - The in-app toggle is milestone 4; this plan only reads the mode.
- Behaviour verified on the live 11.4 server (2026-12-24):
  - `POST channels/members/me/view` answers `{"status":"OK","last_viewed_at_times":{…}}` and emits WS `multiple_channels_viewed` with `data.channel_times`.
  - A new DM emits `direct_added` (`broadcast.channel_id`, `data.teammate_id`) *before* its first `posted`. The DM's `posted` has `data.team_id == ""`.
  - `posted.data.mentions` is a JSON **string** containing an array of user ids. DM posts include the recipient.
  - `sidebar_category_updated.data.updatedCategories` is a JSON **string** containing an array of categories.
  - Another user's `status_change` was **not** pushed to the observer, so presence must be polled.
  - Category `sorting` values seen: `""` (Favorites, Channels) and `"recent"` (Direct Messages).
  - Unauthenticated `config/client?format=old` omits `CollapsedThreads`; fetch it **with** the bearer token. The preview image reports `always_on`.

## Review Focus

1. **A message arrives in the open channel while the window is unfocused.** It must count as unread (bold, badge) and clear when the window regains focus. → Task 5 `posted_in_open_channel_while_unfocused_stays_unread_until_focus`.
2. **Your own message, posted from another device, arrives over the WebSocket.** It must not make the channel unread. → Task 3 `own_post_does_not_mark_unread`.
3. **You're removed from, or the server archives, the channel you're viewing.** It leaves the sidebar, the view moves to the team's first channel, and nothing panics. → Task 5 `removed_from_open_channel_moves_to_first_channel`.
4. **A DM arrives from someone the app has never loaded.** It appears in Direct Messages under their username, unread and with a mention badge, without a restart. → Task 5 `direct_added_shows_new_dm_with_label_and_badge`.
5. **CRT on, a thread reply lands in a channel.** The channel must not turn bold (only root posts count). → Task 3 `reply_under_crt_does_not_mark_channel_unread`.

---

### Task 1: API models and endpoints for sidebar data

**Files:**
- Modify: `crates/mm-api/src/models.rs`, `crates/mm-api/src/client.rs`, `crates/mm-api/src/lib.rs`
- Test: `crates/mm-api/tests/models.rs`, `crates/mm-api/tests/client_sidebar.rs` (new), fixtures in `crates/mm-api/tests/fixtures/`

**Interfaces:**
- Produces (models, same derive and serde-default conventions as Plan 1):
  - `Channel` gains `total_msg_count: i64`, `total_msg_count_root: i64`, `last_root_post_at: i64`, `delete_at: i64`.
  - `enum CategoryType { Favorites /*"favorites"*/, Channels /*"channels"*/, DirectMessages /*"direct_messages"*/, Custom /*"custom"*/, #[serde(other)] Unknown }`
  - `SidebarCategory { id, user_id, team_id: String, #[serde(rename="type")] kind: CategoryType, display_name: String, sorting: String, sort_order: i64, muted: bool, collapsed: bool, channel_ids: Vec<String> }`. It must re-serialize with `"type"`, because it's sent back on update.
  - `SidebarCategories { categories: Vec<SidebarCategory>, order: Vec<String> }`
  - `ChannelNotifyProps { mark_unread: String }`
  - `ChannelMember { channel_id, user_id: String, last_viewed_at, msg_count, mention_count, msg_count_root, mention_count_root: i64, notify_props: ChannelNotifyProps }`
  - `TeamUnread { team_id: String, msg_count, mention_count, msg_count_root, mention_count_root: i64 }`
  - `Preference { user_id, category, name, value: String }`
  - `UserStatus { user_id, status: String }`
  - `ClientConfig { #[serde(rename="CollapsedThreads")] collapsed_threads: String }`
- Produces (`Client`, async, `Result<_, ApiError>`):
  - `sidebar_categories(user_id: &str, team_id: &str) -> SidebarCategories`: `GET users/{uid}/teams/{tid}/channels/categories`
  - `update_sidebar_category(category: &SidebarCategory) -> SidebarCategory`: `PUT users/{category.user_id}/teams/{category.team_id}/channels/categories/{category.id}`, body = the category
  - `my_channel_members(team_id: &str) -> Vec<ChannelMember>`: `GET users/me/teams/{tid}/channels/members`
  - `channel(channel_id: &str) -> Channel`: `GET channels/{id}`
  - `my_channel_member(channel_id: &str) -> ChannelMember`: `GET channels/{id}/members/me`
  - `view_channel(channel_id: &str, prev_channel_id: Option<&str>) -> ()`: `POST channels/members/me/view`, body `{channel_id, prev_channel_id: prev or "", collapsed_threads_supported: true}`
  - `my_teams_unread() -> Vec<TeamUnread>`: `GET users/me/teams/unread`
  - `my_preferences() -> Vec<Preference>`: `GET users/me/preferences`
  - `client_config() -> ClientConfig`: `GET config/client?format=old`, authenticated
  - `user_statuses(ids: &[String]) -> Vec<UserStatus>`: `POST users/status/ids`. Empty input → `vec![]` with no request.

- [ ] **Step 1: Write failing tests.**
  - Model tests:
    - `categories_deserialize_live_shape`: the fixture is the live 11.4 response from the probe (three categories, `sorting` `""`/`""`/`"recent"`, `order` of three ids) → kinds `[Favorites, Channels, DirectMessages]`.
    - `unknown_category_type_is_unknown`.
    - `category_roundtrips_with_type_field`: serialize, then check the JSON has a `"type"` key and no `"kind"` key.
    - `channel_member_deserializes_live_shape`: includes `notify_props.mark_unread == "all"`.
    - `channel_has_unread_counters`: `total_msg_count_root`, `last_root_post_at`.
  - Client tests (wiremock): one per endpoint, asserting path, method, bearer header and decoded value.
    - `view_channel_sends_crt_flag`: body JSON equals `{"channel_id":"c1","prev_channel_id":"","collapsed_threads_supported":true}`.
    - `user_statuses_empty_makes_no_request`.
    - `update_category_puts_full_body`.
- [ ] **Step 2:** `cargo test -p mm-api` → the new tests FAIL.
- [ ] **Step 3:** Implement the models and methods. Reuse `get`/`post`/`get_with_query`; add a `put` helper beside them.
- [ ] **Step 4:** Tests, clippy, fmt → PASS.
- [ ] **Step 5: Commit** `"API: sidebar categories, channel members, unreads, statuses, view"`.

### Task 2: WebSocket events for sidebar and unreads

**Files:**
- Modify: `crates/mm-api/src/ws.rs`; call sites in `crates/mm-core/src/engine.rs` (compile fix only)
- Test: `crates/mm-api/tests/ws.rs`

**Interfaces:**
- Produces. `WsEvent` becomes:
  - `Hello { server_version, connection_id }` (unchanged)
  - `Posted { post: Post, mentions: Vec<String>, team_id: String }`. **Breaking:** was `Posted(Post)`; update the engine's match arms with no behaviour change. `mentions` is empty when `data.mentions` is absent. `team_id` is `data.team_id`, which is `""` for DMs/GMs.
  - `PostEdited(Post)`, `PostDeleted(Post)` (unchanged)
  - `ChannelsViewed { times: HashMap<String, i64> }`: from `multiple_channels_viewed` (`data.channel_times`) **and** from `channel_viewed` (`data.channel_id` → `{id: now_ms}`, with `now_ms` taken from the system clock).
  - `CategoriesUpdated(Vec<SidebarCategory>)`: from `sidebar_category_updated` (`data.updatedCategories`, a JSON string).
  - `CategoriesChanged { team_id: String }`: from `sidebar_category_created`, `sidebar_category_deleted` and `sidebar_category_order_updated` (`broadcast.team_id`, falling back to `data.team_id`).
  - `ChannelJoined { channel_id: String }`: from `direct_added`, `group_added`, and `user_added` when the added user is the observer. The engine decides that using `user_id`, so also carry `user_id: String` (`data.user_id`, or `""` for direct/group).
  - `ChannelLeft { channel_id: String, user_id: String }`: from `user_removed`. `channel_id` is `data.channel_id`, else `broadcast.channel_id`. `user_id` is `data.user_id`, else `broadcast.user_id`.
  - `ChannelUpdated(Channel)`: from `channel_updated` (`data.channel`, a JSON string).
  - `ChannelDeleted { channel_id: String }`: from `channel_deleted` (`data.channel_id`).
  - `StatusChanged { user_id: String, status: String }`: from `status_change`.
  - `PreferencesChanged(Vec<Preference>)`: from `preferences_changed` (`data.preferences`, a JSON string).
  - `Other(String)` (unchanged)
- `RawEvent` gains `broadcast: serde_json::Value` (default `Null`).

- [ ] **Step 1: Write failing tests.** Each one is a parse test on a fixture JSON frame.
  - Copy the live shapes from Global Constraints for `posted` (with `mentions` as a string), `direct_added`, `multiple_channels_viewed` and `sidebar_category_updated`.
  - Build the rest from the field list above.
  - Tests:
    - `posted_carries_mentions_and_team_id`
    - `posted_without_mentions_is_empty`
    - `multiple_channels_viewed_parses_times`
    - `channel_viewed_maps_to_channels_viewed`
    - `sidebar_category_updated_decodes_inner_json`
    - `category_created_uses_broadcast_team`
    - `direct_added_is_channel_joined`
    - `user_added_carries_user_id`
    - `user_removed_reads_data_then_broadcast`
    - `channel_updated_decodes_inner_json`
    - `channel_deleted_parses`
    - `status_change_parses`
    - `preferences_changed_decodes_inner_json`
  - Malformed inner JSON → `Err(Decode)` (one test, `bad_inner_json_is_decode_error`).
- [ ] **Step 2:** `cargo test -p mm-api --test ws` → FAIL.
- [ ] **Step 3:** Implement. Update `engine.rs` to match on `Posted { post, .. }`.
- [ ] **Step 4:** `cargo test --workspace`, clippy, fmt → PASS.
- [ ] **Step 5: Commit** `"WebSocket: sidebar, membership, viewed, status and preference events"`.

### Task 3: Store data and unread rules

**Files:**
- Modify: `crates/mm-core/src/store.rs`
- Test: unit tests in `store.rs`

**Interfaces:**
- Consumes: the Task 1 models.
- Produces. New `Store` fields:
  - `categories: HashMap<String /*team*/, SidebarCategories>`
  - `members: HashMap<String /*channel*/, ChannelMember>`
  - `statuses: HashMap<String /*user*/, String>`
  - `preferences: HashMap<(String, String) /*(category, name)*/, String>`
  - `crt_server: String`
  - `team_unreads: HashMap<String, TeamUnread>`
  - `focused: bool` (default `true`)
- `Store::crt_enabled(&self) -> bool`:
  - `crt_server` `"always_on"` → true; `"disabled"` → false.
  - `"default_on"` → the preference `("display_settings","collapsed_reply_threads")` is not `"off"`.
  - `"default_off"` → that preference equals `"on"`.
  - anything else, including `""` → false.
- `Store::set_channels` now also **drops** channels of that team that are absent from the new list, along with their members and posts. Direct/Group channels are team-independent and shared across teams, so they're dropped only when absent from every loaded team's list.
- `Store::remove_channel(&mut self, channel_id: &str)`: removes the channel from `channels`, every `team_channels` list, `members`, `posts`/`channel_posts`, and every category's `channel_ids`. If it was `open_channel`, set that to `None`.
- `Store::apply_posted(&mut self, post: &Post, mentions: &[String])`. This runs **in addition to** `upsert_post`, and never twice for the same post id: track applied ids, or check `upsert_post`'s return. Effects:
  - The channel's `total_msg_count += 1` and `last_post_at = max(last_post_at, create_at)`.
  - If `post.root_id` is empty: `total_msg_count_root += 1` and `last_root_post_at = max(.., create_at)`.
  - If `post.user_id == me.id`, the member counts as read: `msg_count = total_msg_count`, `msg_count_root = total_msg_count_root`, both mention counts set to 0, `last_viewed_at = create_at`.
  - Else, if the channel is `open_channel` and `focused`, it counts as read in the same way. The engine also sends `view_channel` (Task 5).
  - Else, if `mentions` contains `me.id`: `mention_count += 1`, and `mention_count_root += 1` when `root_id` is empty.
  - Change `upsert_post` to return `bool` (true = the post was new to its channel) so the engine can gate `apply_posted`.
- `Store::apply_viewed(&mut self, channel_id: &str, at: i64)`: `last_viewed_at = at`, `msg_count = total`, `msg_count_root = total_root`, both mention counts 0. Ignored when there's no member for the channel.
- `pub struct Unread { pub unread: bool, pub mentions: i64 }`
- `Store::channel_unread(&self, channel_id: &str) -> Unread`:
  - CRT on: `unread = total_msg_count_root - msg_count_root > 0`, `mentions = mention_count_root`.
  - CRT off: the plain fields.
  - Missing channel or member → `Unread { unread: false, mentions: 0 }`.
- `Store::is_muted(&self, channel_id: &str) -> bool`: `notify_props.mark_unread == "mention"`, or the channel is in a category with `muted == true`.

- [ ] **Step 1: Write failing tests:**
  - CRT resolution: `crt_resolution_table` covers all four server values × pref on/off/absent.
  - Unread rules:
    - `unread_uses_root_counts_under_crt`
    - `unread_uses_plain_counts_without_crt`
    - `own_post_does_not_mark_unread`
    - `mention_increments_mentions`
    - `reply_under_crt_does_not_mark_channel_unread`: a reply (root_id set) from someone else; CRT on → unread false, mentions unchanged even if mentioned.
    - `reply_without_crt_marks_unread`
    - `post_in_open_focused_channel_is_read`
    - `post_in_open_unfocused_channel_is_unread`
    - `apply_posted_twice_counts_once`
    - `apply_viewed_clears_counts`
  - Muting: `muted_by_mark_unread_mention`, `muted_by_category`.
  - Channel lifecycle:
    - `set_channels_drops_channels_missing_from_team`
    - `set_channels_keeps_dm_listed_by_another_team`
    - `remove_channel_clears_everything_and_open`
- [ ] **Step 2:** `cargo test -p mm-core --lib` → FAIL.
- [ ] **Step 3:** Implement in `store.rs`. If `store.rs` passes ~500 lines, move the unread functions into `crates/mm-core/src/unread.rs` (impl blocks on `Store` in a second file) and say so in the report.
- [ ] **Step 4:** Tests, clippy, fmt → PASS.
- [ ] **Step 5: Commit** `"Store: categories, members, CRT-aware unread and mention rules"`.

### Task 4: Sidebar sections and team badges

**Files:**
- Create: `crates/mm-core/src/sidebar.rs`
- Modify: `crates/mm-core/src/view.rs`, `crates/mm-core/src/lib.rs`
- Test: unit tests in `sidebar.rs` and `view.rs`

**Interfaces:**
- Consumes: `Store` (Task 3).
- Produces:
  - `pub enum Presence { Online, Away, Dnd, Offline }`. Map `"online"`, `"away"`, `"dnd"`, and anything else → `Offline`.
  - `ChannelItem` becomes `{ id, label: String, kind: ChannelType, unread: bool, mentions: i64, muted: bool, presence: Option<Presence> }`. `presence` is `Some` only for Direct channels, using the other user's status.
  - `pub struct SidebarSection { pub id: String, pub title: String, pub collapsed: bool, pub channels: Vec<ChannelItem> }`
  - `TeamItem` gains `unread: bool, mentions: i64`.
  - `ViewModel`: `channels: Vec<ChannelItem>` is **replaced** by `sections: Vec<SidebarSection>`. It also gains `last_server: Option<String>`, which is the server URL to prefill on the login form (set by the engine, see Task 5).
  - `pub fn build_sidebar(store: &Store, team_id: &str) -> Vec<SidebarSection>` in `sidebar.rs`. `build_view` calls it for the current team.
- Rules for `build_sidebar`:
  1. Sections follow `categories[team].order`. Ids in `order` that have no category are skipped, and categories missing from `order` are appended by `sort_order`.
  2. Each section lists its `channel_ids` that exist in the store, are not `Unknown` type, and are not archived (`delete_at > 0`). An archived channel is still listed if it's the open channel.
  3. Sorting within a section:
     - `"alpha"`: by label, case-insensitive.
     - `"recent"`: by activity descending (`last_root_post_at` under CRT, else `last_post_at`), ties broken by label.
     - `"manual"`: `channel_ids` order.
     - `""`: `"recent"` for the `DirectMessages` category, `channel_ids` order for the others.
  4. Team channels the store has but no category lists are appended: Open/Private ones to the `Channels`-type section, Direct/Group to the `DirectMessages`-type section, sorted by that section's rule. This also covers a DM that arrived before its category update.
  5. If the team has **no** categories loaded, synthesize two sections, "Channels" (alpha) and "Direct Messages" (recent), with ids `"fallback_channels"` and `"fallback_dms"`.
  6. A collapsed section shows only channels that are unread, have mentions, or are open.
  7. The `DirectMessages` section shows at most `limit` channels after sorting. `limit` comes from the preference `("sidebar_settings","limit_visible_dms_gms")` parsed as a number; default **20**; `"all"` or unparseable → unlimited. Unread, mentioned and open DMs beyond the limit are still shown, at their sorted positions.
  8. Team badges:
     - The current team sums its listed channels: `unread` = any unread channel that isn't muted; `mentions` = the sum of mentions.
       - *Changed by ruling R3 (final review): Direct and Group channels are excluded from the current team's badge.*
     - Other teams use `team_unreads`: `unread` = `msg_count_root > 0` under CRT, else `msg_count > 0`; `mentions` = the matching mention field.

- [ ] **Step 1: Write failing tests** for each numbered rule:
  - `sections_follow_category_order`
  - `orphan_order_ids_skipped_and_unordered_categories_appended`
  - `archived_hidden_unless_open`
  - `alpha_sorting`
  - `recent_sorting_uses_root_activity_under_crt`
  - `manual_and_default_sorting`
  - `uncategorized_channels_fall_into_default_sections`
  - `no_categories_synthesizes_fallback`
  - `collapsed_shows_only_unread_mentioned_or_open`
  - `dm_limit_default_20_keeps_unread_beyond_limit`
  - `dm_limit_all_is_unlimited`
  - `dm_presence_from_status`
  - `muted_channel_marked_muted`
  - `current_team_badge_ignores_muted_unread_but_counts_mentions`
  - `other_team_badge_from_team_unreads_respects_crt`
  - Update the existing `build_view` tests for `sections`.
- [ ] **Step 2:** `cargo test -p mm-core --lib` → FAIL.
- [ ] **Step 3:** Implement `sidebar.rs`, update `view.rs`, and re-export from `lib.rs` (ruling R3 from Plan 1).
- [ ] **Step 4:** Tests, clippy, fmt → PASS. `mm-desktop` will not compile until Task 6; keep it compiling with the smallest change (flatten `sections` into a list) and note it.
- [ ] **Step 5: Commit** `"Sidebar sections, presence and team badges"`.

### Task 5: Event application and engine wiring

**Files:**
- Create: `crates/mm-core/src/events.rs`
- Modify: `crates/mm-core/src/engine.rs`, `crates/mm-core/src/lib.rs`
- Test: unit tests in `events.rs`; `crates/mm-core/tests/engine.rs` (extend `tests/support/mod.rs` as needed)

**Interfaces:**
- Consumes: Tasks 1–4.
- Produces:
  - `pub enum Effect { FetchChannel(String), RefetchCategories(String /*team*/), FetchMissingUsers, MarkViewed(String /*channel*/), RefreshTeamUnreads, ReloadOpenChannelElsewhere }`
  - `pub fn apply_event(store: &mut Store, event: WsEvent) -> Vec<Effect>`. It is pure: it mutates the store and returns follow-ups, with no I/O. Behaviour per event:
    - `Posted { post, mentions, team_id }`, when the channel isn't in the store:
      - `team_id == ""` (a DM/GM not yet loaded) or `team_id` is the current team (a channel just joined) → `[FetchChannel(id)]`;
      - otherwise (another team) → `[RefreshTeamUnreads]`.
    - `Posted`, when the channel is known: `upsert_post`; if new, `apply_posted`; add `FetchMissingUsers`; add `MarkViewed(id)` if it's the open channel, the window is focused, and the author isn't me.
    - `PostEdited` / `PostDeleted`: as in Plan 1.
    - `ChannelsViewed { times }`: `apply_viewed` for each.
    - `CategoriesUpdated(cats)`: replace those categories in place, matched by id, in `categories[cat.team_id]`.
    - `CategoriesChanged { team_id }`: `[RefetchCategories(team_id)]`.
    - `ChannelJoined { channel_id, user_id }`: if `user_id` is empty or is me → `[FetchChannel(channel_id)]`; else ignore.
    - `ChannelLeft { channel_id, user_id }`: if it's me → `remove_channel`, plus `[ReloadOpenChannelElsewhere]` if it was open; else ignore.
    - `ChannelUpdated(ch)`: replace the stored channel, keeping counters if the incoming ones are 0. If `delete_at > 0` and it isn't open → `remove_channel`.
    - `ChannelDeleted { channel_id }`: `remove_channel`, plus `[ReloadOpenChannelElsewhere]` if it was open.
    - `StatusChanged`: update `statuses`.
    - `PreferencesChanged(prefs)`: upsert into `preferences`. This changes CRT or the DM limit live.
- Engine changes:
  - **Initial load**, after teams. In this order, all before the WS connect:
    1. `client_config` → `crt_server`
    2. `my_preferences`
    3. for the current team: `my_channels`, `my_channel_members`, `sidebar_categories(me.id, team)`
    4. `my_teams_unread`
    5. `user_statuses` for the DM partners of the current team
  - `SelectTeam` loads members and categories for a team not yet loaded.
  - **Opening a channel** (initial, `OpenChannel`, `ReloadOpenChannelElsewhere`):
    - After setting `open_channel`, call `view_channel(new, prev)` and `apply_viewed(new, now)` locally, without waiting for the WS echo.
    - The default channel is the first channel of the first section, else the first Open channel (Plan 1's rule as fallback).
    - `ReloadOpenChannelElsewhere` opens the team's default channel.
  - **New intents:**
    - `Intent::WindowFocused(bool)`: sets `store.focused`. On gaining focus, if the open channel is unread → `view_channel` + `apply_viewed`.
    - `Intent::ToggleCategory(String /*category id*/)`: optimistically flip `collapsed` in the store and emit, then `update_sidebar_category`. On error, flip back and set `error`.
  - Both new intents get a `Debug` arm in the hand-written impl.
  - **Effects** run after each `apply_event`, in order:
    - `FetchChannel`: `channel` + `my_channel_member`, insert into `team_channels` for the current team (DMs: every loaded team), then `RefetchCategories(current team)`.
    - `FetchMissingUsers`: as in Plan 1.
    - `MarkViewed`: `view_channel`. Debounce: at most one call per channel per 2 s; the store is already updated.
    - `RefreshTeamUnreads`: `my_teams_unread`, at most once per 5 s.
    - `RefetchCategories`: `sidebar_categories` for that team.
    - REST failures inside effects follow Plan 1's `rest_failed` rules (401 → expire; other → `error`, cleared on the next success).
  - **Presence polling:** every **60 s** while `Connected`, `user_statuses` for the current team's DM partners.
  - **Parked P1 (revoked token loops):** count consecutive WS connections that close **before** `Hello`. At **3**, call `me()`. A 401 → `expire()` (logged out, expired notice, token cleared). Success → reset the counter and continue the backoff. Reset the counter on every `Hello`.
  - **Parked P2 (startup gap):** before the first WS connect after the initial load, set `catch_up_since = Some(newest_seen_at)` (when non-zero), so the first `Hello` runs a catch-up like a reconnect does.
  - **`last_server`:** set from the saved session on resume and kept after expiry or logout (Plan 1 deferred minor), so the login form can prefill it.

- [ ] **Step 1: Write failing tests.**
  - Pure, in `events.rs`, one per event bullet above:
    - `posted_for_unknown_dm_fetches_channel`
    - `posted_for_unknown_channel_in_current_team_fetches_channel`
    - `posted_for_other_team_refreshes_team_unreads`
    - `posted_in_open_focused_channel_marks_viewed`
    - `posted_by_me_in_open_channel_does_not_mark_viewed`
    - `channels_viewed_clears_counts`
    - `categories_updated_replaces_in_place`
    - `categories_changed_refetches`
    - `channel_joined_by_me_fetches`
    - `channel_joined_by_other_ignored`
    - `channel_left_by_me_removes_and_reloads_if_open`
    - `channel_updated_archived_removes`
    - `channel_deleted_removes`
    - `status_changed_updates_presence`
    - `preferences_changed_switches_crt`
  - Engine, wiremock plus the WS helper:
    - `initial_load_builds_sections_from_categories`
    - `opening_channel_calls_view_with_prev`
    - `posted_in_open_channel_while_unfocused_stays_unread_until_focus`
    - `direct_added_shows_new_dm_with_label_and_badge`: the WS sends `direct_added`, then `posted` with mentions; the mocks serve `channels/{id}`, `members/me`, the user and updated categories → the DM section lists the label `admin` with `mentions == 1`.
    - `removed_from_open_channel_moves_to_first_channel`
    - `toggle_category_puts_collapsed_and_reverts_on_error`
    - `presence_polled_every_interval`: make the interval configurable on `EngineConfig` as `presence_interval: Duration` (default 60 s).
    - `three_drops_before_hello_probe_me_and_expire_on_401`
    - `first_hello_catches_up_posts_since_initial_load`
- [ ] **Step 2:** `cargo test -p mm-core` → FAIL.
- [ ] **Step 3:** Implement `events.rs`, then wire the engine. Moving Plan 1's post-event handling into `apply_event` is expected; `engine.rs` should come out **no larger** than it went in (831 lines). If it can't, report DONE_WITH_CONCERNS with the line count.
- [ ] **Step 4:** Run the engine suite 5 times in a row, plus clippy and fmt → PASS.
- [ ] **Step 5: Commit** `"Events module, sidebar sync, mark-as-read, presence; fix revoked-token loop and startup gap"`.

### Task 6: Desktop sidebar UI

**Files:**
- Modify: `crates/mm-desktop/src/main_view.rs`, `crates/mm-desktop/src/app.rs`, `crates/mm-desktop/src/login.rs`, `crates/mm-desktop/src/bridge.rs` or `main.rs` (window-focus subscription)
- Test: unit tests in `app.rs` (update transitions) and pure helpers in `main_view.rs`

**Interfaces:**
- Consumes: `ViewModel.sections`, `TeamItem.{unread,mentions}`, `ChannelItem.{unread,mentions,muted,presence}`, `ViewModel.last_server`, `Intent::{WindowFocused, ToggleCategory}`.
- Produces: `Message::CategoryClicked(String)`, `Message::WindowFocus(bool)`.
- UI rules:
  - **Section header:** uppercase small title, with a chevron ▸ when collapsed or ▾ when expanded. Clicking it sends `ToggleCategory`.
  - **Channel row:**
    - prefix `#` (Open), a lock glyph (Private), a presence dot (Direct), or a people glyph (Group);
    - the label is bold when `unread && !muted`; dimmed when `muted`;
    - a right-aligned pill shows `mentions` when > 0 (`99+` above 99);
    - the open row is highlighted as before.
  - **Presence dot colours:** Online green, Away amber, Dnd red, Offline a hollow grey ring. Take the colours from the iced theme palette (success, warning and danger, in that order).
  - **Team button:** the initials as before, plus a small dot when `unread`, or a pill with `mentions` when > 0.
  - **Window focus:** subscribe to iced window focus events → `Message::WindowFocus(b)` → `Intent::WindowFocused(b)`. Send the intent only on change.
  - **Login form:** prefill the server field from `view.last_server` whenever the login screen appears and the field is empty.

- [ ] **Step 1: Write failing tests** (on `App::update` or pure helpers):
  - `category_click_sends_toggle_intent`
  - `focus_change_sends_intent_once`
  - `mention_pill_text` (`0` → None, `5` → "5", `150` → "99+")
  - `row_style_bold_only_when_unread_and_not_muted`
  - `login_prefills_server_from_last_server`
- [ ] **Step 2:** `cargo test -p mm-desktop` → FAIL.
- [ ] **Step 3:** Implement. Check the iced 0.14 window-event subscription API in `~/.cargo/registry/src/*/iced*-0.14*`.
- [ ] **Step 4:** Tests, clippy, fmt → PASS; `cargo build --release -p mm-desktop` succeeds.
- [ ] **Step 5: Commit** `"Desktop: categorized sidebar, unread and mention badges, presence, focus"`.

### Task 7: Live verification on 11.4

**Files:**
- Modify: `crates/mm-api/tests/live.rs`, `docs/dev/testing.md`, `scripts/test-server.sh` (if seeding needs a custom category or a second team)
- Create: nothing else

**Interfaces:**
- Consumes: everything above; the Plan 1 test server (`scripts/test-server.sh up`, test credentials in the script).

- [ ] **Step 1: Write live tests** (they return early without `MM_LIVE_URL`):
  - `live_categories_members_and_unreads`: login as alice → `sidebar_categories`, `my_channel_members`, `my_teams_unread` and `client_config` all decode.
  - `live_view_channel_emits_viewed_event`: open the WS, call `view_channel` → a `ChannelsViewed` event with that channel within 5 s.
  - `live_direct_added_then_posted`: the admin creates a DM with alice and posts → alice's WS yields `ChannelJoined`, then `Posted` with alice in `mentions`.
  - `live_category_update_event`: alice PUTs her Favorites with one channel → a `CategoriesUpdated` event.
  - `live_preferences_and_status_parse`: `my_preferences` and `user_statuses` decode.
- [ ] **Step 2:** `scripts/test-server.sh up && MM_LIVE_URL=http://localhost:8065 cargo test -p mm-api --test live` → PASS. Fix any mismatch, with a regression test in the unit suite.
- [ ] **Step 3: Manual smoke** (the controller drives the release build with xdotool, as in Plan 1). Record each result in `docs/dev/testing.md` under "Plan 2 smoke results":
  - the sidebar shows Favorites, Channels and Direct Messages in server order;
  - the admin mentions alice in an unopened channel → bold row plus a "1" pill, and a team badge;
  - opening the channel clears both;
  - alice favourites a channel in the web UI → it moves into Favorites live;
  - the admin starts a new DM → it appears with the label `admin`, a presence dot and a pill;
  - collapsing a category persists across an app restart;
  - with the window unfocused, a post in the open channel leaves it bold; focusing clears it;
  - revoking alice's sessions while the app runs → the login screen within about 3 reconnect attempts, with the server URL prefilled.
- [ ] **Step 4:** Record idle RSS with the sidebar populated (same method as Plan 1, Town Square open) next to the Plan 1 baseline.
- [ ] **Step 5:** `cargo test --workspace`, clippy, fmt → PASS.
- [ ] **Step 6: Commit** `"Live tests and smoke results for sidebar and unreads"`.
