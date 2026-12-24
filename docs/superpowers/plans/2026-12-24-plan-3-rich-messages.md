# matters-most Plan 3: Rich Messages Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Messages look like they do in the official client, and the message list stays fast with a full history. That covers:
- Mattermost-flavoured Markdown with syntax-highlighted code.
- `@mentions` and `~channel` links.
- Unicode and custom emoji.
- Inline images for attached files and image links.
- Bot and webhook attachments, file placeholders and system lines.
- A virtualised list.

**Architecture:**
- **Parse once, at ingest.** When the store takes in a post (REST page, WebSocket `posted`, or `post_edited`), `mm-core` parses it into an immutable `Arc<RichPost>`. A `RichPost` holds Markdown blocks, attachments, files and image references, with code already highlighted into theme-independent token classes. `build_view` only clones `Arc`s; `mm-desktop` only maps the model to widgets and colours.
- **Images are fetched and decoded in `mm-core`, off the engine loop.** Spawned tasks decode and downscale each image to display size as RGBA. The results go into a byte-budgeted LRU `MediaCache`, and the view carries a cheap shared snapshot of it.
- **Virtualised list.** Every post is wrapped in an iced `sensor`. Posts that are off-screen and already measured render as fixed-height spacers.

**Tech Stack:** as Plans 1–2, plus:
- `pulldown-cmark 0.13` (default features off)
- `linkify 0.12` (bare-URL autolinks)
- `emojis 0.9` (shortcode lookup)
- `syntect 5.3` with `default-features = false, features = ["default-syntaxes", "parsing", "regex-fancy"]` (pure Rust, no C)
- `image 0.25` with `default-features = false, features = ["png", "jpeg", "gif", "webp"]`, in `mm-core` only
- iced feature `image-without-codecs` in `mm-desktop`, since decoding happens in `mm-core`
- `opener 0.9` in `mm-desktop`, to open links in the system browser

**Spec:** `docs/superpowers/specs/2026-12-24-native-mattermost-client-design.md`. The relevant goals are Message rendering, Core non-Markdown post types, Channel view (infinite scroll), and the anti-goal "Not slow and not heavy".

## Global Constraints

- **Plans 1 and 2 still bind.** Their Global Constraints apply: no web view, server v11.4.0, token only in the keychain, `mm-api`/`mm-core` free of iced, clippy `-D warnings` and `fmt --check` clean, and signed commits through the SSH agent socket.
- **File sizes.** `engine.rs` may not grow past **800 lines**, and new engine logic goes in `engine/media.rs`. No new source file may exceed ~800 lines.
- **Markdown flavour.** These rules follow the webapp's behaviour; no webapp code is reused.
  - CommonMark plus GFM tables, strikethrough and task lists.
  - **A single newline is a hard line break.**
  - Bare `http(s)://` and `www.` URLs are autolinked.
  - Raw HTML is shown as literal text.
  - Nothing inside code spans, code blocks or link text is converted into mentions, channel links, emoji or autolinks.
- **Mentions.** An `@` at the start of the text, or after a character that is not alphanumeric, followed by `[A-Za-z0-9._-]+`, with trailing `.` and `-` trimmed. `@here`, `@channel` and `@all` are special mentions.
- **Channel links.** `~` at the start or after whitespace or punctuation, followed by `[a-z0-9_-]+`. One renders as a link with text `~{display_name}` only when `props.channel_mentions[name]` exists; otherwise it stays plain text.
- **Emoji.** `:name:` with `name` matching `[a-z0-9_+-]+`. Lookup order:
  1. Custom emoji in `metadata.emojis` with that name.
  2. `emojis::get_by_shortcode(name)`.
  3. Otherwise the text stays literal.

  A message made only of emoji and whitespace (at most 10 emoji) renders **jumbo**: 32 px instead of 18 px.
- **Nesting cap.** Lists and quotes nested deeper than **6 levels** are flattened. The content stays and only the indentation stops growing. This prevents stack-deep widget trees.
- **Highlighting.**
  - Only fenced blocks whose language syntect knows are highlighted; an unknown or missing language gives plain monospace.
  - Blocks over **20,000 bytes or 500 lines** are never highlighted.
  - Tokens are classified into `TokenClass`; colours are chosen in `mm-desktop` from the iced palette, so light and dark themes both work.
- **Image display box.** Images fit within **400 × 300 logical px**, keeping the aspect ratio. They are decoded and downscaled to at most **800 × 600 px**, so they stay sharp at 2× scale.
- **Image size before load.** While an image loads, its placeholder uses the server's dimensions (`metadata.files[].width/height` or `metadata.images[url]`). When those are unknown, the placeholder is 400 × 225.
- **Custom emoji** are decoded to at most **64 × 64 px**.
- **Media safety.**
  - **External images are fetched with a separate HTTP client that never carries the bearer token.** Only `http` and `https` URLs are fetched; the client follows at most 5 redirects, uses the Plan 1 connect timeout and a 30 s request timeout, and aborts past **20 MiB** read.
  - Decoding uses `image::Limits` of at most 16,384 px per side and 256 MiB allocation.
  - Anything that fails shows a placeholder and is not retried until the channel is reopened.
  - At most **4** media fetches run at once.
