//! Mattermost-flavoured Markdown parser. Pure: text in, immutable blocks out.

use std::ops::Range;
use std::sync::Arc;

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
    /// Shared by every inline of one link.
    Link(Arc<str>),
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
    let mut b = Builder::new(text, ctx);
    for (ev, range) in Parser::new_ext(text, opts).into_offset_iter() {
        b.event(ev, range);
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
type LinkState = Option<Option<Arc<str>>>;

struct Builder<'a> {
    /// The original message, for judging what precedes a mention.
    src: &'a str,
    ctx: &'a ParseContext<'a>,
    root: Vec<Block>,
    frames: Vec<Frame>,
    /// Real (non-flattened) quote and list containers currently open.
    depth: usize,
    inl: Vec<Inline>,
    /// Consecutive text events, joined so `:a_b:` is not split by `_`.
    pend: String,
    /// `(offset in pend, offset in src)` where each text event of `pend`
    /// starts.
    pend_src: Vec<(usize, usize)>,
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
    fn new(src: &'a str, ctx: &'a ParseContext<'a>) -> Self {
        Self {
            src,
            ctx,
            root: Vec::new(),
            frames: Vec::new(),
            depth: 0,
            inl: Vec::new(),
            pend: String::new(),
            pend_src: Vec::new(),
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
        let map = std::mem::take(&mut self.pend_src);
        let kind = match &self.link {
            Some(Some(url)) => InlineKind::Link(Arc::clone(url)),
            Some(None) => InlineKind::Plain,
            None => {
                let (src, style) = (self.src, self.style());
                // The character before `at` in the original text: at the
                // start of a text event it is the source's, not `pend`'s.
                let before = |at: usize| {
                    let seg = map.partition_point(|&(p, _)| p <= at).checked_sub(1);
                    match seg.map(|i| map[i]) {
                        Some((p, s)) if p == at => src[..s].chars().next_back(),
                        _ => text[..at].chars().next_back(),
                    }
                };
                scan_text(&text, &before, style, self.ctx, &mut self.inl);
                return;
            }
        };
        self.push_inline(text, kind);
    }

    fn push_text(&mut self, t: &str, range: Range<usize>) {
        self.pend_src.push((self.pend.len(), range.start));
        self.pend.push_str(t);
    }

    fn event(&mut self, ev: Event, range: Range<usize>) {
        // Inline HTML inside a link is part of the link's text.
        let joins = match ev {
            Event::Text(_) => true,
            Event::InlineHtml(_) => self.link.is_some(),
            _ => false,
        };
        if !joins {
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
                None => self.push_text(&t, range),
            },
            Event::InlineHtml(t) if self.link.is_some() => self.push_text(&t, range),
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
                self.link = Some(allowed_link(&dest_url).then(|| Arc::from(&*dest_url)));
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

/// Only http, https and mailto links are followed.
pub(crate) fn allowed_link(url: &str) -> bool {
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

const MAILTO: &str = "mailto:";

/// The character before a position in the original text; `None` at its start.
type Before<'b> = &'b dyn Fn(usize) -> Option<char>;

/// Convert one run of ordinary text into inlines: URLs first, then
/// channel links, mentions and emoji in the remainder. A URL span is opaque.
fn scan_text(
    text: &str,
    before: Before,
    style: InlineStyle,
    ctx: &ParseContext,
    out: &mut Vec<Inline>,
) {
    let mut finder = linkify::LinkFinder::new();
    finder.kinds(&[linkify::LinkKind::Url, linkify::LinkKind::Email]);
    finder.url_must_have_scheme(false);
    let mut from = 0;
    for span in finder.spans(text) {
        let mut start = span.start();
        match span.kind() {
            None => continue,
            // linkify finds the address; a `mailto:` before it joins the span.
            Some(linkify::LinkKind::Email) => {
                let head = start.checked_sub(MAILTO.len()).filter(|&h| h >= from);
                let is_mailto = |&h: &usize| {
                    text.get(h..start)
                        .is_some_and(|t| t.eq_ignore_ascii_case(MAILTO))
                };
                match head.filter(is_mailto) {
                    Some(h) => start = h,
                    None => continue,
                }
            }
            Some(_) => {}
        }
        let url = &text[start..span.end()];
        let lower = url.to_ascii_lowercase();
        let kind = if lower.starts_with("www.") {
            InlineKind::Link(format!("https://{url}").into())
        } else if !has_scheme(url) {
            continue;
        } else if allowed_link(url) {
            InlineKind::Link(url.into())
        } else {
            InlineKind::Plain
        };
        scan_plain(text, from..start, before, style, ctx, out);
        out.push(Inline {
            text: url.to_owned(),
            style,
            kind,
        });
        from = span.end();
    }
    scan_plain(text, from..text.len(), before, style, ctx, out);
}

/// `scheme:` at the start, as in `ftp://x` or `mailto:a@b`.
fn has_scheme(url: &str) -> bool {
    url.split_once(':').is_some_and(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    })
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
}

/// A combining mark belongs to the letter before it.
fn is_combining(c: char) -> bool {
    matches!(c,
        '\u{0300}'..='\u{036F}'
        | '\u{1AB0}'..='\u{1AFF}'
        | '\u{1DC0}'..='\u{1DFF}'
        | '\u{20D0}'..='\u{20FF}'
        | '\u{FE20}'..='\u{FE2F}')
}

/// A mention or channel link may start after this character (the webapp's
/// rule): anything but a letter, digit, `_`, `.` or `-`.
fn is_boundary(prev: Option<char>) -> bool {
    prev.is_none_or(|p| !(p.is_alphanumeric() || is_combining(p) || matches!(p, '_' | '.' | '-')))
}

fn scan_plain(
    full: &str,
    range: Range<usize>,
    before: Before,
    style: InlineStyle,
    ctx: &ParseContext,
    out: &mut Vec<Inline>,
) {
    let mut buf = String::new();
    let mut i = range.start;
    while i < range.end {
        let rest = &full[i..range.end];
        let c = rest.chars().next().unwrap_or(' ');
        let found = match c {
            '~' if is_boundary(before(i)) => channel_at(rest, ctx),
            '@' if is_boundary(before(i)) => mention_at(rest),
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
                i += len;
            }
            None => {
                buf.push(c);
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
    // Usernames are case-insensitive: the kind carries the lowercase name,
    // the text what was written.
    let lower = name.to_ascii_lowercase();
    let special = matches!(lower.as_str(), "here" | "channel" | "all");
    Some((
        1 + name.len(),
        format!("@{name}"),
        InlineKind::Mention {
            name: lower,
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
