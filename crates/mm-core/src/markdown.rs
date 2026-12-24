//! Mattermost-flavoured Markdown parser. Pure: text in, immutable blocks out.

use mm_api::CustomEmoji;
use pulldown_cmark::{Alignment, CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

/// Nesting depth after which lists and quotes stop indenting.
const MAX_NEST: usize = 6;
/// Most emoji a jumbo message may hold.
const MAX_JUMBO: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InlineStyle {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmojiRef {
    Unicode(String),
    Custom { id: String, name: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineKind {
    Plain,
    Code,
    Link(String),
    Mention {
        name: String,
        special: bool,
    },
    /// Channel name (the `~name` slug).
    ChannelLink(String),
    Emoji(EmojiRef),
    LineBreak,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inline {
    pub text: String,
    pub style: InlineStyle,
    pub kind: InlineKind,
}

/// Theme-independent token classes; colours are chosen by the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenClass {
    Plain,
    Keyword,
    String,
    Comment,
    Number,
    Type,
    Function,
    Punctuation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    None,
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListItem {
    pub task: Option<bool>,
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Paragraph(Vec<Inline>),
    Heading {
        level: u8,
        inlines: Vec<Inline>,
    },
    Code {
        lang: Option<String>,
        text: String,
        /// Filled by the highlighter; the parser leaves it `None`.
        lines: Option<Vec<Vec<(TokenClass, String)>>>,
    },
    Quote(Vec<Block>),
    List {
        start: Option<u64>,
        items: Vec<ListItem>,
    },
    Table {
        aligns: Vec<Align>,
        header: Vec<Vec<Inline>>,
        rows: Vec<Vec<Vec<Inline>>>,
    },
    Rule,
    Image {
        url: String,
        alt: String,
    },
}

pub struct ParseContext<'a> {
    pub custom_emoji: &'a [CustomEmoji],
    /// `props.channel_mentions`, or `Null`.
    pub channel_mentions: &'a serde_json::Value,
}

pub fn parse_markdown(text: &str, ctx: &ParseContext) -> Vec<Block> {
    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut b = Builder::new(ctx);
    for ev in Parser::new_ext(text, opts) {
        b.event(ev);
    }
    b.flush_para();
    b.root
}

/// True when the message is only emoji and whitespace, at most ten emoji.
pub fn jumbo_emoji(blocks: &[Block]) -> bool {
    let mut count = 0;
    for block in blocks {
        let Block::Paragraph(inlines) = block else {
            return false;
        };
        for i in inlines {
            match &i.kind {
                InlineKind::Emoji(_) => count += 1,
                InlineKind::LineBreak => {}
                InlineKind::Plain if i.text.trim().is_empty() => {}
                _ => return false,
            }
        }
    }
    (1..=MAX_JUMBO).contains(&count)
}

enum Frame {
    Quote(Vec<Block>),
    List {
        start: Option<u64>,
        items: Vec<ListItem>,
    },
    Item {
        task: Option<bool>,
        blocks: Vec<Block>,
    },
    /// A container past the nesting cap: its content joins the parent.
    Flat,
}

struct TableState {
    aligns: Vec<Align>,
    header: Vec<Vec<Inline>>,
    rows: Vec<Vec<Vec<Inline>>>,
    row: Vec<Vec<Inline>>,
}

/// `None`: not in a link. `Some(None)`: a link with a disallowed scheme.
type LinkState = Option<Option<String>>;

struct Builder<'a> {
    ctx: &'a ParseContext<'a>,
    root: Vec<Block>,
    frames: Vec<Frame>,
    /// Real (non-flattened) quote and list containers currently open.
    depth: usize,
    inl: Vec<Inline>,
    /// Consecutive text events, joined so `:a_b:` is not split by `_`.
    pend: String,
    bold: u32,
    italic: u32,
    strike: u32,
    link: LinkState,
    code: Option<(Option<String>, String)>,
    heading: Option<u8>,
    /// `(url, alt)` of the image being read.
    image: Option<(String, String)>,
    images: Vec<Block>,
    table: Option<TableState>,
}

impl<'a> Builder<'a> {
    fn new(ctx: &'a ParseContext<'a>) -> Self {
        Self {
            ctx,
            root: Vec::new(),
            frames: Vec::new(),
            depth: 0,
            inl: Vec::new(),
            pend: String::new(),
            bold: 0,
            italic: 0,
            strike: 0,
            link: None,
            code: None,
            heading: None,
            image: None,
            images: Vec::new(),
            table: None,
        }
    }

    fn style(&self) -> InlineStyle {
        InlineStyle {
            bold: self.bold > 0,
            italic: self.italic > 0,
            strike: self.strike > 0,
        }
    }

    fn push_inline(&mut self, text: String, kind: InlineKind) {
        let style = self.style();
        self.inl.push(Inline { text, style, kind });
    }

    fn raw_block(&mut self, block: Block) {
        for f in self.frames.iter_mut().rev() {
            match f {
                Frame::Quote(v) | Frame::Item { blocks: v, .. } => return v.push(block),
                _ => {}
            }
        }
        self.root.push(block);
    }

    /// Push a block, then any images found inside it.
    fn push_block(&mut self, block: Block) {
        self.raw_block(block);
        for img in std::mem::take(&mut self.images) {
            self.raw_block(img);
        }
    }

    fn flush_para(&mut self) {
        self.flush_text();
        if !self.inl.is_empty() {
            let inl = std::mem::take(&mut self.inl);
            self.push_block(Block::Paragraph(inl));
        } else if !self.images.is_empty() {
            for img in std::mem::take(&mut self.images) {
                self.raw_block(img);
            }
        }
    }

    fn flush_text(&mut self) {
        if self.pend.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.pend);
        match self.link.clone() {
            Some(Some(url)) => self.push_inline(text, InlineKind::Link(url)),
            Some(None) => self.push_inline(text, InlineKind::Plain),
            None => {
                let style = self.style();
                scan_text(&text, style, self.ctx, &mut self.inl);
            }
        }
    }

    fn event(&mut self, ev: Event) {
        if !matches!(ev, Event::Text(_)) {
            self.flush_text();
        }
        // An image's children are its alt text.
        if let Some((_, alt)) = &mut self.image {
            match ev {
                Event::Text(t) | Event::Code(t) => alt.push_str(&t),
                Event::SoftBreak | Event::HardBreak => alt.push(' '),
                Event::End(TagEnd::Image) => {
                    let (url, alt) = self.image.take().unwrap_or_default();
                    self.images.push(Block::Image { url, alt });
                }
                _ => {}
            }
            return;
        }
        match ev {
            Event::Start(tag) => self.start(tag),
            Event::End(end) => self.end(end),
            Event::Text(t) => match &mut self.code {
                Some((_, buf)) => buf.push_str(&t),
                None => self.pend.push_str(&t),
            },
            Event::Code(t) => {
                let kind = InlineKind::Code;
                self.push_inline(t.into_string(), kind);
            }
            Event::Html(t) | Event::InlineHtml(t) => {
                self.push_inline(t.into_string(), InlineKind::Plain)
            }
            Event::SoftBreak | Event::HardBreak => {
                self.push_inline("\n".into(), InlineKind::LineBreak)
            }
            Event::Rule => {
                self.flush_para();
                self.push_block(Block::Rule);
            }
            Event::TaskListMarker(done) => {
                if let Some(Frame::Item { task, .. }) = self.frames.last_mut() {
                    *task = Some(done);
                }
            }
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Paragraph | Tag::HtmlBlock => self.flush_para(),
            Tag::Heading { level, .. } => {
                self.flush_para();
                self.heading = Some(level as u8);
            }
            Tag::BlockQuote(_) => {
                self.flush_para();
                if self.depth >= MAX_NEST {
                    self.frames.push(Frame::Flat);
                } else {
                    self.depth += 1;
                    self.frames.push(Frame::Quote(Vec::new()));
                }
            }
            Tag::List(start) => {
                self.flush_para();
                if self.depth >= MAX_NEST {
                    self.frames.push(Frame::Flat);
                } else {
                    self.depth += 1;
                    self.frames.push(Frame::List {
                        start,
                        items: Vec::new(),
                    });
                }
            }
            Tag::Item => {
                let f = match self.frames.last() {
                    Some(Frame::List { .. }) => Frame::Item {
                        task: None,
                        blocks: Vec::new(),
                    },
                    _ => Frame::Flat,
                };
                self.frames.push(f);
            }
            Tag::CodeBlock(kind) => {
                self.flush_para();
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => {
                        info.split_whitespace().next().map(str::to_owned)
                    }
                    CodeBlockKind::Indented => None,
                };
                self.code = Some((lang, String::new()));
            }
            Tag::Table(aligns) => {
                self.flush_para();
                self.table = Some(TableState {
                    aligns: aligns
                        .into_iter()
                        .map(|a| match a {
                            Alignment::None => Align::None,
                            Alignment::Left => Align::Left,
                            Alignment::Center => Align::Center,
                            Alignment::Right => Align::Right,
                        })
                        .collect(),
                    header: Vec::new(),
                    rows: Vec::new(),
                    row: Vec::new(),
                });
            }
            Tag::Emphasis => self.italic += 1,
            Tag::Strong => self.bold += 1,
            Tag::Strikethrough => self.strike += 1,
            Tag::Link { dest_url, .. } => {
                self.link = Some(allowed_link(&dest_url).then(|| dest_url.into_string()));
            }
            Tag::Image { dest_url, .. } => {
                self.image = Some((dest_url.into_string(), String::new()));
            }
            _ => {}
        }
    }

    fn end(&mut self, end: TagEnd) {
        match end {
            TagEnd::Paragraph => self.flush_para(),
            TagEnd::HtmlBlock => {
                if let Some(last) = self.inl.last_mut() {
                    last.text.truncate(last.text.trim_end().len());
                }
                self.flush_para();
            }
            TagEnd::Heading(_) => {
                let inl = std::mem::take(&mut self.inl);
                let level = self.heading.take().unwrap_or(1);
                self.push_block(Block::Heading {
                    level,
                    inlines: inl,
                });
            }
            TagEnd::BlockQuote(_) => {
                self.flush_para();
                if let Some(Frame::Quote(blocks)) = self.frames.pop() {
                    self.depth -= 1;
                    self.raw_block(Block::Quote(blocks));
                }
            }
            TagEnd::List(_) => {
                if let Some(Frame::List { start, items }) = self.frames.pop() {
                    self.depth -= 1;
                    self.raw_block(Block::List { start, items });
                }
            }
            TagEnd::Item => {
                self.flush_para();
                if let Some(Frame::Item { task, blocks }) = self.frames.pop()
                    && let Some(Frame::List { items, .. }) = self.frames.last_mut()
                {
                    items.push(ListItem { task, blocks });
                }
            }
            TagEnd::CodeBlock => {
                if let Some((lang, mut text)) = self.code.take() {
                    if text.ends_with('\n') {
                        text.pop();
                    }
                    self.push_block(Block::Code {
                        lang,
                        text,
                        lines: None,
                    });
                }
            }
            TagEnd::Table => {
                if let Some(t) = self.table.take() {
                    self.push_block(Block::Table {
                        aligns: t.aligns,
                        header: t.header,
                        rows: t.rows,
                    });
                }
            }
            TagEnd::TableHead => {
                if let Some(t) = &mut self.table {
                    t.header = std::mem::take(&mut t.row);
                }
            }
            TagEnd::TableRow => {
                if let Some(t) = &mut self.table {
                    let row = std::mem::take(&mut t.row);
                    t.rows.push(row);
                }
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.inl);
                if let Some(t) = &mut self.table {
                    t.row.push(cell);
                }
            }
            TagEnd::Emphasis => self.italic = self.italic.saturating_sub(1),
            TagEnd::Strong => self.bold = self.bold.saturating_sub(1),
            TagEnd::Strikethrough => self.strike = self.strike.saturating_sub(1),
            TagEnd::Link => self.link = None,
            _ => {}
        }
    }
}

