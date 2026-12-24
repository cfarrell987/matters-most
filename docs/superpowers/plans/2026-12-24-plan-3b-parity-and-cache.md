# Plan 3b: Image Parity, Stale-Media Cache and Outstanding Fixes

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Before Plan 3's PR:
- Load images of any size the official app shows, decoding them frugally.
- Evict media that has gone stale.
- Close every outstanding review finding.

**Architecture:** decoding moves into `mm-core/src/media/decode.rs`, with three paths:
- **PNG:** non-interlaced PNG streams row by row into an area-averaged output.
- **JPEG:** decoded at a reduced DCT scale.
- **Everything else:** a limited full decode followed by an integer thumbnail.

`MediaCache` records when each image was last used. The engine sweeps stale entries on a 30 s timer, and the app re-touches what is on screen on the same cadence, so a visible image is never stale. On glibc, freed memory is handed back to the OS after sweeps.

**Tech Stack:** as Plan 3, plus `jpeg-decoder` 0.3 and `png` 0.17 (both already in the tree via `image`; now direct dependencies of mm-core) and `libc` 0.2 (glibc allocator calls only, behind `cfg`).

**Spec:** docs/superpowers/specs/2026-12-24-native-mattermost-client-design.md. Read the revised "Not slow and not heavy" anti-goal, the new parity anti-goal, and "Media caching" under "Left to the builder". Plan 3, docs/superpowers/plans/2026-12-24-plan-3-rich-messages.md, is the base this builds on.

## Global Constraints

- **Parity before thrift:** an image the official app would show must load. Refuse only beyond the explicit caps below, and show the existing failed placeholder when you do.
- **Image caps:**
  - At most 16384 × 16384 = 268,435,456 source pixels on every path, checked from the header before any pixel decode.
  - Full-decode fallback allocation limit: 512 MiB.
  - External download cap (`MAX_MEDIA_BYTES`): 64 MiB.
  - At most 5 redirects (unchanged).
- **Decode memory:**
  - Streaming paths hold the output buffer plus O(width) row state.
  - No f32 intermediate image on any path (`imageops::resize` is gone).
- **Concurrency:**
  - 4 fetches and 1 decode at once.
  - A task keeps its fetch permit until it holds the decode permit, so bytes waiting to decode are at most 4 × 64 MiB.
- **Staleness:**
  - A `Ready` entry unused for longer than `stale_after` is evicted by a sweep every 30 s.
  - `stale_after` = budget ÷ ingest rate, clamped to [2 min, 15 min]. The ingest rate is an exponentially weighted moving average of decoded bytes per second; with no ingest yet, use 15 min.
  - The budget (48 MiB) stays as the ceiling.
  - Visible posts' media are re-touched every 30 s.