- **Media budget.** The `MediaCache` holds decoded RGBA up to **48 MiB**, evicting least-recently-used entries.
- **Server media endpoints**, all authenticated:
  - File images: `GET files/{id}/preview`
  - Custom emoji: `GET emoji/{id}/image`
- **Links** open in the system browser through `opener`. Only `http`, `https` and `mailto` links are clickable; any other scheme renders as plain text.
- **Out of scope:**
  - Link previews (OpenGraph embeds)
  - Clickable attachment buttons and menus (they render inert)
  - LaTeX rendering (shown as code)
  - Hashtag links
  - Profile popovers on mention click
  - Joining a channel from a `~link` you're not a member of
  - Animated GIFs (first frame only)
  - SVG (shown as a file placeholder)
- **Behaviour verified on the live 11.4 server (2026-12-24)**, saved as fixtures in `crates/mm-api/tests/fixtures/`:
  - `post_rich.json`: Markdown, mention, channel link, `:smile:`, custom `:redsq:`, an image file and an attachment with a field and a button.
    - The attachment is in `props.attachments`, and `metadata.embeds` has `{"type":"message_attachment"}`.
    - `props.channel_mentions` is `{"town-square":{"display_name":"Town Square","team_name":"test"}}`.
    - `metadata.emojis` is a list of custom emoji objects `{id,name,…}`.
    - `metadata.files` holds full FileInfo objects (`id, name, extension, size, mime_type, width, height, has_preview_image, mini_preview`).
  - `post_image_link.json`: a bare image URL. It has `metadata.embeds = [{"type":"image","url":…}]` and `metadata.images = {url: {width, height, format, frame_count}}`.
  - `post_system_header.json`: `type: "system_header_change"`. The server already wrote the human text into `message`; render that text.
  - `HasImageProxy` is `"false"` on the test server, so the webapp fetches external images directly.
  - `files/{id}/preview` and `files/{id}/thumbnail` return `image/jpeg`; `emoji/{id}/image` returns the stored format.

## Review Focus

1. **Scrolling a long, rich channel stays smooth, and switching to it stays instant.** About 1,000 posts with code blocks and images:
   - Nothing is re-parsed on each frame.
   - Off-screen posts cost one spacer each.
   - Pinned by `build_view_does_not_reparse` (Task 4) and `virtual_rows_collapse_measured_hidden_posts_into_one_spacer` (Task 7).
2. **A hostile external image cannot crash the app or exhaust memory.** Examples: a 100 MB body, a decompression bomb, HTML served as `image/png`, or a redirect to a non-http scheme. Each ends as a placeholder, with memory bounded. Pinned by `external_fetch_aborts_past_size_cap`, `external_fetch_rejects_non_http_redirect` (Task 1) and `decode_rejects_oversized_dimensions` (Task 5).
3. **The token never reaches a third-party host.** Pinned by `external_fetch_sends_no_authorization` (Task 1).
4. **Hostile or odd Markdown renders as text and never panics.** Examples: unclosed fences, 50-deep nested quotes, a 50 KB message, and `a@b.com`, `@user` inside code, or `:smile:` inside a URL. Pinned by `markdown_edge_cases` (Task 2).
5. **An edited post re-renders, and a post that arrives over the WebSocket shows its image without a reload.** Pinned by `edited_post_is_reparsed` (Task 4) and the live test `ws_posted_carries_file_metadata` (Task 8).

---

### Task 1: API models and media fetching

**Files:**
- Modify: `crates/mm-api/src/models.rs`, `crates/mm-api/src/lib.rs`, `crates/mm-api/Cargo.toml`
- Create: `crates/mm-api/src/media.rs`
- Test: `crates/mm-api/tests/models.rs`, `crates/mm-api/tests/client_media.rs` (new). The fixtures `post_rich.json`, `post_image_link.json` and `post_system_header.json` are already committed.

**Interfaces:**
- Produces (models, same `#[serde(default)]` conventions):
  - `Post` gains `file_ids: Vec<String>` and `metadata: PostMetadata`.
  - `PostMetadata { files: Vec<FileInfo>, embeds: Vec<PostEmbed>, images: HashMap<String, PostImage>, emojis: Vec<CustomEmoji> }`
  - `FileInfo { id, name, extension, mime_type: String, size: i64, width: u32, height: u32, has_preview_image: bool }`
  - `PostEmbed { #[serde(rename="type")] kind: String, url: String }`
  - `PostImage { width: u32, height: u32, format: String }`
  - `CustomEmoji { id, name: String }`
- Produces (`media.rs`):
  - `impl Client { pub async fn file_preview(&self, file_id: &str) -> Result<Vec<u8>, ApiError> }`: authenticated `GET files/{id}/preview`, using the same `send` and error mapping as JSON calls.
  - `impl Client { pub async fn emoji_image(&self, emoji_id: &str) -> Result<Vec<u8>, ApiError> }`: authenticated `GET emoji/{id}/image`.
  - `pub struct ExternalFetcher` (`Clone`). `ExternalFetcher::new() -> Result<Self, ApiError>` builds its own `reqwest::Client` with no default headers, the same user agent, `redirect::Policy::custom` (at most 5 hops, `http` and `https` only), `CONNECT_TIMEOUT` and a 30 s timeout. `pub async fn fetch(&self, url: &str) -> Result<Vec<u8>, ApiError>`.
  - `pub const MAX_MEDIA_BYTES: usize = 20 * 1024 * 1024;`. Both fetch paths stream the body chunk by chunk (`Response::chunk`) and return `ApiError::Decode("too large")` once past it.
  - `fetch` on a non-http(s) URL returns `ApiError::InvalidUrl` without making a request.