fn allowed_link(url: &str) -> bool {
    match url.split_once(':') {
        Some((scheme, _)) => ["http", "https", "mailto"]
            .iter()
            .any(|s| scheme.eq_ignore_ascii_case(s)),
        None => false,
    }
}

fn plain(text: &str, style: InlineStyle) -> Inline {
    Inline {
        text: text.to_owned(),
        style,
        kind: InlineKind::Plain,
    }
}

/// Convert one run of ordinary text into inlines: URLs first, then
/// channel links, mentions and emoji in the remainder.
fn scan_text(text: &str, style: InlineStyle, ctx: &ParseContext, out: &mut Vec<Inline>) {
    let mut finder = linkify::LinkFinder::new();
    finder.kinds(&[linkify::LinkKind::Url]);
    finder.url_must_have_scheme(false);
    let mut from = 0;
    for span in finder.spans(text) {
        if span.kind().is_none() {
            continue;
        }
        let url = span.as_str();
        let lower = url.to_ascii_lowercase();
        let full = if lower.starts_with("http://") || lower.starts_with("https://") {
            url.to_owned()
        } else if lower.starts_with("www.") {
            format!("https://{url}")
        } else {
            continue;
        };
        scan_plain(&text[from..span.start()], style, ctx, out);
        out.push(Inline {
            text: url.to_owned(),
            style,
            kind: InlineKind::Link(full),
        });
        from = span.end();
    }
    scan_plain(&text[from..], style, ctx, out);
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
}