- **Disk cache:** not in this plan. It belongs to milestone 5 (SQLite cache) and will reuse the same staleness rule.
- `engine.rs` stays ≤ 800 lines; Task 4 brings it under 700.
- mm-api and mm-core have no iced dependency. `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --all --check` are clean.
- External fetches never carry the bearer token. No web views.
- Commits are signed: `SSH_AUTH_SOCK=/run/user/1000/matters-most-ssh.sock git commit …`. Never disable signing. Message trailer: `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Test credentials live only in `scripts/test-server.sh`. Never print or log passwords or tokens.

## Review Focus

1. An image on screen for longer than `stale_after` must not disappear: the app's 30 s re-touch keeps it fresh. Test it in Task 2.
2. A hostile header (e.g. 60000 × 60000, or a PNG claiming huge rows) is rejected from the header before decode work starts, so there is no CPU or memory bomb. Test it in Task 1.
3. PNG colour types (gray, gray+alpha, palette, RGB, RGBA, 16-bit) give the same colours through the streaming path as through `image`'s full decode. Test it in Task 1.
4. Logout during a long decode must not leak the result into the next session, and must not hold the next session's first decode for long. Test it in Task 4.
5. Mention and channel-link boundaries match the webapp: the character before is judged in the original message text. Test it in Task 3.

---

### Task 1: Frugal decode for any image size

**Files:**
- Create: `crates/mm-core/src/media/decode.rs`. `media.rs` becomes `media.rs` plus `media/decode.rs`; keep `pub use decode::decode`.
- Modify: `crates/mm-core/src/media.rs`, `crates/mm-core/src/engine/media.rs`, `crates/mm-api/src/media.rs` (`MAX_MEDIA_BYTES` = 64 MiB), `crates/mm-core/Cargo.toml`, root `Cargo.toml`.

**Interfaces:**
- Unchanged: `pub fn decode(bytes: &[u8], max_w: u32, max_h: u32) -> Result<Image, String>`.
- New: `pub(crate) struct DecodeLimits { max_pixels: u64, fallback_alloc: u64 }` with `DecodeLimits::DEFAULT` (268_435_456 px, 512 MiB).
- New: `pub(crate) fn decode_with(bytes, max_w, max_h, limits: DecodeLimits) -> Result<Image, String>`. `decode` calls it with `DEFAULT`; tests pass smaller limits to prove which path ran.
- `engine/media.rs`: a testable helper `async fn fetch_then_decode<F, D>(fetches: &Semaphore, decodes: &Semaphore, fetch: F, decode: D)` that holds the fetch permit until the decode permit is acquired. `load` uses it.

**Paths, chosen from the format:**
- **PNG, not interlaced:**
  - Decode with `png::Decoder`, transformations `EXPAND | STRIP_16`.
  - Feed rows with `next_row` into an area-averaging accumulator. Output size is the same fit-into-box math as today, and there is no upscale.
  - Convert gray, gray+alpha, RGB and RGBA to RGBA per row.
- **JPEG:**
  - `jpeg_decoder::Decoder::read_info`, then check the pixel cap.
  - `scale(max_w, max_h)`, which picks the smallest DCT scale ≥ the box. Decode, then area-average into the box.
  - Handle L8, RGB24 and CMYK32 pixel formats (CMYK → RGB the same way `image` does).
- **Fallback** (interlaced PNG, GIF first frame, WebP, anything else):
  - `ImageReader` with `Limits { max_image_width/height: 16384, max_alloc: fallback_alloc }`.
  - Then `imageops::thumbnail` (integer) when larger than the box, else `into_rgba8`.
- Reject from the header when `width × height > max_pixels`, on every path.

- [ ] **Step 1: Write failing tests** in `media/decode.rs` `#[cfg(test)]` (generate images in-test with `image`/`png` encoders):
  - `png_streams_without_full_buffer`: a 1000×1000 RGBA PNG through `decode_with(.., 800, 600, DecodeLimits { max_pixels: DEFAULT, fallback_alloc: 1 MiB })` is `Ok`, 600×600 (fitting a square into 800×600), colour preserved.
  - `jpeg_decodes_at_reduced_scale`: a 4000×3000 JPEG with `fallback_alloc: 1 MiB` is `Ok` and 800×600.
  - `interlaced_png_uses_fallback`: an Adam7 1000×1000 PNG is `Ok` with the default limits and `Err` with `fallback_alloc: 1 MiB`.
  - `pixel_cap_rejects_from_header`: a PNG and a JPEG header claiming 60000×60000 return `Err` in < 100 ms with no body decode. Hand-craft the IHDR / SOF0; the body can be truncated.
  - `png_colour_types_match_full_decode`: gray, gray+alpha, palette (with tRNS), RGB, RGBA and 16-bit RGBA at 40×30, each downscaled into 20×15 and unscaled into 64×64. RGBA must match `image`'s full decode followed by `thumbnail` (downscaled) or `into_rgba8` (unscaled), exactly or within ±1 per channel for the averaged case.
  - `small_images_are_not_upscaled`: existing behaviour kept.
  - Keep `decode_rejects_over_alloc_limit`, adapted to the fallback path (an interlaced PNG or WebP whose decoded size exceeds `fallback_alloc`).
  - In `engine/media.rs`: `fetch_permit_held_until_decode_starts`. With 2 fetch permits and 1 decode permit, while one decode runs no third fetch may start: counting `fetches.available_permits()` is enough.
