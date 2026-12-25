# Testing

## Unit and integration tests

`cargo test --workspace` runs everything that needs no server. The live tests in
`crates/mm-api/tests/live.rs` return early (and pass) unless `MM_LIVE_URL` is set.

## Live tests against Mattermost 11.4

`scripts/test-server.sh up` starts `mattermost/mattermost-preview:11.4.0` as the
container `mm-test` on port 8065 (first start can take a couple of minutes) and
seeds it through `mmctl --local`. Seeding is idempotent. `scripts/test-server.sh down`
removes the container.

```
scripts/test-server.sh up
MM_LIVE_URL=http://localhost:8065 cargo test -p mm-api --test live
```

Test-only credentials (local container only):

| User     | Password          | Notes                         |
|----------|-------------------|-------------------------------|
| admin    | `Admin-Passw0rd!` | system admin                  |
| alice    | `Alice-Passw0rd!` | regular user                  |
| mfauser  | `Mfa-Passw0rd!!`  | TOTP MFA active (secret not kept) |

Team: `test` (all three users are members). The container's local socket works,
so you can post without a session:
`docker exec mm-test mmctl --local post create test:town-square --message hi`.

### Findings against 11.4.0

- Login without an MFA token for an MFA-enrolled user returns 401 with error id
  `mfa.validate_token.authenticate.app_error`, which matches `MFA_REQUIRED_ERROR_ID`.
  Verified live (`live_mfa_error_id`); no constant change was needed.
- MFA enrolment requires `ServiceSettings.EnableMultifactorAuthentication=true`;
  the script sets it and activates TOTP via `/users/{id}/mfa/generate` + `PUT /users/{id}/mfa`.
- The preview image does not pre-create admin or team; local mode needed
  `MM_SERVICESETTINGS_ENABLELOCALMODE=true` (set by the script).
- No API mismatches were found: login, teams, channels, post creation and the
  WebSocket `posted` event all worked unchanged.

## TLS check

`crates/mm-api/tests/tls.rs` holds two `#[ignore]` tests that need an https
server in `MM_TLS_URL`. Each sends one unauthenticated request: `GET
api/v4/system/ping`, and a wss upgrade with a bogus token.

```
MM_TLS_URL=https://community.mattermost.com cargo test -p mm-api --test tls -- --ignored --nocapture
```

| Date | Server | `tls_rest_ping` | `tls_websocket_handshake_completes` |
|------|--------|-----------------|-------------------------------------|
| 2026-12-24 | https://community.mattermost.com | PASS | PASS: upgrade accepted (101) |

The wss test accepts either a completed upgrade or a 401 refusal, since both
need a finished TLS handshake. Mattermost does not refuse the upgrade for an
invalid token. Verified on the local 11.4.0 container: the upgrade returns 101,
no `hello` follows, and the server resets the socket a few seconds later. So a
revoked token surfaces on the WebSocket only as repeated drops, not as a 401.
The client still maps a 401 on the upgrade to `ApiError::Unauthorized`, which
the engine treats like a REST 401.

## Manual smoke results

Run 2026-12-24 by driving the release build with `xdotool` against the container
(Linux, X11, Cinnamon, gnome-keyring).

Note: `mmctl --local post create` is not supported in local mode. For the cut-off
test, first run `mmctl auth login http://localhost:8065 ...` inside the container,
then post with `docker exec mm-test mmctl post create ...` (the container's own
localhost still works while it is off the bridge network).

| Check | Result | Notes |
|-------|--------|-------|
| Log in as alice; see team and channels; read and send messages | PASS | Team "TE", Off-Topic and Town Square listed; system posts italic; sent message appeared |
| Post as admin (via REST); appears live | PASS | Arrived over the WebSocket within ~2 s |
| `docker network disconnect bridge mm-test`: status shows Reconnecting; post while cut off; reconnect: appears exactly once | PASS | Footer showed "Reconnecting (attempt 4)…"; the missed post appeared once after reconnect, then "Connected" |
| Restart app: login skipped | PASS | Session restored from keychain |
| Revoke alice's sessions, restart: expired notice | PASS | "Session expired, please sign in again"; keychain entry cleared. Known gap: the already-running app kept showing "Connected" after the revoke until restarted |
| Sign out: keychain entry gone | PASS | `secret-tool search --all service matters-most` → nothing |