fn scan_plain(text: &str, style: InlineStyle, ctx: &ParseContext, out: &mut Vec<Inline>) {
    let mut buf = String::new();
    let mut prev: Option<char> = None;
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        let c = rest.chars().next().unwrap_or(' ');
        let found = match c {
            '~' if prev.is_none_or(|p| p.is_whitespace() || p.is_ascii_punctuation()) => {
                channel_at(rest, ctx)
            }
            '@' if prev.is_none_or(|p| !p.is_alphanumeric()) => mention_at(rest),
            ':' => emoji_at(rest, ctx),
            _ => None,
        };
        match found {
            Some((len, inline_text, kind)) => {
                if !buf.is_empty() {
                    out.push(plain(&std::mem::take(&mut buf), style));
                }
                out.push(Inline {
                    text: inline_text,
                    style,
                    kind,
                });
                prev = rest[..len].chars().last();
                i += len;
            }
            None => {
                buf.push(c);
                prev = Some(c);
                i += c.len_utf8();
            }
        }
    }
    if !buf.is_empty() {
        out.push(plain(&buf, style));
    }
}

type Found = Option<(usize, String, InlineKind)>;

/// `rest` starts with `~`.
fn channel_at(rest: &str, ctx: &ParseContext) -> Found {
    let name: String = rest[1..]
        .chars()
        .take_while(|c| matches!(c, 'a'..='z' | '0'..='9' | '_' | '-'))
        .collect();
    let info = ctx.channel_mentions.get(&name)?;
    let display = info
        .get("display_name")
        .and_then(|d| d.as_str())
        .filter(|d| !d.is_empty())
        .unwrap_or(&name);
    Some((
        1 + name.len(),
        format!("~{display}"),
        InlineKind::ChannelLink(name),
    ))
}