- [ ] **Step 2:** Run `cargo test -p mm-core media::` and expect the new tests to fail.
- [ ] **Step 3: Implement** the three paths, `DecodeLimits`, and `fetch_then_decode`. Delete the `imageops::resize` path. Update `MAX_ALLOC`'s doc comment, or replace the constant with `DecodeLimits`.
- [ ] **Step 4:** Run `cargo test --workspace`, clippy and fmt. Also run the live suite: `MM_LIVE_URL=http://localhost:8065 cargo test -p mm-api --test live -- --ignored`.
- [ ] **Step 5:** Commit: "Media: decode any image size frugally; hold fetch permit until decode".

### Task 2: Stale-media eviction and returning memory

**Files:** `crates/mm-core/src/media.rs`, `crates/mm-core/src/engine/media.rs`, the engine run loop (`engine.rs`: keep the net change ≤ +3 lines and put the logic in `engine/media.rs`), `crates/mm-core/src/heap.rs` (new), `crates/mm-desktop/src/app.rs`, `crates/mm-desktop/src/main.rs`, Cargo files (`libc` 0.2, linux-gnu target only).

**Interfaces:**
- `MediaCache`:
  - `wanted(&mut self, keys, now: Instant)`, `finish(&mut self, key, result, now: Instant)` and `touch(&mut self, key, now: Instant)`. They take the clock; add the parameter to all call sites.
  - `pub fn stale_after(&self) -> Duration`.
  - `pub fn sweep(&mut self, now: Instant) -> usize`, returning the number of entries evicted. It removes `Ready` entries whose last use is older than `stale_after()`, and leaves `Loading` and `Failed` alone.
- `heap.rs`: `pub fn trim()`. On `cfg(all(target_os = "linux", target_env = "gnu"))` it calls `libc::malloc_trim(0)`; elsewhere it does nothing. Call it after a sweep that evicted something and after `Media::reset`.
- `mm-desktop` `main.rs`: on linux-gnu, call `libc::mallopt(libc::M_ARENA_MAX, 2)` before anything else, with a comment saying why: decode threads otherwise grow extra arenas that are never returned. The controller measures 2 against the default and may tune it.
- Engine: a 30 s `tokio::time::interval` in the run loop calls `Media::sweep(Instant::now())`, and emits the view if anything was evicted.
- App: a 30 s `iced::time::every` subscription, only while logged in, sends `Intent::LoadMedia` with the `Ready` keys of currently visible posts (`self.visible`). It sends nothing when there are none.

- [ ] **Step 1: Write failing tests** (unit tests in `media.rs`; engine test uses `#[tokio::test(start_paused = true)]`):
  - `stale_after_clamps`: 15 min with no ingest; 2 min after a burst of budget-sized ingest within seconds; otherwise budget ÷ rate in between.
  - `sweep_evicts_only_stale_ready`: Ready entries a (used at t0) and b (touched at t0 + 14 min), plus a Loading and a Failed entry. At t0 + 16 min with `stale_after` = 15 min, only a is gone and `used` drops by a's bytes.
  - `touch_keeps_entry_fresh` (Review Focus 1, cache side).
  - `visible_media_retouched_on_tick` (app): two visible posts, one with a Ready key and one Loading. The tick sends `LoadMedia` with only the Ready key. Nothing is sent when no post is visible.
  - `engine_sweeps_on_interval` (tests/engine.rs): load media, advance paused time 16 min without touching, and the key is gone from the next view. With a touch every 30 s it stays (Review Focus 1, engine side).
- [ ] **Step 2:** Run the tests and expect them to fail.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the full suite (engine suite 3× in a row), clippy and fmt.
- [ ] **Step 5:** Commit: "Media: evict stale images, return freed memory to the OS".

### Task 3: Markdown and rich-post parity fixes

**Files:** `crates/mm-core/src/markdown.rs`, `crates/mm-core/src/markdown/tests.rs`, `crates/mm-core/src/rich.rs`, `crates/mm-desktop/src/rich_view.rs` and its tests.

