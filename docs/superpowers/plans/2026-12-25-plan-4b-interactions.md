# Plan 4b: Reactions, Editing and Typing

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:**
- Show reactions under every post. Add and remove your own, from a reaction chip, from quick-react buttons on hover, or from an emoji picker.
- Edit and delete your own messages, in the channel and in the thread panel, with an "(edited)" marker.
- Show who is typing in the open channel and the open thread, and tell the server when you type.
- Fix a bug the probes found: a post deleted while you watch stays on screen, because the server's `post_deleted` event carries `delete_at: 0`.

**Architecture:**
- **mm-api** gains the `Reaction` model, `Post.edit_at`, `PostMetadata.reactions`, three client-config fields, six REST calls, and three WebSocket events.
- **mm-core:**
  - Reaction, typing and recent-emoji state, and the edit permission rule, live in a new `mm-core/src/interactions.rs`, with `impl Store` blocks like `threads.rs`.
  - `events.rs` arms for the new events delegate to it.
  - The view model gains reaction chips, an edited flag, per-post actions and typing lines. The builders go in a new `view/interactions.rs`.
  - The engine's new intents are handled in a new `engine/interactions.rs`. `Intent` and `Output` move out of `engine.rs` into `engine/intents.rs`, so `engine.rs` stays under its size cap.
- **mm-desktop:**
  - A hover action bar on every non-system post, in the channel and in the thread panel.
  - Reaction chips, an emoji picker overlay, an inline editor, an inline delete confirmation, and a typing line under each composer.
  - Each piece lives in its own module.

**Tech Stack:** as Plan 4a. No new crates: the `emojis` crate, already used for shortcodes, supplies the picker's list and groups.

**Spec:** docs/superpowers/specs/2026-12-24-native-mattermost-client-design.md. Read the v1 Goals "Reactions: show, add and remove", "Edit and delete your own messages" and "Live updates through the WebSocket", and the anti-goals on speed and parity. Plan 4a is the base: the thread panel, `ReplyMode`, and the `Throttle` and tick timer in the engine.

## Global Constraints

- **Server shapes**, probed against the 11.4 test server on 2026-12-25:
  - **Reactions:**
    - `POST /reactions` takes `{user_id, post_id, emoji_name}` and returns the reaction.
    - `DELETE /users/{user_id}/posts/{post_id}/reactions/{emoji_name}` returns 200.
    - A post's reactions arrive in `metadata.reactions`, both from `GET /posts/{id}` and in channel post lists. Each is `{user_id, post_id, emoji_name, create_at, …}`.
    - Names are stored as sent: `"+1"` and `"thumbsup"` are two different reactions.
  - **Editing and deleting:**
    - `PUT /posts/{id}/patch` takes `{message}` and returns the post with `edit_at` set.
    - `DELETE /posts/{id}` returns `{"status":"OK"}`. A later `GET` of that post gives 404.
  - **Typing:** `POST /users/{user_id}/typing` takes `{channel_id, parent_id}`, where `parent_id` is `""` for the channel. It returns 200.
  - **Client config** (`GET /config/client?format=old`), all strings:
    - `PostEditTimeLimit`: seconds, `"-1"` for no limit.
    - `EnableUserTypingMessages`: `"true"` or `"false"`.
    - `TimeBetweenUserTypingUpdatesMilliseconds`: `"5000"` by default.
  - **Custom emoji list:** `GET /emoji?page=N&per_page=200&sort=name`.
  - **WebSocket events:**
    - `reaction_added` and `reaction_removed`: `data.reaction` is a JSON string. In `reaction_removed` its `channel_id` is `""`; `broadcast.channel_id` has it.
    - `typing`: `data.user_id`, `data.parent_id` and `broadcast.channel_id`. The sender is in `broadcast.omit_users`, so you never get your own.
    - `post_edited`: `data.post` carries `edit_at` and `metadata.reactions`.
    - `post_deleted`: `data.post` has `delete_at: 0` and stripped metadata. **Treat every `post_deleted` as deleted**, whatever its `delete_at` says.
- **Recent emoji** use the webapp's preference: category `recent_emojis`, name = my user id, value a JSON array of `{"name": "<emoji name>", "usageCount": <n>}`, most recent first.
  - Read it from the preferences already fetched at sign-in and from `preferences_changed`.
  - Write it with `save_preferences` after each reaction you add: move that name to the front, increment its count, and keep at most 20 entries.
  - With no preference, the quick-react set is `["+1", "smile", "white_check_mark"]`.
  - A value that doesn't parse counts as absent; never overwrite it with an empty list.