## Plan 2 smoke results

2026-12-24, release build at b9066ad, alice against the 11.4 preview server, driven with xdotool.

| Check | Result | Notes |
|-------|--------|-------|
| Sidebar shows Favorites, Channels, Direct Messages in server order | PASS | Headers uppercase with chevrons; DM partner dots coloured from status (admin is DND, so red) |
| Admin mentions alice in an unopened channel: bold row, "1" pill, team badge | PASS | Town Square bold with 1; team badge 4 → 5 |
| Opening the channel clears both | PASS | Row normal; team badge back to the sum of the remaining mentions |
| Favourite a channel via the categories API (as the web UI does): moves live | PASS | Town Square moved into Favorites within ~2 s; restored afterwards |
| A new user (bob) starts a DM: appears with label, presence and pill | PASS | "bob" in Direct Messages with 1, team badge 6; dot turned green after the next presence poll |
| Collapsing a category persists across restart | PASS | Server category `collapsed: true`; still collapsed after relaunch |
| Collapsed category still shows open/unread channels | PASS (after fix 24e3790) | Initially FAILED: the view hid every row of a collapsed section. Rechecked: Channels collapsed with Town Square open keeps the row |
| Window unfocused: post in the open channel leaves it bold; focusing clears it | PASS | Checked with Channels expanded |
| Cut the server off (`docker network disconnect`), mention alice in unopened Off-Topic, reconnect: row bold with pill | PASS (after fix 9557159) | Off-Topic bold with 1, team badge 1, "Connected"; DM mentions no longer counted on the team badge (ruling R3) |
| Revoke alice's sessions while running: login screen, server prefilled | PASS | Expired notice 46 s after the revoke (three drops before Hello, then `users/me` → 401); server field prefilled. Fixes the Plan 1 known gap |

## Plan 3 smoke results

2026-12-24, release build at 47593f0, alice against the 11.4 preview server, driven with xdotool.