The behaviour reference is the webapp's text formatting: mentions and channel links are recognised in the original message text.
- **Boundaries:** a mention or `~channel` starts only at the start of the text or after a character that is not alphanumeric, `_`, `.` or `-`. Judge that character in the *original* text: use pulldown-cmark's `into_offset_iter` source offsets instead of the per-segment `prev`. So `foo**@bob**` is a mention (the char before is `*`), `foo@bob` is not, and `é@bob` is not.
- Unicode punctuation counts as a boundary (`…@bob`, `«@bob»`).
- **Mentions are case-insensitive:** `@Alice` highlights for user `alice` (`ParseContext` compares lowercase), and the desktop's own-mention check is case-insensitive too.
- Linkified spans of any scheme (`ftp://x/:smile:`, `mailto:`) are opaque: no emoji or mention scanning inside them. A non-allowed scheme still renders as plain text.
- Inline HTML inside a link stays part of the link text; the link is not split.
- Markdown images inside attachment `text`, `pretext` and `fields` produce `ImageRef`s and media keys, and render like post images.
- 3-digit hex colours expand (`#f00` → `#ff0000`) in `normalise_color`. The desktop attachment bar uses the normalised value.
- Attachment `title_link` is filtered with `allowed_link` at ingest: defence in depth, and the view check stays.
- Avoid cloning the link per flush (share it or move it).

- [ ] **Step 1: Write failing tests:**
  - `mention_boundary_uses_source_text`: the cases above, plus `**@bob**` at the start and `(@bob)`.
  - `mentions_case_insensitive`.
  - `unicode_punctuation_is_boundary`.
  - `non_http_link_spans_are_opaque`.
  - `html_inside_link_keeps_link`.
  - `multibyte_text_scans_cleanly`: mixed CJK, emoji and combining marks around mentions and emoji shortcodes, with no panics and correct spans.
  - `attachment_markdown_images_have_media`.
  - `three_digit_hex_expands`.
  - `title_link_filtered_at_ingest`.
  - Extend the `all_text` test helper to walk lists and tables.
- [ ] **Step 2:** Run the tests and expect them to fail.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the full suite, clippy and fmt.
- [ ] **Step 5:** Commit: "Markdown: webapp-parity mention boundaries and attachment fixes".

### Task 4: Engine robustness, split and test hygiene

**Files:** `crates/mm-core/src/engine.rs` plus a new `crates/mm-core/src/engine/session.rs` (or another coherent split of your choice), `crates/mm-core/src/engine/media.rs`, `crates/mm-core/src/engine/connection.rs`, `crates/mm-core/src/view.rs`, `crates/mm-core/tests/engine.rs`, `crates/mm-api/tests/live.rs`, `scripts/seed-posts.sh`.

- **Split:** move a coherent part of `engine.rs` (e.g. login, logout, reset and session restore) into a submodule, bringing `engine.rs` under 700 lines. No behaviour change.
- **Panic guard:** a spawned media task that panics or is dropped still reports `Err`, through a drop guard. Today the key stays `Loading` forever.
- **Generation check:** the session generation is shared as an `Arc<AtomicU64>`. A task checks it after the fetch and before acquiring the decode permit, and gives up if stale. An earlier session's queued work then never decodes and never delays the new session (Review Focus 4).
- An image whose decoded size exceeds the whole budget is kept, as the most recent entry, instead of being evicted on insert and fetched again on every show.
- `build_view` reuses the media snapshot `Arc` instead of allocating `Arc::default()` each call.
- **First Hello:** after initial load, the first Hello no longer depends on a 5 s window. It always re-fetches the current team's channel members (unread and mention counts, one request) and skips only the full `sync_team`. That closes the missed-unread window. Update the stale `catch_up` doc comment.
- **Tests made deterministic:** `logout_drops_late_media_results` uses a wiremock delay plus an explicit ordering (no sleeps racing). Add `external_media_through_engine` (an External key goes through the engine to Ready) and `animated_gif_first_frame` (decode test).
- **Live tests:** log delete errors (`tracing`/`eprintln!`) instead of swallowing them, and make custom emoji names unique with a random suffix.
- **`scripts/seed-posts.sh`:**
  - Do not pass the password in argv: hand it to curl via `--data @-` / stdin or a mode-600 temp file.
  - Run under `set -euo pipefail`.
  - Fail loudly when the python PNG generator fails.