- [ ] **Step 1: Write the failing tests.**
  - `models.rs`:
    - `rich_post_fixture_decodes_metadata`: from `post_rich.json`, 1 file `red.png` with `width == 64`, `height == 48`, `mime_type == "image/png"`; 1 custom emoji named `redsq`; `props["attachments"][0]["title"] == "Title"`.
    - `image_link_fixture_has_dims`: `metadata.images[url].width == 800`, `embeds[0].kind == "image"`.
    - `system_post_fixture_kind`: `kind == "system_header_change"`.
    - `post_list.json` still decodes, including the post whose `metadata` is `{}`.
  - `client_media.rs` (wiremock):
    - `file_preview_sends_bearer_and_returns_bytes`
    - `emoji_image_sends_bearer_and_returns_bytes`
    - `external_fetch_sends_no_authorization`: the mock asserts that no `Authorization` header arrived.
    - `external_fetch_aborts_past_size_cap`: a 21 MiB body gives an error.
    - `external_fetch_rejects_non_http_url`: `file:///etc/passwd` gives `InvalidUrl`.
    - `external_fetch_rejects_non_http_redirect`: a 302 to `file:///x` gives an error.
    - `external_fetch_follows_one_redirect`
    - `media_401_maps_to_unauthorized`
- [ ] **Step 2:** Run `cargo test -p mm-api`. Expected: the new tests fail to compile or fail.
- [ ] **Step 3:** Implement the models and `media.rs`. Re-export `ExternalFetcher` and `MAX_MEDIA_BYTES` from `lib.rs`. Add reqwest's `stream` feature only if `chunk()` needs it; it doesn't in 0.13, so check before adding.
- [ ] **Step 4:** Run `cargo test -p mm-api`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --check`. All must pass.
- [ ] **Step 5:** Commit: `API: post metadata models and media fetching`.

---

### Task 2: Mattermost-flavoured Markdown parser

**Files:**
- Create: `crates/mm-core/src/markdown.rs`
- Modify: `crates/mm-core/src/lib.rs`, `crates/mm-core/Cargo.toml` (add `pulldown-cmark`, `linkify`, `emojis`)

**Interfaces:**
- Produces (all `Debug, Clone, PartialEq, Eq`):
  - `pub struct Inline { pub text: String, pub style: InlineStyle, pub kind: InlineKind }`
  - `pub struct InlineStyle { pub bold: bool, pub italic: bool, pub strike: bool }` (`Default`, `Copy`)
  - `pub enum InlineKind { Plain, Code, Link(String), Mention { name: String, special: bool }, ChannelLink(String /*channel name*/), Emoji(EmojiRef), LineBreak }`
  - `pub enum EmojiRef { Unicode(String), Custom { id: String, name: String } }`. For `Inline.kind == Emoji`, `text` is the unicode glyph, or `:name:` for custom emoji.
  - `pub enum Block`:
    - `Paragraph(Vec<Inline>)`
    - `Heading { level: u8, inlines: Vec<Inline> }`
    - `Code { lang: Option<String>, text: String, lines: Option<Vec<Vec<(TokenClass, String)>>> }`. `lines` is filled by Task 3; the parser leaves it `None`.
    - `Quote(Vec<Block>)`
    - `List { start: Option<u64>, items: Vec<ListItem> }`
    - `Table { aligns: Vec<Align>, header: Vec<Vec<Inline>>, rows: Vec<Vec<Vec<Inline>>> }`
    - `Rule`
    - `Image { url: String, alt: String }`
  - `pub struct ListItem { pub task: Option<bool>, pub blocks: Vec<Block> }`
  - `pub enum Align { None, Left, Center, Right }`
  - `pub struct ParseContext<'a> { pub custom_emoji: &'a [mm_api::CustomEmoji], pub channel_mentions: &'a serde_json::Value }`. The second field is the `props.channel_mentions` object, or `Null`.
  - `pub fn parse_markdown(text: &str, ctx: &ParseContext) -> Vec<Block>`
  - `pub fn jumbo_emoji(blocks: &[Block]) -> bool`
  - `pub enum TokenClass { Plain, Keyword, String, Comment, Number, Type, Function, Punctuation }` lives here so Task 3 can reuse it.
- Mapping notes:
  - A Markdown image inside a paragraph becomes a `Block::Image` placed after that paragraph.
  - Inline HTML and HTML blocks become `Plain` text.
  - A soft break becomes `LineBreak`.
  - A Markdown link's children keep their style and get `kind = Link(url)` unless their kind is `Code`.
  - A `Link` with a scheme other than `http`, `https` or `mailto` becomes `Plain`.