| Check | Result | Notes |
|-------|--------|-------|
| `post_rich.json` post: bold/italic/strike, highlighted Rust, `@alice`, `~Town Square`, 😄, `redsq` image, 64×48 file image, attachment with red bar, field and inert button | PASS | Own mention highlighted; custom emoji inline (the rest of that line wraps below it, known limitation) |
| Bare image link shows the image inline | PASS | 800×600 PNG shown at 400×300 with transparency. Clicking it to open the browser was not run (it would open a tab in the user's browser); the scheme check is unit-tested |
| `~town-square` click switches channel | PASS | Opened Town Square |
| Emoji-only message is jumbo | PASS | `:smile: :tada:` at 32 px |
| System header change is a grey line | PASS | |
| Consecutive posts by one user within 5 min are grouped | PASS | One author header over the seeded run |
| 1,000-post channel (`scripts/seed-posts.sh scroll-test 1000`): scroll to the top and back, drag the scrollbar | PASS | All pages loaded, no blank spacers after a scrollbar drag to mid-list; 3 s total CPU for the whole session |
| Light/dark: code legible | PASS (after fix 47593f0) | Initially string tokens were dark green on the dark code background; now mixed toward the text colour until contrast ≥ 4.5 (3.5 for comments) in both themes; the unit test asserts ≥ 3.0 |
| Post edited via the API re-renders live | PASS | "edited live :tada:" appeared within ~2 s |
| Sidebar carry-overs: long label cut, pill intact; team badge clear of initials | PASS (after fix 47593f0) | Initially the DM pill was crushed by a 21-char label and the team badge covered "TE"; rechecked with a 2-digit badge |

## Plan 3b smoke results

2026-12-24, release build at 5644f82, alice against the 11.4 preview server, driven with xdotool. Large images were served from a local `python3 -m http.server` and posted to Image Test as external markdown images.

| Check | Result | Notes |
|-------|--------|-------|
| 12000×9000 baseline JPEG loads | PASS | DCT-scaled decode; no full-size buffer |
| 12000×9000 progressive JPEG (108 MP) loads | PASS | Above the scaled-path threshold, so it takes the full decode under the 1.5 GiB coefficient ceiling. Process peak 770 MB during that one decode, back to ~131 MB afterwards (deferred `malloc_trim`) |
| 10000×10000 16-bit grayscale PNG loads | PASS | Streamed row by row |
| 80-image channel scrolled top/bottom/top | PASS | Flat 155.7 MB RSS / 113.6 MB PSS across passes (was 253 MB RSS and climbing before Plan 3b) |

Not yet run: the first-frame theme check under both OS schemes, and a throttled-link check of the 30 s idle timeout.

## Plan 4a smoke results

2026-12-24, release build at 37b0507, alice against the 11.4 test server (`CollapsedThreads: always_on`), driven with xdotool. Seeded threads:
- in Off-Topic, a root with 30 replies, every fifth mentioning @alice;
- in Image Test, a thread with images;
- in Scroll Test, a late reply to a post about 250 back.

| Check | Result | Notes |
|-------|--------|-------|
| Collapsed: replies hidden, root shows "N replies · participants" | PASS | The mention count shows on the summary and on the sidebar Threads entry |
| Opening a thread clears the summary and Threads badges | PASS | Window focused; the server's `unread_replies` drops to 0 |
| Reply from the pane; a live reply from admin appears in the pane and bumps the count | PASS | |
| Reply arriving while unfocused is not marked read until focus returns | PASS | Server `unread_replies` was 1 while unfocused, 0 after focus |
| Unfollow / Follow | PASS | The server's thread record goes away, then the thread is back in the inbox |
| Inline: replies in the channel with "Replying to @author: …" | PASS | |
| Inline under `always_on` uses full counts | PASS | Channels with unread replies turn bold; matches the server's `msg_count` |
| Choice survives a restart | PASS | `~/.config/matters-most/settings.json`, keyed `server|user id`, holds no secrets |
| Switching mode leaves the open channel read | PASS after fix 37b0507 | Before the fix, a reply seen in Collapsed left the open channel unread after switching to Inline |
| Threads entry and toggle caption | PASS | The caption reads "This app only" because the server forces CRT |

Not run: the account-scoped toggle under `default_on` (engine tests cover the preference write), and Collapsed mode on a server with CRT `disabled`.

## Plan 4b smoke results

2026-12-25, release builds at c549926 and 9210978, alice against the 11.4 test server, driven with xdotool. admin acted through REST; the official app was signed in as alice.

| Check | Result | Notes |
|-------|--------|-------|
| Chips: count, own reaction highlighted, tooltip names | PASS | |
| Clicking a chip toggles your reaction; a quick reaction adds one | PASS | |
| Picker: search focused, "heart" search, pick adds a chip and updates the quick set | PASS | |
| Opening and closing the picker keeps the list's scroll position | PASS after fix 9210978 | Before the fix, opening it jumped the list to the newest post |
| Edit your own post: Shift+Enter adds a line, Enter saves, "(edited)" shows | PASS | |
| Delete your own post or reply through the inline confirmation | PASS | The server returns 404 afterwards; the thread count drops from 2 to 1 |
| admin's edit arrives live with "(edited)"; reactions and images are kept | PASS | |
| admin's delete removes the post live | PASS | This was broken before Plan 4b: `post_deleted` carries `delete_at: 0` |
| admin typing: the line shows under the composer, clears when admin posts, expires after 5 s | PASS | In the channel, and in the thread pane in Collapsed mode (not shown in the channel there) |
| alice's typing reaches admin's WebSocket, throttled | PASS | 2 `typing` events in about 8 s of continuous typing |
| Recent emoji shared with the official app | PASS | After a reaction in the official app, alice's `recent_emojis` preference holds our two plus its `grinning` |

Picker names: of the 1,870 non-skin-tone emoji in the `emojis` crate, the server rejects every shortcode for 160 (mostly emoji from Unicode 12 and later, plus a few names that differ from Mattermost's). Picking one of those shows "Couldn't add the reaction". The fix is to ship Mattermost's own system-emoji name table.

## Plan 5 smoke results

2026-12-25, release builds at 34d3759 and d4f4061, alice against the 11.4 test server (`CollapsedThreads: always_on`, alice's user desktop level `mention`) on a Cinnamon X11 session. admin acted through REST; xdotool minimised or raised the window. Each notification was read off the session bus with `dbus-monitor "interface='org.freedesktop.Notifications'"`.

| Check | Result | Notes |
|-------|--------|-------|
| A plain post in an unopened channel is silent | PASS | |
| `@alice` in another channel notifies | PASS | "Town Square" / "@admin: smoke @alice hello" (Markdown stripped) |
| A DM notifies | PASS | "Direct Message" / "@admin: smoke dm" |
| The first DM from a brand-new partner notifies | PASS | The channel wasn't loaded; the membership was fetched first |
| A GM at channel level `default` notifies without a mention | PASS | The webapp's GM rule: `default` + user `mention` counts as `all` |
| A GM at channel level `mention`: plain is silent, `@alice` notifies | PASS | The server's `mentions` lists every GM member, so the key match decides |
| A muted channel: a mention is silent | PASS | `mark_unread: mention`, applied live from `channel_member_updated` |
| DND: a mention is silent; back online it notifies | PASS | Applied live from `status_change` |
| A reply in a followed thread notifies "Reply in Town Square" (channel level `all`) | PASS | |
| A reply in an unfollowed thread is silent | PASS after fix d4f4061 | The server omits `followers` when nobody follows; it was read as "unknown" and notified |
| Focused on the channel: a mention there is silent; minimised, it notifies | PASS | |
| Clicking raises the window and opens the channel and the thread | PASS | `ActionInvoked(id, "default")` emitted on the session bus; a real mouse click on the bubble wasn't tried |
| Hints: `default`/`Open` action, `category: im.received`, `sound-name: message-new-instant` | PASS | |
| Ten notifications: RSS and threads | PASS | 113,980 → 114,176 kB, 50 → 50 threads, unchanged 20 s later |

Not checked here: Windows and macOS (only the Linux target is installed, so their `cfg` branches weren't even type-checked), a Wayland session, and a desktop with no notification daemon (unit-tested: a show failure only logs a warning).

## Baseline: official desktop app vs matters-most

2026-12-24. matters-most at 5644f82 (release). Official Mattermost Desktop v6.3.2 (Electron 43), built from source and run isolated from the owner's own install: fake HOME and XDG folders, its own `--dataDir`, basic password store, autostart off (`~/dev/mm-baseline/run-baseline.sh`).

Both clients were signed in as alice on the 11.4 test server, in a 1024×768 window, and driven through identical input by `scripts/bench-vs-official.sh`.

Measurement method:
- Memory is the PSS summed over the whole process tree (every Electron process for the official app), taken at the end of each scenario.
- The peak is sampled once a second, so short decode spikes can fall between samples.
- CPU is user plus system time across the tree for the scenario.
- "Visually complete" is when the window first matches its settled frame.

| Scenario | matters-most | Official app | Ratio |
|----------|--------------|--------------|-------|
| Startup: window shown / visually complete | 0.13 s / 0.35 s | 0.45 s / 3.33 s | 9.5× faster to complete |
| Idle 2 min in Off-Topic: PSS, CPU | 72.7 MB, 0.0 s | 534.5 MB (peak 605), 0.7 s | 7.4× less memory |
| Scroll Test, 1,000 posts (750 wheel ticks up, 750 down): PSS, CPU | 80.4 MB, 3.6 s | 598.3 MB (peak 1,032), 38.2 s | 7.4× less memory, 10.6× less CPU |
| Image Test, 80 images (top/bottom/top): PSS, CPU | 109.5 MB (peak 114, sampled), 2.3 s | 585.7 MB (peak 696), 14.6 s | 5.3× less memory, 6.3× less CPU |
| Switch through 5 channels: PSS, CPU | 141.5 MB, 0.2 s | 669.0 MB, 1.2 s | 4.7× less memory |

Notes:
- **Image Test workloads differ.** The official app showed broken-image boxes for the three huge external test images (12000×9000 JPEG, 108 MP progressive JPEG, 10000×10000 PNG). Those are served from `127.0.0.1:8099` on the host, which the server container can't reach to fetch image metadata. matters-most fetched and decoded all three, so it did strictly more work in that scenario.
- **The decode spike is missed by the sampler.** The 108 MP progressive decode briefly took matters-most to about 770 MB earlier (see Plan 3b smoke); the 1 s sampler didn't catch it.
- **RSS summed over Electron's processes double-counts shared pages** (1.6–1.7 GB). PSS is the fair comparison.

### Re-run after Plan 4a (threads)

Release build 37b0507, in Collapsed mode, the same as the official app on this server. A new scenario was added: open the 34-reply thread in Off-Topic, scroll it up 40 wheel rounds and down 40, then close it.

| Scenario | matters-most | Official app | Ratio |
|----------|--------------|--------------|-------|
| Startup: window shown / visually complete | 0.13 s / 0.17 s | 0.45 s / 3.33 s | 19.6× faster to complete |
| Idle 2 min: PSS, CPU | 71.5 MB, 0.0 s | 514.1 MB, 0.6 s | 7.2× less memory |
| Scroll Test (1,000 posts): PSS, CPU | 81.1 MB, 3.7 s | 574.0 MB (peak 1,017), 39.4 s | 7.1× less memory, 10.6× less CPU |
| Image Test (80 images): PSS, CPU | 107.7 MB (peak 121.7), 2.4 s | 568.9 MB (peak 767), 15.2 s | 5.3× less memory, 6.3× less CPU |
| Switch through 5 channels: PSS, CPU | 145.1 MB, 0.2 s | 650.7 MB, 1.4 s | 4.5× less memory |
| Open, scroll and close a 34-reply thread: PSS, CPU | 147.5 MB, 0.1 s | 645.4 MB, 0.9 s | 4.4× less memory, 9× less CPU |

Threads added about 2 MB at the end of the run: 145.1 MB before the thread scenario, 147.5 MB after. The other rows are within run-to-run noise of the earlier baseline.

### Re-run after Plan 4b (interactions), matters-most only

Release build 9210978, Collapsed mode, same scenarios. The official app was not re-run; compare with its Plan 4a numbers above.

| Scenario | matters-most after 4b | matters-most after 4a |
|----------|-----------------------|-----------------------|
| Startup: window shown / visually complete | 0.12 s / 0.35 s | 0.13 s / 0.17 s |
| Idle 2 min: PSS, CPU | 77.4 MB, 0.0 s | 71.5 MB, 0.0 s |
| Scroll Test (1,000 posts): PSS, CPU | 85.3 MB, 4.1 s | 81.1 MB, 3.7 s |
| Image Test (80 images): PSS, CPU | 110.5 MB (peak 119.0), 1.6 s | 107.7 MB (peak 121.7), 2.4 s |
| Switch through 5 channels: PSS, CPU | 157.9 MB, 0.4 s | 145.1 MB, 0.2 s |
| Open, scroll and close a 34-reply thread: PSS, CPU | 157.9 MB, 0.1 s | 147.5 MB, 0.1 s |

Reactions, edit, delete and typing added about 4–13 MB, depending on the scenario. Some of that comes from the emoji picker's glyph data and from more posts on the test server since the 4a run. Against the official app's 4a numbers, matters-most still uses 4.1× (channel switch) to 6.6× (idle) less memory.

## RSS baseline

Our own RSS over time, per build (`ps -o rss= -p <pid>`). There is no fixed cap: the
yardstick is the official desktop app measured through the same scenarios (see the
spec's revised "Not slow and not heavy" anti-goal).

| Date | Build | RSS (KB) |
|------|-------|----------|
| 2026-12-24 | release, 24b3d09 + live tests | 82,544 (Off-Topic open, 129 s idle) |
| 2026-12-24 | release, login screen only | 78,468 |
| 2026-12-24 | release, b9066ad (Plan 2 sidebar) | 91,238 (Town Square open, 30 s idle; PSS 48.5 MB) |
| 2026-12-24 | release, 47593f0 (Plan 3 rich messages) | 122,408 (1,000-post Scroll Test fully scrolled, code blocks only, no images; PSS 80.8 MB) |
| 2026-12-24 | release, fb4a2eb (Plan 3 fix wave) | 253,192 (Image Test: 80 file images + 40 rich posts, scrolled up/down/up; PSS 211.8 MB; peak 298,096). With `MALLOC_ARENA_MAX=1`: 195,068, PSS 153.6 MB, flat across passes. ~75 MB is the 48 MiB decoded cache plus its GPU texture copies, the rest of the default-allocator figure is glibc arena growth from decode threads |
| 2026-12-24 | release, 5644f82 (Plan 3b: frugal decode, stale sweep, scale-aware boxes, `M_ARENA_MAX=2`, deferred trim) | 155,672 (same Image Test scenario, now also holding the three large images; PSS 113.6 MB; flat across passes; peak 770,300 during the 108 MP progressive decode) |