/// `rest` starts with `@`.
fn mention_at(rest: &str) -> Found {
    let raw: String = rest[1..].chars().take_while(|&c| is_name_char(c)).collect();
    let name = raw.trim_end_matches(['.', '-']);
    if name.is_empty() {
        return None;
    }
    let special = matches!(name, "here" | "channel" | "all");
    Some((
        1 + name.len(),
        format!("@{name}"),
        InlineKind::Mention {
            name: name.to_owned(),
            special,
        },
    ))
}

/// `rest` starts with `:`.
fn emoji_at(rest: &str, ctx: &ParseContext) -> Found {
    let name: String = rest[1..]
        .chars()
        .take_while(|c| matches!(c, 'a'..='z' | '0'..='9' | '_' | '+' | '-'))
        .collect();
    if name.is_empty() || !rest[1 + name.len()..].starts_with(':') {
        return None;
    }
    let len = name.len() + 2;
    if let Some(e) = ctx.custom_emoji.iter().find(|e| e.name == name) {
        return Some((
            len,
            format!(":{name}:"),
            InlineKind::Emoji(EmojiRef::Custom {
                id: e.id.clone(),
                name,
            }),
        ));
    }
    let glyph = emojis::get_by_shortcode(&name)?.as_str();
    Some((
        len,
        glyph.to_owned(),
        InlineKind::Emoji(EmojiRef::Unicode(glyph.to_owned())),
    ))
}

#[cfg(test)]
mod tests;