- [ ] **Step 1: Write failing tests:**
  - `panicking_fetch_task_reports_failure`: inject through a test seam on `load`.
  - `stale_generation_skips_decode`.
  - `oversized_image_stays_cached`.
  - `first_hello_refetches_members_not_team`: request counts against wiremock.
  - The two new media tests listed above.
- [ ] **Step 2:** Run the tests and expect them to fail.
- [ ] **Step 3:** Implement and split.
- [ ] **Step 4:** Run the full suite (engine suite 3× in a row) and the live suite against http://localhost:8065. Run `scripts/seed-posts.sh off-topic 1 --images 1` once. Run `wc -l crates/mm-core/src/engine.rs`, which must be < 700.
- [ ] **Step 5:** Commit: "Engine: split session code, media task guards, first-Hello unreads".

### Task 5: Desktop fixes

**Files:** `crates/mm-desktop/src/app.rs`, `main.rs`, `main_view.rs`, `rich_view.rs` (+ tests), `virtual_list.rs`.

- **Link opening:** `App` holds `open_url: fn(&str) -> std::io::Result<()>`, which is `opener::open_browser` in production and a recorder in tests.
  - A failure logs `tracing::warn!`.
  - `unsafe_link_click_is_ignored` asserts that the recorder was not called.
  - Add `safe_link_click_opens` to cover the positive case.
- **First-frame theme flash:** until the first `SystemTheme` arrives, follow the OS. Read it synchronously at startup if iced 0.14 offers that; otherwise return the dark/light theme iced itself defaults to for the system. The window must not paint the wrong theme first. Note in the report which route you took.
- **Height invalidation:** drop the stored height of a post when the post's content changes (its `RichPost` `Arc` changes), when any of its media keys changes state, and when the list width changes (clear all). This fixes scroll jumps after edits, image loads and resizes.
- **Fewer per-view allocations:** spacer runs carry index ranges instead of `Vec<String>` of ids; avoid id clones in `view()`.
- `contrast` → `pub(crate)`. Tests use `TokenClass::String` qualified instead of `use TokenClass::*`.
- `post_body` smoke test: assert the element tree builds for every block kind (heading, list, table, quote, code, attachments with images, files).

- [ ] **Step 1: Write failing tests:**
  - The link tests above.
  - `height_dropped_on_edit`.
  - `height_dropped_when_media_changes`.
  - `heights_cleared_on_width_change`.
  - `spacer_runs_use_ranges`: adapt the `plan_ranges` tests.
- [ ] **Step 2:** Run the tests and expect them to fail.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the full suite, clippy, fmt and `cargo build --release -p mm-desktop`. Do not launch the GUI.
- [ ] **Step 5:** Commit: "Desktop: link opener seam, theme at first frame, height invalidation".

### Task 6 (controller): Baseline and measurements

- The official Mattermost Desktop v6.3.2, built from source at `/home/caleb/dev/mm-baseline/desktop`, runs via `/home/caleb/dev/mm-baseline/run-baseline.sh`. It is isolated from the owner's Flatpak: fake HOME and XDG folders, its own `--dataDir`, a basic password store, and autostart off.
- **Scenarios, identical for both clients** (alice, same window size):
  1. Idle 2 min in Off-Topic.
  2. Scroll Test (1,000 posts) to the top and back.
  3. Image Test (80 images) top, bottom, top.
  4. Switch through 5 channels.
- **Measure:**
  - Total PSS and RSS of the whole process tree (Electron: every process).
  - CPU seconds used during each scenario.
  - Startup to first rendered channel.
- Record a comparison table in `docs/dev/testing.md`, replacing the old ~150 MB framing.
- Also do the visual smoke for Tasks 1–5:
  - a large external image loads;
  - an image left visible for more than 2 min stays;
  - no theme flash;
  - no scroll jump after an edit.
- Commit.