- [ ] **Step 1: Write the failing tests** (unit tests in `markdown.rs`):
  - `emphasis_and_strike`: `**b** _i_ ~~s~~` gives three styled inlines.
  - `single_newline_is_line_break`: `"a\nb"` gives `[a, LineBreak, b]` in one paragraph.
  - `bare_url_autolinked`: `see https://x.io/a.` gives `Link("https://x.io/a")`, and the trailing `.` stays plain.
  - `www_autolinked_with_https`: `www.x.io` gives `Link("https://www.x.io")`.
  - `mention_rules`:
    - `@alice.` gives `Mention{name:"alice"}`.
    - `a@b.com` gives no mention.
    - `@here` gives `special: true`.
  - `channel_link_known_and_unknown`: with `channel_mentions = {"town-square":{"display_name":"Town Square"}}`, `~town-square` gives `ChannelLink("town-square")` with text `~Town Square`, and `~nope` stays plain.
  - `emoji_lookup_order`:
    - `:smile:` gives `Unicode("😄")`.
    - `:redsq:` gives `Custom{id,"redsq"}`, using the fixture's emoji.
    - `:notanemoji:` stays literal.
  - `nothing_converted_in_code`: `` `@a :smile: https://x.io` `` and a fenced block give no mention, emoji or link.
  - `fenced_code_keeps_lang_and_text`
  - `table_with_alignment`
  - `task_list_items`
  - `nested_list_and_quote`
  - `markdown_image_becomes_block_after_paragraph`
  - `raw_html_is_text`
  - `javascript_link_is_plain`
  - `jumbo_only_for_emoji_only_messages`: `":smile: :redsq:"` is jumbo; `"hi :smile:"` isn't; 11 emoji isn't.
  - `markdown_edge_cases`:
    - An unclosed fence doesn't panic and keeps all text.
    - `">"` repeated 50 times at depth gives at most 6 nested `Quote`s.
    - A 50 KB message parses in under 50 ms in release (`#[cfg_attr(debug_assertions, ignore)]` timing part).
    - An empty string gives `vec![]`.
- [ ] **Step 2:** Run `cargo test -p mm-core markdown`. Expected: fails.
- [ ] **Step 3:** Implement `parse_markdown`:
  - Use `pulldown_cmark::Parser::new_ext` with `ENABLE_TABLES | ENABLE_STRIKETHROUGH | ENABLE_TASKLISTS`.
  - Keep a stack of open containers.
  - Post-process every `Text` event that is not inside a code span or link with a small scanner, in this order:
    1. linkify URLs
    2. channel links
    3. mentions
    4. emoji
- [ ] **Step 4:** Run tests, clippy and fmt. All must pass.
- [ ] **Step 5:** Commit: `Core: Mattermost-flavoured Markdown parser`.

---

### Task 3: Code highlighting into token classes

**Files:**
- Create: `crates/mm-core/src/highlight.rs`
- Modify: `crates/mm-core/Cargo.toml` (add `syntect` with the features given in the Tech Stack), `lib.rs`

**Interfaces:**
- Consumes: `Block::Code`, `TokenClass` (Task 2).
- Produces:
  - `pub fn highlight(lang: &str, text: &str) -> Option<Vec<Vec<(TokenClass, String)>>>`. Returns `None` when the language is unknown or the block is over the size caps. Adjacent tokens of the same class are merged.
  - `pub fn highlight_blocks(blocks: &mut [Block])` fills `lines` on every `Code` block, recursing into quotes and list items.
  - The `SyntaxSet` is loaded once with `SyntaxSet::load_defaults_newlines()` behind a `std::sync::LazyLock`, on the first code block.
  - Language lookup: `find_syntax_by_token(lang)`, which covers `rust`, `rs`, `js`, `py`, `sh` and so on.
- Classification is by the innermost matching scope prefix:

  | Scope prefix | Class |
  |---|---|
  | `comment` | Comment |
  | `string` | String |
  | `constant.numeric` | Number |
  | `keyword`, `storage` | Keyword |
  | `entity.name.type`, `support.type`, `entity.name.class` | Type |
  | `entity.name.function`, `support.function` | Function |
  | `punctuation` | Punctuation |
  | anything else | Plain |

- [ ] **Step 1: Write the failing tests.**
  - `rust_keyword_string_comment`: `fn main() { let s = "x"; // c }` has a `Keyword` token `fn`, a `String` token containing `"x"`, and a `Comment` token starting `//`.
  - `unknown_language_is_none`
  - `oversized_block_is_none`: 501 lines gives `None`.
  - `lines_preserve_text`: for 3 sample languages, concatenating the tokens of each line equals the source line.
  - `highlight_blocks_recurses_into_quotes`
- [ ] **Step 2:** Run the tests. Expected: fail.
- [ ] **Step 3:** Implement with `syntect::parsing::{ParseState, ScopeStack, SyntaxSet}` only; no themes, no HTML.
- [ ] **Step 4:** Run tests, clippy and fmt. All must pass.
- [ ] **Step 5:** Commit: `Core: syntax highlighting into token classes`.

---

### Task 4: RichPost assembly, store ingest and view model