- **Reaction display:**
  - One chip per distinct `emoji_name`, ordered by the earliest `create_at` among that name's reactions.
  - A chip shows the glyph and the count. It is highlighted when one of the reactions is mine.
  - Glyph lookup:
    1. `emojis::get_by_shortcode(name)`;
    2. else a custom emoji with that name, from `post.metadata.emojis`, then the store's custom emoji list, rendered as `MediaKey::Emoji(id)`;
    3. else the text `:name:`.
  - Hovering a chip shows who reacted: `"You, alice and bob reacted with :smile:"`. "You" comes first. After three names it becomes `"and N others"`.
- **Reactions are optimistic and idempotent:**
  - Adding a (user, name) pair that's already there does nothing; removing one that isn't does nothing. So the WebSocket echo of your own change never doubles a count or takes it below zero.
  - If the REST call fails, undo the local change and show the banner `"Couldn't add the reaction"` (or `"Couldn't remove the reaction"`).
  - Picking an emoji you have already reacted with does nothing. Clicking your highlighted chip removes yours; clicking any other chip adds yours.
- **Edit and delete permission:**
  - You may edit and delete only your own posts: non-system (`type` not starting with `system_`), not deleted.
  - Editing also needs `PostEditTimeLimit` ≤ 0, or `now - create_at` < limit × 1000 ms.
  - The server's answer is final. A 403 on save shows its message under the editor and keeps your text.
- **Editing:**
  - The editor replaces the message body in place, in an iced `text_editor` prefilled with the message.
  - **Enter** saves, **Shift+Enter** inserts a newline, and **Esc** or **Cancel** abandons the edit.
  - Saving unchanged text just closes the editor, without a request. Saving empty or whitespace-only text opens the delete confirmation instead.
  - Only one editor is open at a time.
  - After a successful save, the post shows `(edited)` (secondary text, size 11) right after its body whenever `edit_at > 0`.
