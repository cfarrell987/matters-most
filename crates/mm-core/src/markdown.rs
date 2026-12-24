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
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn emoji() -> Vec<CustomEmoji> {
        vec![CustomEmoji {
            id: "eid1".into(),
            name: "redsq".into(),
        }]
    }

    fn parse_with(text: &str, channels: &Value) -> Vec<Block> {
        let e = emoji();
        parse_markdown(
            text,
            &ParseContext {
                custom_emoji: &e,
                channel_mentions: channels,
            },
        )
    }

    fn parse(text: &str) -> Vec<Block> {
        parse_with(text, &Value::Null)
    }

    fn para(blocks: &[Block]) -> &[Inline] {
        match &blocks[0] {
            Block::Paragraph(i) => i,
            b => panic!("not a paragraph: {b:?}"),
        }
    }

    fn kinds(i: &[Inline]) -> Vec<&InlineKind> {
        i.iter().map(|x| &x.kind).collect()
    }

    fn all_text(blocks: &[Block]) -> String {
        let mut s = String::new();
        for b in blocks {
            match b {
                Block::Paragraph(i) | Block::Heading { inlines: i, .. } => {
                    i.iter().for_each(|x| s.push_str(&x.text))
                }
                Block::Code { text, .. } => s.push_str(text),
                Block::Quote(b) => s.push_str(&all_text(b)),
                _ => {}
            }
        }
        s
    }

    #[test]
    fn emphasis_and_strike() {
        let b = parse("**b** _i_ ~~s~~");
        let styled: Vec<_> = para(&b)
            .iter()
            .filter(|i| i.style != InlineStyle::default())
            .collect();
        assert_eq!(styled.len(), 3);
        assert!(styled[0].style.bold && styled[0].text == "b");
        assert!(styled[1].style.italic && styled[1].text == "i");
        assert!(styled[2].style.strike && styled[2].text == "s");
    }

    #[test]
    fn single_newline_is_line_break() {
        let b = parse("a\nb");
        assert_eq!(b.len(), 1);
        let i = para(&b);
        assert_eq!(i.len(), 3);
        assert_eq!(i[0].text, "a");
        assert_eq!(i[1].kind, InlineKind::LineBreak);
        assert_eq!(i[2].text, "b");
    }

    #[test]
    fn bare_url_autolinked() {
        let b = parse("see https://x.io/a.");
        let i = para(&b);
        let link = i
            .iter()
            .find(|x| matches!(x.kind, InlineKind::Link(_)))
            .unwrap();
        assert_eq!(link.kind, InlineKind::Link("https://x.io/a".into()));
        assert_eq!(link.text, "https://x.io/a");
        assert_eq!(i.last().unwrap().text, ".");
        assert_eq!(i.last().unwrap().kind, InlineKind::Plain);
    }

    #[test]
    fn www_autolinked_with_https() {
        let b = parse("www.x.io");
        let i = para(&b);
        assert_eq!(i[0].kind, InlineKind::Link("https://www.x.io".into()));
        assert_eq!(i[0].text, "www.x.io");
    }

    #[test]
    fn mention_rules() {
        let b = parse("@alice.");
        let i = para(&b);
        assert_eq!(
            i[0].kind,
            InlineKind::Mention {
                name: "alice".into(),
                special: false
            }
        );
        assert_eq!(i[0].text, "@alice");
        assert_eq!(i[1].text, ".");

        let b = parse("a@b.com");
        assert!(
            !para(&b)
                .iter()
                .any(|x| matches!(x.kind, InlineKind::Mention { .. }))
        );

        let b = parse("hi @here");
        assert_eq!(
            para(&b)[1].kind,
            InlineKind::Mention {
                name: "here".into(),
                special: true
            }
        );
    }

    #[test]
    fn channel_link_known_and_unknown() {
        let ch = json!({"town-square": {"display_name": "Town Square"}});
        let b = parse_with("~town-square", &ch);
        let i = para(&b);
        assert_eq!(i[0].kind, InlineKind::ChannelLink("town-square".into()));
        assert_eq!(i[0].text, "~Town Square");

        let b = parse_with("~nope", &ch);
        assert_eq!(kinds(para(&b)), vec![&InlineKind::Plain]);
        assert_eq!(para(&b)[0].text, "~nope");
    }

    #[test]
    fn emoji_lookup_order() {
        let b = parse(":smile:");
        assert_eq!(
            para(&b)[0].kind,
            InlineKind::Emoji(EmojiRef::Unicode("😄".into()))
        );
        assert_eq!(para(&b)[0].text, "😄");

        let b = parse(":redsq:");
        assert_eq!(
            para(&b)[0].kind,
            InlineKind::Emoji(EmojiRef::Custom {
                id: "eid1".into(),
                name: "redsq".into()
            })
        );
        assert_eq!(para(&b)[0].text, ":redsq:");

        let b = parse(":notanemoji:");
        assert_eq!(kinds(para(&b)), vec![&InlineKind::Plain]);
        assert_eq!(para(&b)[0].text, ":notanemoji:");

        // Underscored names survive the Markdown emphasis splitter.
        let b = parse(":heart_eyes:");
        assert!(matches!(para(&b)[0].kind, InlineKind::Emoji(_)));
    }

    #[test]
    fn nothing_converted_in_code() {
        let b = parse("`@a :smile: https://x.io`");
        let i = para(&b);
        assert_eq!(i.len(), 1);
        assert_eq!(i[0].kind, InlineKind::Code);
        assert_eq!(i[0].text, "@a :smile: https://x.io");

        let b = parse("```\n@a :smile: https://x.io\n```");
        assert!(matches!(&b[0], Block::Code { text, .. } if text == "@a :smile: https://x.io"));

        // Nor inside link text, nor inside a URL.
        let b = parse("[@a :smile:](https://x.io)");
        assert!(
            para(&b)
                .iter()
                .all(|x| x.kind == InlineKind::Link("https://x.io".into()))
        );
        let b = parse("https://x.io/:smile:");
        assert!(matches!(&para(&b)[0].kind, InlineKind::Link(u) if u.contains(":smile")));
        assert!(
            !para(&b)
                .iter()
                .any(|x| matches!(x.kind, InlineKind::Emoji(_)))
        );
    }

    #[test]
    fn fenced_code_keeps_lang_and_text() {
        let b = parse("```rust\nfn main() {}\n```");
        assert_eq!(
            b,
            vec![Block::Code {
                lang: Some("rust".into()),
                text: "fn main() {}".into(),
                lines: None
            }]
        );
        let b = parse("```\nx\n```");
        assert!(matches!(&b[0], Block::Code { lang: None, .. }));
    }

    #[test]
    fn table_with_alignment() {
        let b = parse("| a | b |\n|:--|--:|\n| 1 | 2 |");
        let Block::Table {
            aligns,
            header,
            rows,
        } = &b[0]
        else {
            panic!("{b:?}")
        };
        assert_eq!(aligns, &vec![Align::Left, Align::Right]);
        assert_eq!(header.len(), 2);
        assert_eq!(header[0][0].text, "a");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0][1][0].text, "2");
    }

    #[test]
    fn task_list_items() {
        let b = parse("- [x] done\n- [ ] todo\n- plain");
        let Block::List { start, items } = &b[0] else {
            panic!("{b:?}")
        };
        assert_eq!(*start, None);
        assert_eq!(
            items.iter().map(|i| i.task).collect::<Vec<_>>(),
            vec![Some(true), Some(false), None]
        );
        assert!(matches!(&items[0].blocks[0], Block::Paragraph(i) if i[0].text == "done"));
    }

    #[test]
    fn nested_list_and_quote() {
        let b = parse("1. a\n   - b\n\n> q\n> > deep");
        let Block::List { start, items } = &b[0] else {
            panic!("{b:?}")
        };
        assert_eq!(*start, Some(1));
        assert!(matches!(&items[0].blocks[1], Block::List { .. }));
        let Block::Quote(inner) = &b[1] else {
            panic!("{b:?}")
        };
        assert!(matches!(&inner[1], Block::Quote(_)));
    }

    #[test]
    fn markdown_image_becomes_block_after_paragraph() {
        let b = parse("see ![alt text](https://x.io/i.png) here");
        assert_eq!(b.len(), 2);
        assert_eq!(all_text(&b[..1]), "see  here");
        assert_eq!(
            b[1],
            Block::Image {
                url: "https://x.io/i.png".into(),
                alt: "alt text".into()
            }
        );
    }

    #[test]
    fn raw_html_is_text() {
        let b = parse("a <b>x</b> c");
        assert!(all_text(&b).contains("<b>"));
        assert!(para(&b).iter().all(|i| i.kind == InlineKind::Plain));
        let b = parse("<div>hi</div>");
        assert_eq!(all_text(&b), "<div>hi</div>");
    }

    #[test]
    fn javascript_link_is_plain() {
        let b = parse("[click](javascript:alert(1))");
        assert_eq!(para(&b)[0].kind, InlineKind::Plain);
        assert_eq!(para(&b)[0].text, "click");
        let b = parse("[m](mailto:a@b.io)");
        assert_eq!(para(&b)[0].kind, InlineKind::Link("mailto:a@b.io".into()));
    }

    #[test]
    fn jumbo_only_for_emoji_only_messages() {
        assert!(jumbo_emoji(&parse(":smile: :redsq:")));
        assert!(!jumbo_emoji(&parse("hi :smile:")));
        assert!(!jumbo_emoji(&parse("hi")));
        assert!(!jumbo_emoji(&parse("")));
        assert!(jumbo_emoji(&parse(&":smile:".repeat(10))));
        assert!(!jumbo_emoji(&parse(&":smile:".repeat(11))));
    }

    fn quote_depth(b: &[Block]) -> usize {
        match b.first() {
            Some(Block::Quote(inner)) => 1 + quote_depth(inner),
            _ => 0,
        }
    }

    #[test]
    fn markdown_edge_cases() {
        let b = parse("```rust\nlet x = 1;\nno close");
        assert!(all_text(&b).contains("no close"));
        assert!(matches!(&b[0], Block::Code { .. }));

        let b = parse(&format!("{} deep", ">".repeat(50)));
        assert_eq!(quote_depth(&b), 6);
        assert!(all_text(&b).contains("deep"));

        let nested: String = (0..50)
            .map(|i| format!("{}- x\n", "  ".repeat(i)))
            .collect();
        let _ = parse(&nested);

        assert_eq!(parse(""), vec![]);
    }

    #[test]
    #[cfg_attr(debug_assertions, ignore)]
    fn large_message_parses_fast() {
        let text = "hello **world** @bob :smile: https://x.io/a `c`\n".repeat(1000);
        assert!(text.len() >= 48_000);
        let t = std::time::Instant::now();
        let b = parse(&text);
        assert!(t.elapsed() < std::time::Duration::from_millis(50));
        assert!(!b.is_empty());
    }
}