**Files:**
- Create: `crates/mm-core/src/rich.rs`
- Modify: `crates/mm-core/src/store.rs`, `crates/mm-core/src/view.rs`, `lib.rs`

**Interfaces:**
- Consumes: Tasks 1–3, and `MediaKey` from Task 5. Define `MediaKey` in `rich.rs` here; Task 5's `media.rs` imports it.
- Produces:
  - `#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)] pub enum MediaKey { FilePreview(String), Emoji(String), External(String) }`
  - `pub struct ImageRef { pub key: MediaKey, pub width: u32, pub height: u32, pub link: Option<String> }`. Width and height are the server's dimensions, `0` when unknown. `link` is the URL to open on click: external images only.
  - `pub struct Attachment { pub color: Option<String>, pub pretext: Vec<Block>, pub author_name: String, pub title: String, pub title_link: Option<String>, pub text: Vec<Block>, pub fields: Vec<AttachmentField>, pub image: Option<ImageRef>, pub thumb: Option<ImageRef>, pub footer: String, pub actions: Vec<String> }`
    - `color` is normalised to `#rrggbb`: `good` → `#2eb886`, `warning` → `#daa038`, `danger` → `#a30200`. Anything invalid becomes `None`.
    - `actions` holds the button and menu labels.
  - `pub struct AttachmentField { pub title: String, pub value: Vec<Block>, pub short: bool }`. A `value` that isn't a string is stringified from its JSON first.
  - `pub struct FileItem { pub name: String, pub size: i64, pub image: Option<ImageRef> }`. `image` is `Some(FilePreview(id))` when `mime_type` starts with `image/`, the extension isn't `svg` or `psd`, and `width > 0`.
  - `pub struct RichPost { pub blocks: Vec<Block>, pub jumbo: bool, pub images: Vec<ImageRef>, pub attachments: Vec<Attachment>, pub files: Vec<FileItem> }`
    - `images` holds `Block::Image` URLs plus the first `metadata.embeds` entry of type `"image"`, with dimensions from `metadata.images`.
    - A `Block::Image` stays in `blocks` too, and the renderer looks it up by URL in `images`.
  - `pub fn rich_post(post: &mm_api::Post) -> RichPost`:
    - Parses the message.
    - Runs `highlight_blocks`.
    - Parses `props.attachments` leniently: entries that aren't objects are skipped.
    - Builds the files and images.
    - Gives system posts (`kind` starting `system_`) a single `Paragraph` of plain text and nothing else.
  - `pub fn media_keys(post: &RichPost) -> Vec<MediaKey>` lists every key the post can show: images, file previews, attachment images and thumbnails, and custom emoji in its blocks.
  - `Store` gains `pub rich: HashMap<String, Arc<RichPost>>`.
    - `upsert_into` sets it whenever a post is inserted or replaced. Only replace when the incoming `update_at` is newer, matching the existing rule.
    - `drop_channel_data` and deletion remove it.
  - `PostItem` replaces `message: String` with `body: Arc<RichPost>` and gains `continuation: bool`.
    - `continuation` is true when the previous post in the list has the same `user_id`, both are non-system, and they are less than **5 minutes** apart (`create_at` difference under 300,000 ms).
    - Keep `is_system`.
- [ ] **Step 1: Write the failing tests.**
  - `rich.rs`:
    - `rich_post_from_fixture`: from `post_rich.json`: one `FileItem` with an image of 64×48; one attachment with `color == "#ff0000"`, title `Title`, one short field `F1`/`v1` and `actions == ["Click"]`; and the blocks contain a mention, a channel link, unicode and custom emoji, and a highlighted `Code` with lang `rust`.
    - `image_link_fixture_makes_external_image`: an `External` URL with 800×600 and `link == Some(url)`.
    - `system_post_is_plain_text`
    - `attachment_named_colors_and_bad_color`
    - `non_string_field_value_stringified`: `{"value": 3}` gives `"3"`.
    - `svg_file_is_placeholder_only`
    - `media_keys_lists_all`
  - `store.rs`:
    - `upsert_parses_once`: the same post upserted twice leaves `Arc::ptr_eq` true.
    - `edited_post_is_reparsed`: a newer `update_at` with a new message gives new blocks.
    - `deleted_post_drops_rich`
  - `view.rs`:
    - `continuation_rules`: same user within 5 min is `true`; at 5 min or later it's `false`; a different user is `false`; next to a system post it's `false`.
    - `build_view_does_not_reparse`: two `build_view` calls give `Arc::ptr_eq` bodies.
- [ ] **Step 2:** Run `cargo test -p mm-core`. Expected: the new tests fail.
- [ ] **Step 3:** Implement. Update every existing `PostItem { message, .. }` use, both in tests and in `mm-desktop`. In `main_view.rs`, keep rendering plain text for now: the paragraph texts joined by spaces. Task 6 replaces that.
- [ ] **Step 4:** Run `cargo test --workspace`, clippy and fmt. All must pass.
- [ ] **Step 5:** Commit: `Core: parse posts into RichPost at ingest`.

---

### Task 5: Media cache, decoding and engine wiring

