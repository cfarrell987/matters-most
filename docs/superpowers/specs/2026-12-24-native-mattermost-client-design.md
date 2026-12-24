# Native Mattermost Client in Rust — Design

Date: 2026-12-24
Status: Ready for approval

## Intent

A native desktop Mattermost client, written in Rust, for Linux, Windows and macOS. It connects to any standard Mattermost server and replaces the official Electron desktop app (and the React webapp it wraps) for everyday chat.

**Why:** the official client is an Electron app. It is heavy on memory, slow, and the owner dislikes Electron intensely. The goal is a client that feels instant and uses a fraction of the memory.

**Success:** the owner uses this client every day against their own server instead of the official app, and its memory footprint is a fraction of the official app's.

## Goals (v1)

- Sign in to one server with username/password (including MFA code if the server requires it) or a personal access token.
- Persist the session across restarts; token stored in the OS keychain.
- Sidebar: teams switcher, channels grouped by the server's **sidebar categories** (Favorites, Channels, Direct Messages, and the user's custom categories, in their saved order — the same sidebar the webapp shows), unread and mention badges. Editing categories is out of scope for v1. *(Builder's call: matches what the owner sees daily.)*
- Core non-Markdown post types render in v1: system messages (join/leave/header change etc.) as compact grey lines; bot/webhook message attachments (colour bar, title, text, fields; buttons and menus shown but inert); non-image files as a name/size placeholder. Permalink and website link previews come later. *(Builder's call.)*
- Channel view: message list with infinite scroll back into history; compose and send.
- Message rendering: Mattermost-flavoured Markdown (bold/italic/strike, links, inline code, fenced code blocks with syntax highlighting, lists, blockquotes, tables, headings), `@mentions`, `~channel` links, emoji (shortcodes and unicode, plus custom server emoji), inline image previews for image attachments and image links.
- Threads: open a thread in a side panel, read and reply.
- **Collapsed Reply Threads (CRT), both modes.** The owner uses CRT on, but both modes must work and be switchable from inside the app.
  - CRT on: replies stay out of the channel view (root posts show a reply count and participants); a "Threads" view lists followed threads with their own unread and mention counts; follow/unfollow a thread; thread WebSocket events are handled.
  - CRT off: replies appear inline in the channel, and normal channel unread rules apply.
  - **The user decides, whatever the server's admin setting.** The toggle is always shown. How replies are displayed is a client-side choice: the posts API can be asked for collapsed or inline posts, and channel membership carries both counts (`msg_count`/`mention_count` and the `_root` variants), so either mode can be built from the same data. *(Revised 2026-12-24: the earlier text hid the toggle when the admin forced CRT on or off.)*
    - Server CRT `default_on` / `default_off`: the toggle also writes the user's server-side preference (the same `display_settings` / `collapsed_reply_threads` preference the webapp uses), so the official clients follow.
    - Server CRT `always_on` / `disabled`: the server won't take the preference, so the choice is stored locally in this app only. The first run starts in the mode the server would show.
    - Inline mode under `always_on`: channel unreads use the full counts, not the `_root` ones; the server's thread follow state is left untouched.
    - Collapsed mode under `disabled`: reply counts and the thread panel work from post data. The followed-threads inbox depends on the server's threads API, and is hidden if the server refuses it.
  - Switching modes rebuilds the derived unread state and reloads the open channel; no restart.
  - Build order: CRT on first, since it's the owner's daily mode, then CRT off. Keep both behind one interface in `mm-core` from the start so the second mode isn't a retrofit.
- Reactions: show, add and remove.
- Edit and delete your own messages.
- Live updates through the WebSocket: new/edited/deleted posts, reactions, typing indicators, channel unread changes, reconnect with catch-up.
- Native desktop notifications for mentions and DMs, honouring the user's server-side notification preferences where practical.
- Local SQLite cache so the app opens instantly to the last state, then syncs.

## Non-goals (v1, possibly later, roughly in this order)

Search; file upload and download beyond inline image preview; multiple servers; creating/managing DMs, GMs and channels; profile and settings screens; custom statuses; slash commands; message drafts sync; SSO/OAuth/SAML login; admin console.

## Anti-goals

- **No web view of any kind** (no Electron, Tauri, WebView2, WKWebView). If it embeds a browser engine, it has failed, however well it works.
- **Not slow and not heavy.** Memory and CPU are judged against a measured baseline: the official desktop app (same version as the owner's, built from source with its own data directory so the owner's install is untouched), driven through the same scenarios against the same test server. There is no hard memory cap; every scenario should use as little as is reasonably possible and a fraction of the baseline. Channel switching and scrolling must feel instant (target: switching to a cached channel renders in a single frame-ish, < 50 ms). *(Revised 2026-12-24: replaces the earlier ~150 MB target.)*
- **Not less capable than the official app where both render the same thing.** Feature parity wins over a memory saving: an image the official app shows (including very large ones) must load here too, decoded as frugally as possible rather than refused.
- No running webapp plugins. Plugin UI (Calls, Boards, Playbooks, etc.) is out of scope permanently, because those plugins inject JavaScript into the webapp.

## Constraints

- Language: Rust (stable; toolchain on the dev machine is 1.90).
- Targets: Linux (X11 and Wayland), Windows 10+, macOS 12+.
- Server: Mattermost REST API v4 and WebSocket API, as documented at https://api.mattermost.com and in the server source. The owner's server is **v11.4.0**; that is the target and the version to test against (pin the Docker test image to 11.4). Supporting older servers is not a goal.
- The webapp source (https://github.com/mattermost/mattermost/tree/master/webapp) is a **behaviour reference only**: how it calls the API, orders sync, computes unreads and renders Markdown. No code is reused.
- No Mattermost logos or branding in the app; it is a third-party client. Working name: **matters-most**.

## Approaches considered

| Approach | Trade-off | Verdict |
|---|---|---|
| **iced** (Elm-style, GPU via wgpu, with a software fallback) | Update/message model mirrors the webapp's Redux store, so webapp logic translates directly. Rich text and virtualised lists need some custom widget work. Pre-1.0 API churn. | **Chosen** |
| egui (immediate mode) | Fastest to prototype. Immediate mode redraws constantly unless carefully tuned, which works against low idle CPU and power use; text layout and accessibility are weaker for a chat app. | Rejected |
| Slint (declarative markup + Rust) | Polished, low footprint. Its markup language sits awkwardly with highly dynamic rich content like Markdown messages; licensing has terms to read for a desktop app. | Rejected |
| Tauri or any web view | Not Electron, but still a browser engine. Violates the anti-goal. | Rejected |
| GTK4 / Qt bindings | Native widgets, but cross-platform packaging is painful (GTK on Windows/macOS, Qt licensing and C++ toolchain). | Rejected |

## Decided how

- **UI toolkit:** iced.
- **Networking:** `reqwest` (rustls) for REST, `tokio-tungstenite` for the WebSocket, on a `tokio` runtime.
- **Serialization:** `serde` / `serde_json` with typed models for API responses.
- **Cache:** SQLite (`rusqlite`, bundled) in the platform data directory (`directories` crate). Plaintext, like the official desktop app's cache; only the token is a secret and it lives in the keychain. Bounded: keep the most recent ~1,000 posts per channel and evict older ones; older history is fetched from the server on scroll. "Sign out" deletes the cache. *(Builder's call.)*
- **Secrets:** `keyring` crate (Secret Service on Linux, Credential Manager on Windows, Keychain on macOS).
- **Notifications:** `notify-rust` (or the closest cross-platform equivalent).
- **Workspace layout:** three crates in one Cargo workspace.
  - `mm-api`: typed REST client and WebSocket client. No UI or app-state knowledge. Testable against a real server.
  - `mm-core`: app state, sync engine (initial load, WebSocket event application, reconnect catch-up), cache persistence, unread/mention computation. No UI dependency. This is where webapp Redux logic is reimplemented.
  - `mm-desktop`: iced application. Renders state from `mm-core` and sends user intents back.

## Architecture sketch

```
mm-desktop (iced)  --intents-->  mm-core  --REST/WS-->  mm-api  -->  Mattermost server
       ^                          |   ^
       +------ state snapshots ---+   +-- SQLite cache
```

- `mm-core` owns the truth. The UI holds view state only (scroll position, open panels, compose text).
- Startup: load cache → render immediately → authenticate → fetch `users/me`, teams, channels and members, unreads → open the WebSocket → apply events. On reconnect, fetch posts since the last seen timestamp for loaded channels (the way the webapp does it).
- Messages and users are normalised by ID in the store (like the webapp's Redux entities), so edits and reactions update in one place.

## Testing

- `mm-api` and `mm-core`: unit tests with recorded JSON fixtures; integration tests against a local Mattermost server in Docker (`mattermost/mattermost-preview` or the team-edition image), gated behind a feature flag or env var.
- Markdown renderer: fixture tests comparing parsed output for Mattermost-specific syntax.
- `mm-desktop`: manual testing plus memory/latency measurements against the anti-goal targets on each OS.

## Left to the builder

- Exact crate versions and the iced version (use the latest stable release).
- Markdown parsing approach (e.g. `pulldown-cmark` plus Mattermost extensions) and syntax highlighting crate (e.g. `syntect`).
- Image decoding strategy (frugal, but large images must load: see the parity anti-goal).
- Media caching: new media stays cached; media not shown for a while becomes stale and is evicted, freeing memory (and, once the disk cache exists, disk). The staleness window is the builder's call, informed by throughput. *(Added 2026-12-24.)*
- How to virtualise the message list in iced.
- Visual design: clean and dense, light and dark themes following the OS, no Mattermost branding.
- Packaging (AppImage/Flatpak, MSI, `.app`/DMG) — later milestone, not v1.