- **Deleting:**
  - **Delete** replaces the row's hover bar with an inline confirmation: `"Delete this message?"` and the buttons **Delete** and **Cancel**. For a root with replies it reads `"Delete this message and its N replies?"`.
  - On success the post leaves every list at once. A deleted root closes its thread panel (Plan 4a's `remove_thread`). A deleted reply decrements its root's count (Plan 4a's `apply_post_deleted`).
  - On failure the banner shows `"Couldn't delete the message"`.
- **Typing out:**
  - When a composer's text changes to non-empty, send `POST /users/{me}/typing` for that composer's channel, with `parent_id` set to the thread root in the panel.
  - Send at most once per `TimeBetweenUserTypingUpdatesMilliseconds` per (channel, parent), using the existing `Throttle`.
  - Send nothing when `EnableUserTypingMessages` is `"false"`.
  - On failure, log a warning and show no banner.
- **Typing in:**
  - Each (channel, parent, user) entry expires `TimeBetweenUserTypingUpdatesMilliseconds` (default 5000) after its last event. A `posted` from that user in that channel and parent clears it at once.
  - The channel line shows parent `""` entries. In Inline mode it shows every entry for the channel.
  - The thread panel's line shows entries whose parent is the open root.
  - Wording, with display names from the store:
    - one name: `"alice is typing…"`;
    - two names: `"alice and bob are typing…"`;
    - three names: `"alice, bob and carol are typing…"`;
    - more than three: `"alice, bob, carol and N others are typing…"`.
  - The line sits in a fixed 16 px slot under the composer, so it never shifts the layout.
  - Expiry is driven by the engine's existing tick (`next_tick` returns the earliest typing expiry), not one timer per entry.
- **Hover action bar**, on every non-system post in both lists, right-aligned, using the existing `hover` pattern:
  - the quick-react set as three emoji buttons;
  - a picker button labelled `"+☺"`;
  - **Reply** (channel list only);
  - **Edit** and **Delete** when allowed.
- **Emoji picker:**
  - A 360 × 320 px card stacked over the bottom-right of the list it was opened from.
  - A transparent full-size layer behind it closes the card on click. **Esc** closes it too.
  - A search input at the top has focus when the picker opens.
  - Tabs: **Recent**, then the `emojis::Group` groups in the crate's order, then **Custom** when the server has any.
  - Without a query it shows the selected tab's emoji as a grid of 32 px buttons. With a query it shows up to 120 matches whose shortcodes contain the query (case-insensitive), unicode first, then custom.
  - The custom emoji list is fetched once, the first time the picker opens: pages of 200, at most 5 pages.
  - Choosing an emoji adds the reaction and closes the card.
- **Sizes and dependencies:**
  - `engine.rs` ≤ 700 lines, `events.rs` ≤ 700, `view.rs` ≤ 700, `main_view.rs` ≤ 800, `app.rs` ≤ 1,600.
  - New code goes in new modules.
  - mm-api and mm-core have no iced dependency.
  - `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --all --check` are clean.
- **Security:**
  - No web views.
  - The token lives only in the OS keychain.
  - Test credentials live only in `scripts/test-server.sh`. Never print or log passwords or tokens.
- **Commits:**
  - Commits are signed: `SSH_AUTH_SOCK=/run/user/1000/matters-most-ssh.sock git commit …`. Never disable signing.
  - Message trailer: `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. **Your own reaction echo racing the REST reply.** You click 👍; the `reaction_added` echo arrives before or after `POST /reactions` returns. The count is 1 either way. Clicking it off again quickly ends at 0, never −1, and never leaves a ghost chip. Test it in Task 2 (store idempotence) and Task 4 (echo before and after the reply).
2. **Reactions, edits and deletes for posts that aren't loaded** (an old post, another channel, or a post in a closed thread). They change nothing visible, start no fetch, and don't panic. A delete of an unloaded reply still decrements a known root's count, once. Test it in Task 2.
3. **Editing a post that has images, files or custom emoji.** The edited post keeps rendering its attachments: the edit event's `metadata` replaces the old one, and the server sends the full metadata. The rich body is rebuilt, and the `(edited)` marker appears without a reload. Test it in Task 2 (a fixture edit event with files keeps them) and Task 3 (the marker).
4. **Typing from someone who then posts, or switches channel.** The line clears as soon as their post arrives. It never shows in a channel you have left. It expires 5 s after their last keystroke even with no other events, through the tick. Test it in Tasks 2 and 4.
5. **The edit window has closed** (`PostEditTimeLimit` > 0 and the post is older). The row offers no Edit. If the server refuses a save anyway (403), the editor stays open with your text and the server's message. Test it in Task 2 (the rule) and Task 4 (the 403 path).

---

### Task 1: Reaction, edit and typing API in mm-api

**Files:**
- Modify: `crates/mm-api/src/models.rs`, `crates/mm-api/src/client.rs`, `crates/mm-api/src/ws.rs`, `crates/mm-api/src/lib.rs` (re-exports)
- Test: `crates/mm-api/tests/client_endpoints.rs`, `crates/mm-api/tests/models.rs`, `crates/mm-api/tests/ws.rs`, `crates/mm-api/tests/live.rs`

**Interfaces:**
- Produces, in models:
  - `Reaction { user_id, post_id, emoji_name, channel_id: String, create_at: i64 }`, with `#[serde(default)]`.
  - `PostMetadata.reactions: Vec<Reaction>`, with null treated as empty via `null_as_default`.
  - `Post.edit_at: i64`.
  - `ClientConfig` gains `post_edit_time_limit` (`PostEditTimeLimit`), `enable_user_typing_messages` (`EnableUserTypingMessages`) and `typing_interval_ms` (`TimeBetweenUserTypingUpdatesMilliseconds`), all `String`, defaulting to empty.
- Produces, in the client:
  - `add_reaction(user_id, post_id, emoji_name) -> Reaction`
  - `remove_reaction(user_id, post_id, emoji_name) -> ()`. Percent-encode the name in the path, because `+1` must arrive as `%2B1`.
  - `patch_post(post_id, message) -> Post`
  - `delete_post(post_id) -> ()`
  - `publish_typing(user_id, channel_id, parent_id) -> ()`
  - `custom_emoji(page: u32, per_page: u32) -> Vec<CustomEmoji>`
- Produces, in `WsEvent`:
  - `ReactionAdded(Reaction)` and `ReactionRemoved(Reaction)`. Decode `data.reaction` as a JSON string, also accepting an object. An empty `channel_id` takes `broadcast.channel_id`.
  - `Typing { channel_id, parent_id, user_id: String }`.

- [ ] **Step 1: Write the failing tests**
  - `client_endpoints.rs`:
    - `add_reaction_posts_body`: `body_json` is `{"user_id":"u1","post_id":"p1","emoji_name":"smile"}`.
    - `remove_reaction_encodes_plus`: the request path ends `/users/u1/posts/p1/reactions/%2B1`.
    - `patch_post_puts_message`: path `/posts/p1/patch`, body `{"message":"new"}`, and the decoded `edit_at == 5`.
    - `delete_post_deletes`: `DELETE /posts/p1` with a `{"status":"OK"}` reply returns Ok.
    - `publish_typing_posts_parent`: path `/users/u1/typing`, body `{"channel_id":"c1","parent_id":"r1"}`.
    - `custom_emoji_pages`: the matcher requires `page=1`, `per_page=200` and `sort=name`.
  - `models.rs`:
    - `post_reactions_decode`: one reaction is read from `metadata.reactions`.
    - `post_reactions_null_is_empty`
    - `client_config_typing_fields`: `"5000"` and `"-1"` decode into the new fields.
  - `ws.rs`:
    - `reaction_added_decodes_string_payload`
    - `reaction_removed_takes_broadcast_channel`: the inner `channel_id` is `""` and `broadcast.channel_id` is `c9`, giving `channel_id == "c9"`.
    - `typing_decodes`: user, parent and channel are all set.
    - `post_deleted_with_zero_delete_at_still_decodes`: a frame copied from the probe in the Global Constraints decodes to `PostDeleted` with `delete_at == 0`. Task 2 handles the deletion itself.
  - `live.rs`, `#[ignore]` like the others:
    - `live_reactions_edit_delete`: as alice, create a post. React with `+1`; `GET` the post shows one reaction. Remove it; the post shows none. Patch it; `edit_at > 0`. Delete it; a `GET` returns an `Http` 404.
    - `live_typing_event`: open alice's WebSocket. Admin calls `publish_typing` in a channel alice belongs to. Within 10 s a `Typing` event arrives with admin's id.
- [ ] **Step 2: Run them to make sure they fail.** Run: `cargo test -p mm-api`. Expected: compile errors for the missing items.
- [ ] **Step 3: Implement.** The `+1` path encoding uses `url`'s path-segment encoding (the `url` crate is already a dependency). The existing DELETE helper decodes a JSON body; `remove_reaction` and `delete_post` both get JSON bodies on 11.4.
- [ ] **Step 4: Run the tests.** Run: `cargo test -p mm-api`, then `scripts/test-server.sh` and `cargo test -p mm-api --test live -- --ignored live_reactions live_typing`. Expected: all pass.
- [ ] **Step 5: Commit.** Message: "mm-api: reactions, post edit and delete, typing".

### Task 2: Reactions, typing, recent emoji and the delete fix in mm-core

**Files:**
- Create: `crates/mm-core/src/interactions.rs`, and `crates/mm-core/src/interactions/tests.rs` if it passes about 400 lines
- Modify: `crates/mm-core/src/store.rs` (new fields), `crates/mm-core/src/events.rs` (new arms delegate; `PostDeleted` fix; `Posted` clears typing), `crates/mm-core/src/lib.rs`, and `engine/session.rs` plus `engine/connection.rs` (store the three new config fields beside `crt_server`)

**Interfaces:**
- Consumes: Task 1's `Reaction`, `WsEvent::{ReactionAdded, ReactionRemoved, Typing}`, and the `ClientConfig` fields.
- Produces, on `Store`:
  - Fields:
    - `typing: TypingState`
    - `custom_emoji: Arc<Vec<CustomEmoji>>`
    - `recent_emoji: Vec<RecentEmoji>`
    - `edit_limit_secs: i64` (≤ 0 means none; parsed from `PostEditTimeLimit`, empty or invalid → −1)
    - `typing_enabled: bool` (anything but `"false"` → true)
    - `typing_interval: Duration` (parsed from milliseconds; empty, invalid or 0 → 5 s)
  - `fn apply_reaction(&mut self, r: &Reaction, added: bool) -> bool`: true when a loaded post changed.
  - `fn can_edit(&self, post: &Post, now_ms: i64) -> bool` and `fn can_delete(&self, post: &Post) -> bool`
  - `fn note_recent_emoji(&mut self, name: &str) -> Preference`: updates `recent_emoji` and returns the preference to save.
  - `fn quick_reactions(&self) -> Vec<String>`: the first 3 recent names, else the default set.
  - `fn apply_recent_emoji_pref(&mut self, prefs: &[Preference])`
- Produces, in `interactions.rs`:
  - `pub struct RecentEmoji { pub name: String, #[serde(rename = "usageCount")] pub usage_count: i64 }`
  - `pub struct TypingState`, with:
    - `fn apply(&mut self, channel, parent, user, now: Instant, ttl: Duration)`
    - `fn clear_user(&mut self, channel, parent, user)`
    - `fn prune(&mut self, now: Instant) -> bool`: true when something expired.
    - `fn next_expiry(&self) -> Option<Instant>`
    - `fn users(&self, channel, parent: Option<&str>) -> Vec<String>`: `None` means every parent in the channel. Sorted by first event.
- `events.rs` arms:
  - `ReactionAdded`/`ReactionRemoved` call `apply_reaction`.
  - `Typing` calls `typing.apply`, ignoring my own id.
  - `Posted` also calls `typing.clear_user` for the author in that channel and parent.
  - `PreferencesChanged` also calls `apply_recent_emoji_pref`.
  - `PostDeleted` sets `post.delete_at = post.delete_at.max(post.update_at).max(1)` before the existing `apply_post_deleted` and `upsert_post`.
  - Each new arm is a single call into `interactions.rs`, keeping `events.rs` ≤ 700 lines.

- [ ] **Step 1: Write the failing tests** (in `interactions`)
  - `reaction_add_is_idempotent`: adding the same (user, name) twice leaves 1 reaction.
  - `reaction_remove_missing_is_noop`: removing a pair that isn't there returns false, and the post is unchanged.
  - `reaction_for_unloaded_post_is_ignored`: returns false, and `posts` is unchanged.
  - `reaction_names_are_distinct`: `+1` and `thumbsup` from one user give 2 reactions.
  - `post_deleted_with_zero_delete_at_removes_post`: a loaded post receives a `PostDeleted` with `delete_at: 0`. It leaves `channel_posts` and `rich`.
  - `post_deleted_reply_unloaded_decrements_root_once`: the root has 3 replies and the reply isn't loaded. The delete event delivered twice gives `reply_count` 2. (This guards against the double count Plan 4a deferred; if it fails, fix `apply_post_deleted`'s guard to track counted deletes the way `counted_posts` tracks counted adds.)
  - `edit_event_replaces_metadata_and_marks_edited`: a stored post with one file receives an edit event with `edit_at: 7`, that file, and a new message. `rich` is rebuilt (the new text is present), the file is still in `metadata.files`, and `edit_at == 7`.
  - `can_edit_rules`:
    - another user's post → false;
    - a `system_join_channel` post → false;
    - a deleted post → false;
    - limit −1 → true;
    - limit 60 with the post 61 s old → false;
    - limit 60 with the post 59 s old → true.
  - `can_delete_own_only`
  - `recent_emoji_note_moves_to_front_and_caps_20`: `usageCount` increments; 25 distinct notes keep 20.
  - `recent_emoji_bad_pref_is_absent`: value `"not json"` → `quick_reactions() == ["+1","smile","white_check_mark"]`.
  - `typing_expires_on_prune`: an entry applied at t0 with a 5 s ttl survives `prune(t0+4s)` and is gone after `prune(t0+5s)`. `next_expiry == t0+5s`.
  - `typing_cleared_by_posted`: a `Posted` from that user in that channel with parent `""` clears them. A post in another thread doesn't.
  - `typing_users_inline_includes_threads`: `users(c, None)` includes a parent-`r1` entry; `users(c, Some(""))` doesn't.
  - `config_parsing_defaults`: empty strings give `edit_limit_secs == -1`, `typing_enabled == true` and `typing_interval == 5s`.
- [ ] **Step 2: Run them to make sure they fail.** Run: `cargo test -p mm-core interactions`. Expected: compile errors.
- [ ] **Step 3: Implement.** Reactions are stored in `post.metadata.reactions`, mutated in place in `Store::posts`. They don't affect `rich`, so the rich body isn't rebuilt.
- [ ] **Step 4: Run the tests.** Run: `cargo test -p mm-core`. Expected: all pass, including the existing suites.
- [ ] **Step 5: Commit.** Message: "Core: reactions, typing, recent emoji; deleted posts leave at once".

### Task 3: View model for reactions, edits, actions and typing

**Files:**
- Create: `crates/mm-core/src/view/interactions.rs` (builders and their tests)
- Modify: `crates/mm-core/src/view.rs` (new `PostItem` and `ViewModel` fields; `post_item` calls the builders), `crates/mm-core/src/view/threads.rs` (`ThreadPane.typing`)

**Interfaces:**
- Consumes: Task 2's `Store` methods and fields.
- Produces:
  - `pub struct ReactionChip { pub name: String, pub glyph: Option<String>, pub custom: Option<MediaKey>, pub count: usize, pub mine: bool, pub who: String }`. `glyph` is the unicode emoji. `custom` is set for a custom emoji. When both are `None`, the UI shows `:name:`. `who` is the hover text.
  - `PostItem` gains:
    - `reactions: Vec<ReactionChip>`;
    - `edited: bool`;
    - `can_edit: bool` and `can_delete: bool`;
    - `reply_count: i64` (the root's known reply count, for the delete prompt; 0 for replies).
  - `ViewModel` gains:
    - `typing: Option<String>` (the channel line);
    - `quick_reactions: Vec<String>`;
    - `custom_emoji: Arc<Vec<CustomEmoji>>`.
  - `ThreadPane` gains `typing: Option<String>`.
  - `pub fn typing_line(names: &[String]) -> Option<String>`, with the wording from the Global Constraints.
  - `pub fn reacted_by(names_you_first: &[String], emoji: &str) -> String`
  - `post_item` adds each custom reaction's `MediaKey::Emoji(id)` to the item's media keys, so chips load their images through the existing `LoadMedia` path.

- [ ] **Step 1: Write the failing tests** (in `view/interactions.rs`)
  - `chips_group_and_order_by_first_reaction`: smile at t=5, +1 at t=2 and smile at t=9 give chips `["+1", "smile"]` with counts `[1, 2]`.
  - `chip_mine_and_who`: me and alice on smile → `mine == true` and `who == "You and alice reacted with :smile:"`.
  - `reacted_by_caps_at_three_names`: 5 names → `"You, alice, bob and 2 others reacted with :tada:"`.
  - `chip_glyph_unicode_custom_or_text`:
    - `+1` gets a `glyph`;
    - a custom `parrot` in `metadata.emojis` gets `custom == Some(MediaKey::Emoji(id))`;
    - an unknown `zzz` gets neither.
  - `typing_line_wording`: 0 to 5 names give `None` and the four sentences.
  - `channel_typing_collapsed_vs_inline`: a parent-`r1` entry shows in the channel line only in Inline mode.
  - `pane_typing_only_open_root`
  - `edited_flag_and_actions`: my post with `edit_at > 0` → `edited` and both actions true. Another user's post → both actions false.
  - `custom_reaction_media_key_in_post_keys`
- [ ] **Step 2: Run them to make sure they fail.** Run: `cargo test -p mm-core view`. Expected: compile errors.
- [ ] **Step 3: Implement.** Display names for `who` and the typing line use the same label function as post authors. The typing builders read `store.typing.users(…)` and drop ids with no loaded user.
- [ ] **Step 4: Run the tests.** Run: `cargo test -p mm-core`. Expected: all pass, and `view.rs` ≤ 700 lines.
- [ ] **Step 5: Commit.** Message: "View: reaction chips, edited marker, post actions, typing lines".

### Task 4: Engine intents for reactions, editing, deleting and typing

**Files:**
- Create: `crates/mm-core/src/engine/intents.rs` (move `Intent`, its hand-written `Debug`, and `Output` here, re-exported from `engine`), `crates/mm-core/src/engine/interactions.rs`
- Modify: `crates/mm-core/src/engine.rs` (dispatch arms only), `crates/mm-core/src/engine/effects.rs` (`next_tick` includes `store.typing.next_expiry()`, and the tick prunes typing)
- Test: `crates/mm-core/tests/engine_interactions.rs` (uses `tests/support/harness.rs`)

**Interfaces:**
- Consumes: Tasks 1–3.
- Produces, in `Intent`:
  - `AddReaction { post_id: String, emoji: String }` and `RemoveReaction { post_id: String, emoji: String }`
  - `EditPost { post_id: String, text: String }`
  - `DeletePost(String)`
  - `Typing { channel_id: String, root_id: Option<String> }`
  - `LoadCustomEmoji`: a no-op after the first successful load.
- Produces, in `Output`:
  - `EditOk { post_id: String }`
  - `EditFailed { post_id: String, text: String, error: String }`. `text` is the attempted text, so the UI can keep it.
- Behaviour:
  - **Reactions:**
    - Apply the change locally, emit, then call REST. On error, revert and use the banners from the Global Constraints.
    - After a successful add, `note_recent_emoji` and `save_preferences`. A failed preference save only logs.
  - **Editing:** `patch_post`, then upsert the returned post and send `EditOk`. On error, send `EditFailed` with `describe(&error)`. An `Unauthorized` error still expires the session, as `rest_failed` does.
  - **Deleting:** `delete_post`, then mark the post deleted locally (the same path as the `PostDeleted` event) and emit. On error, show the banner.
  - **Typing:** skipped when `!typing_enabled`. Throttled per (channel, root) by `typing_interval`. Errors are logged.
  - **Tick:** `prune` and emit only when something expired.

- [ ] **Step 1: Write the failing tests** (`engine_interactions.rs`)
  - `add_reaction_shows_before_reply_and_once_after_echo`: the mounted `POST /reactions` is delayed 300 ms. The view shows count 1 before the request completes. A `reaction_added` echo frame, sent before the reply, leaves count 1, and after the reply it's still 1.
  - `remove_reaction_echo_never_negative`
  - `add_reaction_failure_reverts_and_banners`: a 500 gives count 0 and the banner `"Couldn't add the reaction"`.
  - `add_reaction_saves_recent_pref`: a `PUT …/preferences` body holds category `recent_emojis` with the name first.
  - `edit_ok_updates_body_and_marks_edited`
  - `edit_403_returns_failed_with_text`: `Output::EditFailed { text: "new", .. }`, and the post body is unchanged.
  - `delete_removes_post_and_closes_open_thread`: deleting the open pane's root closes the pane.
  - `typing_throttled_per_channel_and_root`: three `Typing` intents within 1 s for (c1, None) give one POST. One for (c1, Some(r1)) gives a second.
  - `typing_disabled_sends_nothing`: the config has `EnableUserTypingMessages: "false"`.
  - `typing_event_expires_via_tick`: a `typing` frame shows the line. With `tokio::time::pause()` and an advance of 5 s, the next view has `typing == None` and no other event is needed. If paused time doesn't fit the harness, use a config interval of `"300"` and real time.
  - `custom_emoji_loaded_once`: two `LoadCustomEmoji` intents make one `GET /emoji` request, and the view's `custom_emoji` has the mounted list.
- [ ] **Step 2: Run them to make sure they fail.** Run: `cargo test -p mm-core --test engine_interactions`. Expected: compile errors.
- [ ] **Step 3: Implement.** Move `Intent`/`Output` first, as a commit of its own with no behaviour change, then add the handlers.
- [ ] **Step 4: Run the tests.** Run `cargo test -p mm-core` three times, then `cargo clippy --workspace --all-targets -- -D warnings`. Expected: all pass, and `engine.rs` ≤ 700 lines.
- [ ] **Step 5: Commit.** Messages: "Engine: move Intent and Output to their own module", then "Engine: reactions, edit, delete and typing intents".

### Task 5: Desktop: reaction chips, hover actions and the emoji picker

**Files:**
- Create: `crates/mm-desktop/src/reactions_view.rs` (chips row and hover action bar), `crates/mm-desktop/src/emoji_picker.rs` (the picker state, its `view` and its pure helpers)
- Modify: `crates/mm-desktop/src/main_view.rs` (`post_row` uses the hover bar and chips in both lists), `crates/mm-desktop/src/thread_view.rs` (stack the picker over the pane), `crates/mm-desktop/src/app.rs` (messages and state)
- Test: `crates/mm-desktop/src/app/tests.rs`, and tests inside `emoji_picker.rs`

**Interfaces:**
- Consumes: Task 3's view fields and Task 4's intents.
- Produces:
  - `Message` variants:
    - `ReactionClicked { post_id: String, emoji: String, mine: bool }`, which sends `RemoveReaction` if `mine` and `AddReaction` otherwise;
    - `QuickReact { post_id: String, emoji: String }`;
    - `OpenPicker { post_id: String, in_pane: bool }`, which also sends `LoadCustomEmoji`;
    - `PickerQuery(String)`, `PickerTab(PickerTab)`, `PickerChose(String)` and `ClosePicker`.
  - In `emoji_picker.rs`:
    - `pub enum PickerTab { Recent, Group(emojis::Group), Custom }`
    - `pub struct Picker { post_id, in_pane, query, tab }`
    - `pub fn search(query: &str, custom: &[CustomEmoji], limit: usize) -> Vec<PickItem>`
    - `pub fn tab_items(tab, recent: &[String], custom: &[CustomEmoji]) -> Vec<PickItem>`
    - `pub enum PickItem { Unicode { name: String, glyph: &'static str }, Custom { name: String, id: String } }`
  - In `post_row`: a hover bar in both lists, chips under the body and the `(edited)` marker. Plan 4a's channel-only Reply button stays channel-only.
  - **Esc** closes the picker. Use the existing keyboard subscription if there is one; otherwise add `keyboard::on_key_press` for Escape only.

- [ ] **Step 1: Write the failing tests**
  - In `emoji_picker.rs`:
    - `search_matches_shortcode_substring`: `"thumb"` includes `+1`'s glyph via its `thumbsup` shortcode.
    - `search_caps_results`: `"a"` with limit 120 gives at most 120 items, unicode first.
    - `search_includes_custom_after_unicode`
    - `recent_tab_uses_names_in_order`
    - `custom_tab_lists_all_custom`
  - In `app/tests.rs` (message mapping, like Plan 4a's tests):
    - `reaction_chip_mine_sends_remove`
    - `reaction_chip_other_sends_add`
    - `open_picker_sends_load_custom_emoji_and_sets_state`
    - `picker_choose_adds_and_closes`
    - `escape_closes_picker`
- [ ] **Step 2: Run them to make sure they fail.** Run: `cargo test -p mm-desktop`. Expected: compile errors.
- [ ] **Step 3: Implement.**
  - A chip is a small button: glyph or image, then the count. It uses `button::primary` when `mine` and `button::secondary` otherwise, wrapped in an iced `tooltip` with `who`.
  - Custom images use the existing emoji image handles at 18 px.
  - The picker's custom tab and search results request their `MediaKey::Emoji` keys through the existing media path when shown.
  - `main_view.rs` must stay ≤ 800 lines: the bar and chips live in `reactions_view.rs`.
- [ ] **Step 4: Run the tests.** Run: `cargo test -p mm-desktop && cargo clippy --workspace --all-targets -- -D warnings && cargo build --release -p mm-desktop`. Expected: all pass.
- [ ] **Step 5: Commit.** Message: "Desktop: reaction chips, quick reactions and emoji picker".

### Task 6: Desktop: inline edit, delete confirmation and typing lines

**Files:**
- Create: `crates/mm-desktop/src/post_edit.rs` (the editor state, its key binding and the inline delete confirmation)
- Modify: `crates/mm-desktop/src/reactions_view.rs` (Edit and Delete in the hover bar), `crates/mm-desktop/src/main_view.rs` and `crates/mm-desktop/src/thread_view.rs` (render the editor or confirmation in place of the body or bar; the typing slot under each composer), `crates/mm-desktop/src/app.rs`
- Test: `crates/mm-desktop/src/app/tests.rs`, and tests inside `post_edit.rs`

**Interfaces:**
- Consumes: Task 3's `can_edit`, `can_delete`, `edited`, `reply_count`, `typing` and `ThreadPane.typing`; Task 4's `EditPost`, `DeletePost`, `Typing`, `EditOk` and `EditFailed`.
- Produces:
  - `Message` variants:
    - `EditClicked(String)`, `EditAction(text_editor::Action)`, `EditSave`, `EditCancel`;
    - `DeleteClicked(String)`, `DeleteConfirm`, `DeleteCancel`.
  - In `post_edit.rs`:
    - `pub struct Editing { pub post_id: String, pub content: text_editor::Content, pub original: String, pub error: Option<String>, pub saving: bool }`
    - `pub enum SaveOutcome { Unchanged, Empty, Send(String) }`
    - `pub fn save_outcome(original: &str, edited: &str) -> SaveOutcome`: compares trimmed-end text. `Empty` routes to the delete confirmation.
  - `DraftChanged` sends `Typing { channel_id, root_id: None }` when the new draft is non-empty. `ThreadDraftChanged` sends it with the pane's root. The engine throttles.
  - `EditOk` for the open editor closes it. `EditFailed` keeps it open with `error` and the returned text.

- [ ] **Step 1: Write the failing tests**
  - In `post_edit.rs`:
    - `save_outcome_unchanged_empty_send`: `"a"→"a "` is `Unchanged`, `"a"→"  "` is `Empty`, and `"a"→"b"` is `Send("b")`.
  - In `app/tests.rs`:
    - `edit_clicked_opens_editor_with_message`
    - `only_one_editor_open`: opening a second closes the first.
    - `edit_save_unchanged_closes_without_intent`
    - `edit_save_empty_opens_delete_confirm`
    - `edit_failed_keeps_text_and_shows_error`
    - `edit_ok_closes_editor`
    - `delete_confirm_sends_delete_post`
    - `draft_change_sends_typing_only_when_non_empty`
    - `thread_draft_change_sends_typing_with_root`
    - `delete_prompt_counts_replies`: the prompt text for `reply_count == 3` is `"Delete this message and its 3 replies?"`.
- [ ] **Step 2: Run them to make sure they fail.** Run: `cargo test -p mm-desktop`. Expected: compile errors.
- [ ] **Step 3: Implement.** The editor's key binding maps Enter without Shift to a custom save action and Esc to cancel, through `text_editor::key_binding`. The typing slot is a `container` of fixed height 16 holding the line text, or empty.
- [ ] **Step 4: Run the tests.** Run: `cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings && cargo fmt --all --check && cargo build --release -p mm-desktop`. Expected: all pass, `main_view.rs` ≤ 800 lines and `app.rs` ≤ 1,600.
- [ ] **Step 5: Commit.** Message: "Desktop: edit and delete your own messages; typing indicators".

### Task 7 (controller): Smoke test, baseline and testing.md

Not dispatched. The controller runs it after the final review.

- [ ] **Step 1: Smoke test the release build as alice**, with admin acting through the REST API:
  - **Reactions:**
    - add from a chip, a quick-react button and the picker (unicode, then custom);
    - remove;
    - check that admin's reaction appears live;
    - check the hover names;
    - check that the official app shows alice's recent emoji in its own quick reactions. This checks the preference format.
  - **Editing:**
    - edit with Enter, and edit a multi-line message with Shift+Enter;
    - Esc cancels;
    - `(edited)` appears live in the other client;
    - an edited post with an image keeps it.
  - **Deleting:**
    - delete your own post;
    - delete a reply in the open panel;
    - delete the open root, which closes the panel;
    - check that admin deleting a post removes it live. This is the probe's bug.
  - **Typing:**
    - admin typing shows in the channel and in the thread panel;
    - it clears when admin posts;
    - it expires after 5 s;
    - alice typing reaches admin's WebSocket, throttled to once per 5 s.
- [ ] **Step 2: Re-run `scripts/bench-vs-official.sh`** on both clients. Expect no regression against the Plan 4a rows.
- [ ] **Step 3: Record the results.** Add the smoke table and the re-run rows to `docs/dev/testing.md`, then make a signed commit.