**Files:**
- Create: `crates/mm-core/src/media.rs`, `crates/mm-core/src/engine/media.rs`
- Modify: `crates/mm-core/src/engine.rs` (at most 800 lines; only the select arm, fields and intent dispatch), `view.rs`, `Cargo.toml` (add `image`)
- Test: `crates/mm-core/tests/engine.rs`, unit tests in `media.rs`

**Interfaces:**
- Consumes: `MediaKey`, `media_keys` (Task 4); `Client::file_preview`, `Client::emoji_image`, `ExternalFetcher` (Task 1).
- Produces:
  - `pub struct Image { pub width: u32, pub height: u32, pub rgba: Arc<[u8]> }`, with `PartialEq` by `Arc::ptr_eq` plus dimensions.
  - `pub enum MediaState { Loading, Ready(Image), Failed }`
  - `pub fn decode(bytes: &[u8], max_w: u32, max_h: u32) -> Result<Image, String>`
    - Guess the format from the bytes, apply the Global Constraints `Limits`, take the first frame only, and downscale with `image::imageops::resize` (`FilterType::Triangle`) when larger than the box.
    - Callers pass 800×600 for pictures and 64×64 for custom emoji.
  - `pub struct MediaCache`:
    - `budget: usize`; `entries: Arc<HashMap<MediaKey, MediaState>>`, copy-on-write through `Arc::make_mut`; a recency order.
    - `pub fn new(budget: usize) -> Self`
    - `pub fn wanted(&mut self, keys: &[MediaKey]) -> Vec<MediaKey>` returns the keys not already present and marks them `Loading`.
    - `pub fn finish(&mut self, key: MediaKey, result: Result<Image, String>)`
    - `pub fn touch(&mut self, key: &MediaKey)`
    - `pub fn snapshot(&self) -> Arc<HashMap<MediaKey, MediaState>>`
    - `pub fn clear_failed(&mut self)`
    - `pub fn clear(&mut self)`
    - Eviction removes least-recently-used `Ready` entries until `Σ rgba.len() ≤ budget`. `Loading` and `Failed` entries are never evicted by size.
  - `ViewModel` gains `pub media: Arc<HashMap<MediaKey, MediaState>>` and `pub me_username: String`.
  - `Intent` gains:
    - `LoadMedia(Vec<MediaKey>)`: sent by the UI for posts coming into view.
    - `OpenChannelByName(String)`: opens the channel with that `name` in the current team, if you're a member; otherwise it does nothing.
  - `engine/media.rs`:
    - On `LoadMedia`, the engine calls `cache.wanted(...)` and spawns one task per key, limited by a `tokio::sync::Semaphore` of 4.
    - Each task fetches through the right client and decodes in `tokio::task::spawn_blocking`. It sends `(MediaKey, Result<Image, String>)` on an internal `mpsc::UnboundedSender`, which `run` selects on as `Event::Media`.
    - `OpenChannel` calls `cache.clear_failed()`.
    - Logout calls `cache.clear()`.
    - Results that arrive after a logout are ignored. Use a generation counter that is bumped on logout.
- [ ] **Step 1: Write the failing tests.**
  - `media.rs` (unit, images generated in-test with `image::RgbaImage` and encoded to PNG in memory):
    - `decode_downscales_into_box`: 1600×1200 gives 800×600.
    - `decode_keeps_small_images`: 64×48 stays 64×48.
    - `decode_rejects_garbage`
    - `decode_rejects_oversized_dimensions`: a PNG header claiming 20,000×20,000 gives `Err`.
    - `cache_wanted_dedupes`
    - `cache_evicts_lru_over_budget`
    - `failed_not_rewanted_until_cleared`
    - `snapshot_is_cheap_when_unchanged`: two snapshots are `Arc::ptr_eq`.
  - `tests/engine.rs` (wiremock, existing harness):
    - `load_media_fetches_file_preview_and_reports_ready`
    - `load_media_failure_marks_failed`
    - `duplicate_load_media_fetches_once`
    - `logout_drops_late_media_results`
    - `open_channel_by_name_opens_member_channel`
    - `open_channel_by_name_unknown_is_noop`
- [ ] **Step 2:** Run the tests. Expected: fail.
- [ ] **Step 3:** Implement. The `ExternalFetcher` is created once at engine start.
- [ ] **Step 4:** Run the engine suite 5 times in a row (`for i in 1 2 3 4 5; do cargo test -p mm-core --test engine || break; done`), then the workspace tests, clippy and fmt. All must pass.
- [ ] **Step 5:** Commit: `Core: media cache, decoding and LoadMedia`.

---

### Task 6: Desktop rich renderer

**Files:**
- Create: `crates/mm-desktop/src/rich_view.rs`
- Modify: `crates/mm-desktop/src/main_view.rs`, `crates/mm-desktop/src/app.rs`, `crates/mm-desktop/Cargo.toml` (add iced feature `image-without-codecs`, `opener`)

**Interfaces:**
- Consumes: `RichPost`, `Block`, `Inline`, `TokenClass`, `ImageRef`, `MediaState`, `Intent::OpenChannelByName`.
- Produces:
  - `Message::LinkClicked(String)`, which calls `opener::open_browser` after re-checking the scheme allow-list.
  - `Message::ChannelLinkClicked(String)`, which sends `Intent::OpenChannelByName`.
  - `pub fn post_body<'a>(post: &'a PostItem, vm: &'a ViewModel, images: &'a ImageHandles) -> Element<'a, Message>` in `rich_view.rs`.
  - `pub struct ImageHandles` (in `app.rs`): a `HashMap<MediaKey, (Arc<[u8]>, iced::widget::image::Handle)>`.
    - It is refreshed when a new `ViewModel` arrives. A handle is created with `Handle::from_rgba` only for new `Ready` entries, compared by `Arc::ptr_eq` against the stored bytes. Entries no longer in the snapshot are dropped.
    - This keeps handles, and their GPU textures, stable across frames.
  - Pure helpers, unit-tested in `rich_view.rs`:
    - `pub fn fit(width: u32, height: u32) -> (f32, f32)` fits into 400×300 keeping the aspect ratio. Unknown dimensions (0) give `(400.0, 225.0)`.
    - `pub fn human_size(bytes: i64) -> String`: `139 B`, `1.2 KB`, `3.4 MB`, `1.0 GB`; base 1024, one decimal place above bytes.
    - `pub fn token_color(class: TokenClass, palette: &iced::theme::palette::Extended) -> Color` uses fixed palette slots:

      | Class | Colour |
      |---|---|
      | Keyword | `primary.strong.color` |
      | String | `success.base.color` |
      | Comment | `background.strong.text` at 60% alpha |
      | Number | `warning.base.color` |
      | Type | `primary.base.color` |
      | Function | `danger.base.color` |
      | Punctuation, Plain | the default text colour |

    - `pub fn heading_size(level: u8) -> f32`: 24, 20, 18, 16, 15, 14 for levels 1–6.
    - `pub fn safe_link(url: &str) -> bool`
- Rendering rules:
  - **Paragraphs** are one `rich_text` of spans. Bold, italic and strike map onto the span font and `strikethrough`. `Code` gets a monospace font and a weak background. `Link` uses the primary colour and underline, and a click sends `LinkClicked`.
  - **Mentions** use the primary colour. A mention of `vm.me_username`, or a special mention, also gets a highlighted background (`warning.weak`).
  - **Channel links** use the primary colour, and a click sends `ChannelLinkClicked`.
  - **Custom emoji:** a paragraph containing them becomes a wrapping `row` (`Row::wrap`) of `rich_text` segments split at each custom emoji, with an 18 px image between, or 32 px when `jumbo`. A custom emoji that isn't `Ready` shows its `:name:` text.
  - **Code blocks** are monospace with a weak background and horizontal scroll, coloured by `token_color`. When `lines` is `None` they're a single colour.
  - **Quotes** have a 3 px left bar. **Lists** indent 16 px per level. **Task items** show `☐` or `☑`. **Tables** use iced `table` with each column's alignment. **Rules** use `rule::horizontal`.
  - **Images** are a fixed-size box from `fit`. Until the entry is `Ready`, the box is a placeholder container; once `Ready`, it shows the image (clickable when `link` is set). `Failed` shows the alt text or file name in a placeholder box.
  - **Attachments** show a 4 px left bar in `color` (default `background.strong`), then pretext, author, title (a link when `title_link` is set), text, and the fields: short fields two to a row. Then the image, the footer in secondary text, and the actions as disabled buttons.
  - **Files** that are images render as above. Others render as a row of `📄 name · human_size`.
  - **System posts** keep the existing grey italic line.
  - **Continuation posts** skip the author and time row.
- [ ] **Step 1: Write the failing unit tests:** `fit_rules`, `human_size_rules`, `safe_link_rules`, `heading_sizes` and `image_handles_reuse_unchanged_entries`. The last one needs `ImageHandles::refresh(&mut self, media: &HashMap<MediaKey, MediaState>)` to be callable without a window, which is true because `Handle::from_rgba` is pure.
- [ ] **Step 2:** Run `cargo test -p mm-desktop`. Expected: fail.
- [ ] **Step 3:** Implement the renderer and wire `post_body` into `post_row`.
- [ ] **Step 4:** Run the workspace tests, clippy and fmt. All must pass. The controller checks the result visually in Task 8's smoke test.
- [ ] **Step 5:** Commit: `Desktop: render rich messages`.

---

### Task 7: Virtualised message list and on-demand media

**Files:**
- Create: `crates/mm-desktop/src/virtual_list.rs`
- Modify: `crates/mm-desktop/src/main_view.rs`, `crates/mm-desktop/src/app.rs`

**Interfaces:**
- Consumes: `PostItem`, `media_keys` (as `PostItem.media: Vec<MediaKey>`). Add that field to `PostItem` in `view.rs`, filled from `media_keys(&body)` in `build_view`, and test it there.
- Produces:
  - `pub enum Slot { Post(usize), Spacer(f32) }`
  - `pub fn plan_rows(ids: &[&str], visible: &HashSet<String>, heights: &HashMap<String, f32>) -> Vec<Slot>`. A post renders in full when it's visible **or** its height is unknown. Consecutive posts that are neither collapse into one `Spacer` holding the sum of their heights.
  - `App` state: `visible: HashSet<String>` and `heights: HashMap<String, f32>`. Both are cleared when the open channel changes.
  - New messages:
    - `PostShown(String, Size)`: marks the post visible, records its height, and sends `Intent::LoadMedia(post.media)` when that list isn't empty.
    - `PostResized(String, Size)`: updates the height.
    - `PostHidden(String)`
  - Each full post is wrapped in `sensor(...).key(post.id).anticipate(600)` with `on_show`, `on_resize` and `on_hide` bound to the messages above.
- [ ] **Step 1: Write the failing tests.**
  - `virtual_rows_all_full_when_nothing_measured`
  - `virtual_rows_collapse_measured_hidden_posts_into_one_spacer`: 10 posts all measured at 50 px, with 4–5 visible, give `[Spacer(200), Post(4), Post(5), Spacer(200)]`.
  - `visible_or_unmeasured_always_full`
  - `channel_switch_clears_visibility`: an `App` update test.
  - `post_shown_requests_media_once`: shown twice sends `LoadMedia` once. Track the posts whose media was requested in a `HashSet`, cleared on channel switch.
- [ ] **Step 2:** Run the tests. Expected: fail.
- [ ] **Step 3:** Implement. Keep the existing `anchor_bottom` and `near_top` behaviour, and use the same `Fill` width for `Spacer` and `Post`.
- [ ] **Step 4:** Run the tests, clippy and fmt. All must pass. Add `scripts/seed-posts.sh <channel-name> <n>`, which posts `n` mixed messages (plain, Markdown, code, emoji) to that channel on the test team as `admin`, reading credentials the same way `test-server.sh` does. The controller uses it in Task 8.
- [ ] **Step 5:** Commit: `Desktop: virtualised message list with on-demand media`.

---

### Task 8: Plan 2 carry-overs, live verification, smoke test and memory

**Files:**
- Modify: `crates/mm-desktop/src/main_view.rs`, `crates/mm-core/src/engine/connection.rs`, `crates/mm-api/tests/live.rs`, `docs/dev/testing.md`

**Carry-overs** (deferred from Plan 2; each gets a unit test where it is pure):
- **Long sidebar labels.**
  - Add `pub fn truncate_label(label: &str, max_chars: usize) -> String` (`main_view.rs`) and use it with 28 on sidebar rows. It cuts at a char boundary and appends `…`.
  - Test: `truncate_label_rules` covers ASCII, multibyte and exactly 28 chars.
- **Team mention pill.** It sits at the top-right corner of the team button, outside the initials (`stack` with an offset container), and no longer overlaps them.
- **Offline presence ring.** It uses `background.strong.color` instead of the current low-contrast colour.
- **Startup resync.** The first `Hello` after the initial load skips the resync when the load finished less than **5 s** before. Test: `first_hello_after_fresh_load_skips_resync` in `tests/engine.rs`.

**Live tests** (`#[ignore]`, run with `scripts/test-server.sh up` and `cargo test -p mm-api --test live -- --ignored`):
- `ws_posted_carries_file_metadata`: upload a PNG, post it, and check that the WS `posted` post has `metadata.files[0].width > 0`.
- `file_preview_and_emoji_image_fetch`: create a custom emoji named `mmtest_<random>`, fetch both its image and a file preview, check that each response starts with the PNG (`\x89PNG`) or JPEG (`\xFF\xD8`) magic bytes, then delete the emoji. `mm-api` must not depend on `mm-core`.

- [ ] **Step 1:** Write the carry-over tests and the live tests. Run them. Expected: fail, or skip without the server.
- [ ] **Step 2:** Implement the carry-overs.
- [ ] **Step 3:** Run `cargo test --workspace`, clippy and fmt. Then run the live suite (`scripts/test-server.sh up`, then the command above). All must pass.
- [ ] **Step 4: Manual smoke test** on a release build. The controller does this, not the subagent. Record PASS or FAIL for each in `docs/dev/testing.md` under "Plan 3 smoke results":
  1. The `post_rich.json` post shows bold, italic and strike; a highlighted Rust block; an `@alice` mention; a clickable `~Town Square`; a unicode 😄; the `redsq` image; the 64×48 file image; and the attachment with its red bar, field and inert button.
  2. A bare image link shows the image inline, and clicking it opens the browser.
  3. A `~town-square` click switches channel.
  4. An emoji-only message is jumbo.
  5. The system header change is a grey line.
  6. Consecutive posts by one user within 5 minutes are grouped.
  7. In a 1,000-post seeded channel, scrolling to the top and back doesn't stutter, and RSS stays bounded.
  8. A light/dark theme switch keeps code legible.
  9. A post edited on the web re-renders live.
- [ ] **Step 5: Memory.** Measure RSS and PSS as in Plan 2, after opening the seeded 1,000-post channel and scrolling it fully once. Record both against Plan 2's 89.1 MB RSS and 48.5 MB PSS. Target: **RSS ≤ 150 MB** (spec). If over, report which component drives it (look at the `MediaCache` byte total and syntect's load) before any fix.
- [ ] **Step 6:** Commit: `Plan 2 carry-overs, live media tests, Plan 3 smoke results`.
