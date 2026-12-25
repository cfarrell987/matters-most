//! Maps a post's immutable `RichPost` to iced widgets. Colours come from the
//! theme's palette, so light and dark both work.

use std::collections::HashMap;
use std::sync::Arc;

use bytes::Bytes;
use iced::font::{Style as FontStyle, Weight};
use iced::theme::palette::Extended;
use iced::widget::image::Handle;
use iced::widget::scrollable::{Direction, Scrollbar};
use iced::widget::text::{Rich, Span, Wrapping};
use iced::widget::{
    Row, Space, button, column, container, image, rich_text, row, rule, scrollable, span, table,
    text,
};
use iced::{Border, Color, ContentFit, Element, Fill, Font, Length, Theme, alignment};
use mm_core::markdown::{Align, Block, EmojiRef, Inline, InlineKind, ListItem, TokenClass};
use mm_core::{
    Attachment, AttachmentField, FileItem, ImageRef, MediaKey, MediaState, PostItem, RichPost,
    ViewModel,
};

use crate::app::Message;

/// Images are shown inside this box, in logical pixels.
const BOX_W: f32 = 400.0;
const BOX_H: f32 = 300.0;
/// Box of an image whose size is unknown.
const UNKNOWN_H: f32 = 225.0;
pub const EMOJI_SIZE: f32 = 18.0;
const JUMBO_SIZE: f32 = 32.0;
const INDENT: f32 = 16.0;

/// Decoded images as iced handles. A handle is created once per decoded
/// image, so its GPU texture stays put from frame to frame.
#[derive(Default)]
pub struct ImageHandles {
    map: HashMap<MediaKey, (Arc<[u8]>, Handle)>,
}

impl ImageHandles {
    /// Brings the handles in line with a new media snapshot: keeps an entry
    /// whose bytes are the same allocation, builds one for a new or changed
    /// `Ready` image, and drops the rest.
    pub fn refresh(&mut self, media: &HashMap<MediaKey, MediaState>) {
        self.map
            .retain(|key, _| matches!(media.get(key), Some(MediaState::Ready(_))));
        for (key, state) in media {
            let MediaState::Ready(img) = state else {
                continue;
            };
            if let Some((bytes, _)) = self.map.get(key)
                && Arc::ptr_eq(bytes, &img.rgba)
            {
                continue;
            }
            let handle =
                Handle::from_rgba(img.width, img.height, Bytes::from_owner(img.rgba.clone()));
            self.map.insert(key.clone(), (img.rgba.clone(), handle));
        }
    }

    pub fn get(&self, key: &MediaKey) -> Option<&Handle> {
        self.map.get(key).map(|(_, handle)| handle)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.map.len()
    }
}

/// Display size of an image: fitted into 400 × 300 keeping the aspect ratio,
/// never enlarged. Unknown dimensions give the 400 × 225 placeholder.
pub fn fit(width: u32, height: u32) -> (f32, f32) {
    if width == 0 || height == 0 {
        return (BOX_W, UNKNOWN_H);
    }
    let (w, h) = (width as f32, height as f32);
    let scale = (BOX_W / w).min(BOX_H / h).min(1.0);
    (w * scale, h * scale)
}

/// `139 B`, `1.2 KB`, `3.4 MB`, `1.0 GB` (base 1024).
pub fn human_size(bytes: i64) -> String {
    const UNITS: [&str; 3] = ["KB", "MB", "GB"];
    if bytes < 1024 {
        return format!("{} B", bytes.max(0));
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// Only http, https and mailto links are clickable.
pub fn safe_link(url: &str) -> bool {
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let lower = url.to_ascii_lowercase();
    ["http://", "https://", "mailto:"]
        .iter()
        .any(|scheme| lower.starts_with(scheme))
}

pub fn heading_size(level: u8) -> f32 {
    match level {
        0 | 1 => 24.0,
        2 => 20.0,
        3 => 18.0,
        4 => 16.0,
        5 => 15.0,
        _ => 14.0,
    }
}

/// Colour of a token on the code block background (`background.weak`).
/// Each class keeps its hue but is pulled toward the text colour until it
/// reads clearly, so light and dark themes both stay legible.
pub fn token_color(class: TokenClass, palette: &Extended) -> Color {
    let hue = match class {
        TokenClass::Keyword => palette.primary.strong.color,
        TokenClass::String => palette.success.base.color,
        TokenClass::Comment => palette.background.strong.text,
        TokenClass::Number => palette.warning.base.color,
        TokenClass::Type => palette.primary.base.color,
        TokenClass::Function => palette.danger.base.color,
        TokenClass::Punctuation | TokenClass::Plain => return palette.background.base.text,
    };
    let min = if class == TokenClass::Comment {
        3.5
    } else {
        4.5
    };
    legible(
        hue,
        palette.background.base.text,
        palette.background.weak.color,
        min,
    )
}

fn luminance(c: Color) -> f32 {
    let lin = |v: f32| {
        if v <= 0.039_28 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
}

/// WCAG contrast ratio of two opaque colours.
pub(crate) fn contrast(a: Color, b: Color) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// Mixes `color` toward `toward` in steps until it contrasts with `bg` by
/// at least `min`.
fn legible(color: Color, toward: Color, bg: Color, min: f32) -> Color {
    let mut out = color;
    for step in 1..=10 {
        if contrast(out, bg) >= min {
            break;
        }
        let t = step as f32 / 10.0;
        out = Color::from_rgb(
            color.r + (toward.r - color.r) * t,
            color.g + (toward.g - color.g) * t,
            color.b + (toward.b - color.b) * t,
        );
    }
    out
}

/// Target of a click inside rich text.
#[derive(Debug, Clone)]
enum Link {
    Url(String),
    Channel(String),
}

fn link_message(link: Link) -> Message {
    match link {
        Link::Url(url) => Message::LinkClicked(url),
        Link::Channel(name) => Message::ChannelLinkClicked(name),
    }
}

/// What every block needs while rendering one post.
#[derive(Clone, Copy)]
struct Ctx<'a> {
    post: &'a RichPost,
    vm: &'a ViewModel,
    images: &'a ImageHandles,
    palette: &'a Extended,
}

impl Ctx<'_> {
    fn text_size(&self) -> f32 {
        if self.post.jumbo { JUMBO_SIZE } else { 16.0 }
    }

    fn emoji_size(&self) -> f32 {
        if self.post.jumbo {
            JUMBO_SIZE
        } else {
            EMOJI_SIZE
        }
    }
}

fn font(bold: bool, italic: bool) -> Font {
    Font {
        weight: if bold { Weight::Bold } else { Weight::Normal },
        style: if italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        },
        ..Font::DEFAULT
    }
}

/// The body of a post: Markdown blocks, images, attachments and files.
pub fn post_body<'a>(
    post: &'a PostItem,
    vm: &'a ViewModel,
    images: &'a ImageHandles,
    theme: &'a Theme,
) -> Element<'a, Message> {
    let rich: &'a RichPost = &post.body;
    let ctx = Ctx {
        post: rich,
        vm,
        images,
        palette: theme.extended_palette(),
    };
    let mut col = column![].spacing(4);
    if !rich.blocks.is_empty() {
        col = col.push(blocks(&rich.blocks, ctx));
    }
    for img in loose_images(rich) {
        if let MediaKey::External(url) = &img.key {
            col = col.push(image_box(img, url, ctx));
        }
    }
    for file in &rich.files {
        col = col.push(file_view(file, ctx));
    }
    for attachment in &rich.attachments {
        col = col.push(attachment_view(attachment, ctx));
    }
    col.into()
}

/// Images that no `Block::Image` shows, in the body or an attachment, such
/// as a bare image URL's embed.
pub fn loose_images(rich: &RichPost) -> impl Iterator<Item = &ImageRef> {
    let mut shown = Vec::new();
    image_urls(&rich.blocks, &mut shown);
    for a in &rich.attachments {
        image_urls(&a.pretext, &mut shown);
        image_urls(&a.text, &mut shown);
        for f in &a.fields {
            image_urls(&f.value, &mut shown);
        }
    }
    rich.images.iter().filter(
        move |img| !matches!(&img.key, MediaKey::External(u) if shown.contains(&u.as_str())),
    )
}

fn image_urls<'a>(blocks: &'a [Block], out: &mut Vec<&'a str>) {
    for block in blocks {
        match block {
            Block::Image { url, .. } => out.push(url),
            Block::Quote(inner) => image_urls(inner, out),
            Block::List { items, .. } => {
                for item in items {
                    image_urls(&item.blocks, out);
                }
            }
            _ => {}
        }
    }
}

fn blocks<'a>(list: &'a [Block], ctx: Ctx<'a>) -> Element<'a, Message> {
    column(list.iter().map(|b| block(b, ctx))).spacing(6).into()
}

fn block<'a>(b: &'a Block, ctx: Ctx<'a>) -> Element<'a, Message> {
    match b {
        Block::Paragraph(inlines) => inline_content(inlines, ctx, ctx.text_size(), None),
        Block::Heading { level, inlines } => {
            inline_content(inlines, ctx, heading_size(*level), Some(Weight::Bold))
        }
        Block::Code { text, lines, .. } => code_block(text, lines.as_deref(), ctx),
        Block::Quote(inner) => {
            let bar = container(Space::new())
                .width(3)
                .height(Fill)
                .style(move |_: &Theme| {
                    container::Style::default().background(ctx.palette.background.strong.color)
                });
            row![bar, container(blocks(inner, ctx)).padding([0, 8])]
                .spacing(4)
                .into()
        }
        Block::List { start, items } => list_view(*start, items, ctx),
        Block::Table {
            aligns,
            header,
            rows,
        } => table_view(aligns, header, rows, ctx),
        Block::Rule => rule::horizontal(1).into(),
        Block::Image { url, alt } => {
            let found = ctx
                .post
                .images
                .iter()
                .find(|i| matches!(&i.key, MediaKey::External(u) if u == url));
            match found {
                Some(img) => image_box(img, alt, ctx),
                None => placeholder(BOX_W, 40.0, alt, ctx),
            }
        }
    }
}

fn list_view<'a>(start: Option<u64>, items: &'a [ListItem], ctx: Ctx<'a>) -> Element<'a, Message> {
    let rows = items.iter().enumerate().map(|(i, item)| {
        let marker = match (item.task, start) {
            (Some(true), _) => "☑".to_string(),
            (Some(false), _) => "☐".to_string(),
            (None, Some(n)) => format!("{}.", n + i as u64),
            (None, None) => "•".to_string(),
        };
        row![
            text(marker).width(Length::Fixed(24.0)),
            container(blocks(&item.blocks, ctx)).width(Fill)
        ]
        .into()
    });
    container(column(rows).spacing(2))
        .padding([0.0, INDENT])
        .into()
}

fn table_view<'a>(
    aligns: &'a [Align],
    header: &'a [Vec<Inline>],
    rows: &'a [Vec<Vec<Inline>>],
    ctx: Ctx<'a>,
) -> Element<'a, Message> {
    let columns = header.iter().enumerate().map(|(c, head)| {
        let align = match aligns.get(c).copied().unwrap_or(Align::None) {
            Align::None | Align::Left => alignment::Horizontal::Left,
            Align::Center => alignment::Horizontal::Center,
            Align::Right => alignment::Horizontal::Right,
        };
        table::column(
            inline_content(head, ctx, 16.0, Some(Weight::Bold)),
            move |r: usize| match rows[r].get(c) {
                Some(cell) => inline_content(cell, ctx, 16.0, None),
                None => Space::new().into(),
            },
        )
        .align_x(align)
    });
    scrollable(table(columns, 0..rows.len()))
        .direction(Direction::Horizontal(Scrollbar::new()))
        .into()
}

fn code_block<'a>(
    source: &'a str,
    lines: Option<&'a [Vec<(TokenClass, String)>]>,
    ctx: Ctx<'a>,
) -> Element<'a, Message> {
    let mono = Font::MONOSPACE;
    let spans: Vec<Span<'a, Link>> = match lines {
        Some(lines) => {
            let mut spans = Vec::new();
            for (i, line) in lines.iter().enumerate() {
                if i > 0 {
                    spans.push(span("\n").font(mono));
                }
                for (class, piece) in line {
                    spans.push(
                        span(piece.as_str())
                            .font(mono)
                            .color(token_color(*class, ctx.palette)),
                    );
                }
            }
            spans
        }
        None => vec![span(source).font(mono)],
    };
    let code: Rich<'a, Link, Message> = rich_text(spans)
        .wrapping(Wrapping::None)
        .size(14)
        .on_link_click(link_message);
    container(
        scrollable(container(code).padding(8)).direction(Direction::Horizontal(Scrollbar::new())),
    )
    .width(Fill)
    .style(move |_: &Theme| {
        container::Style::default()
            .background(ctx.palette.background.weak.color)
            .border(iced::border::rounded(4))
    })
    .into()
}

/// A paragraph-like run of inlines. Ready custom emoji become images, so the
/// run splits into text segments inside a wrapping row.
fn inline_content<'a>(
    inlines: &'a [Inline],
    ctx: Ctx<'a>,
    size: f32,
    weight: Option<Weight>,
) -> Element<'a, Message> {
    let make = |spans: Vec<Span<'a, Link>>| -> Element<'a, Message> {
        rich_text(spans)
            .size(size)
            .on_link_click(link_message)
            .into()
    };
    let mut segments: Vec<Element<'a, Message>> = Vec::new();
    let mut spans: Vec<Span<'a, Link>> = Vec::new();
    for inline in inlines {
        if let InlineKind::Emoji(EmojiRef::Custom { id, .. }) = &inline.kind
            && let Some(handle) = ctx.images.get(&MediaKey::Emoji(id.clone()))
        {
            if !spans.is_empty() {
                segments.push(make(std::mem::take(&mut spans)));
            }
            let side = ctx.emoji_size();
            segments.push(
                image(handle.clone())
                    .width(side)
                    .height(side)
                    .content_fit(ContentFit::Contain)
                    .into(),
            );
            continue;
        }
        spans.push(inline_span(inline, ctx, weight));
    }
    if segments.is_empty() {
        return make(spans);
    }
    if !spans.is_empty() {
        segments.push(make(spans));
    }
    Row::with_children(segments)
        .align_y(alignment::Vertical::Center)
        .wrap()
        .into()
}

fn inline_span<'a>(inline: &'a Inline, ctx: Ctx<'a>, weight: Option<Weight>) -> Span<'a, Link> {
    let p = ctx.palette;
    let bold = inline.style.bold || weight.is_some();
    let mut s: Span<'a, Link> = span(inline.text.as_str())
        .font(font(bold, inline.style.italic))
        .strikethrough(inline.style.strike);
    match &inline.kind {
        InlineKind::Plain | InlineKind::Emoji(_) => {}
        InlineKind::LineBreak => s = span("\n"),
        InlineKind::Code => {
            s = s
                .font(Font {
                    weight: if bold { Weight::Bold } else { Weight::Normal },
                    ..Font::MONOSPACE
                })
                .background(p.background.weak.color)
                .padding([0, 3]);
        }
        InlineKind::Link(url) => {
            if safe_link(url) {
                s = s
                    .color(p.primary.base.color)
                    .underline(true)
                    .link(Link::Url(url.to_string()));
            }
        }
        InlineKind::Mention { name, special } => {
            s = s.color(p.primary.base.color);
            if highlights_mention(name, *special, &ctx.vm.me_username) {
                s = s.background(p.warning.weak.color).padding([0, 2]);
            }
        }
        InlineKind::ChannelLink(name) => {
            s = s
                .color(p.primary.base.color)
                .link(Link::Channel(name.clone()));
        }
    }
    s
}

/// `@here`-style mentions and the user's own, whatever the case.
pub fn highlights_mention(name: &str, special: bool, me: &str) -> bool {
    special || (!me.is_empty() && name.eq_ignore_ascii_case(me))
}

fn placeholder<'a>(w: f32, h: f32, label: &'a str, ctx: Ctx<'a>) -> Element<'a, Message> {
    let label: Element<'a, Message> = if label.is_empty() {
        Space::new().into()
    } else {
        text(label).size(13).style(text::secondary).into()
    };
    container(label)
        .width(w)
        .height(h)
        .center_x(w)
        .center_y(h)
        .style(move |_: &Theme| {
            container::Style::default()
                .background(ctx.palette.background.weak.color)
                .border(iced::border::rounded(4))
        })
        .into()
}

/// A fixed-size box for an image: placeholder until `Ready`, then the image.
fn image_box<'a>(img: &'a ImageRef, label: &'a str, ctx: Ctx<'a>) -> Element<'a, Message> {
    let state = ctx.vm.media.get(&img.key);
    let (w, h) = match state {
        Some(MediaState::Ready(done)) => fit(done.width, done.height),
        _ => fit(img.width, img.height),
    };
    let handle = match state {
        Some(MediaState::Ready(_)) => ctx.images.get(&img.key),
        _ => None,
    };
    let Some(handle) = handle else {
        let text = if matches!(state, Some(MediaState::Failed)) {
            label
        } else {
            ""
        };
        return placeholder(w, h, text, ctx);
    };
    let pic = image(handle.clone())
        .width(w)
        .height(h)
        .content_fit(ContentFit::Contain);
    match img.link.as_deref().filter(|l| safe_link(l)) {
        Some(url) => button(pic)
            .padding(0)
            .style(button::text)
            .on_press(Message::LinkClicked(url.to_string()))
            .into(),
        None => pic.into(),
    }
}

fn file_view<'a>(file: &'a FileItem, ctx: Ctx<'a>) -> Element<'a, Message> {
    match &file.image {
        Some(img) => image_box(img, &file.name, ctx),
        None => text(format!("📄 {} · {}", file.name, human_size(file.size)))
            .style(text::secondary)
            .into(),
    }
}

/// The bar colour from the ingest-normalised `#rrggbb`.
pub fn bar_rgb(color: Option<&str>) -> Option<Color> {
    let v = color
        .and_then(|c| c.strip_prefix('#'))
        .filter(|c| c.len() == 6)
        .and_then(|c| u32::from_str_radix(c, 16).ok())?;
    Some(Color::from_rgb8((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

fn attachment_color(color: Option<&str>, ctx: Ctx<'_>) -> Color {
    bar_rgb(color).unwrap_or(ctx.palette.background.strong.color)
}

fn attachment_view<'a>(a: &'a Attachment, ctx: Ctx<'a>) -> Element<'a, Message> {
    let bar_color = attachment_color(a.color.as_deref(), ctx);
    let bar = container(Space::new())
        .width(4)
        .height(Fill)
        .style(move |_: &Theme| container::Style::default().background(bar_color));

    let mut col = column![].spacing(4);
    if !a.pretext.is_empty() {
        col = col.push(blocks(&a.pretext, ctx));
    }
    if !a.author_name.is_empty() {
        col = col.push(text(a.author_name.as_str()).size(13).style(text::secondary));
    }
    if !a.title.is_empty() {
        let title = span::<Link, Font>(a.title.as_str()).font(font(true, false));
        let title = match a.title_link.as_deref().filter(|l| safe_link(l)) {
            Some(url) => title
                .color(ctx.palette.primary.base.color)
                .underline(true)
                .link(Link::Url(url.to_string())),
            None => title,
        };
        col = col.push(rich_text(vec![title]).on_link_click(link_message));
    }
    if !a.text.is_empty() {
        col = col.push(blocks(&a.text, ctx));
    }
    col = col.extend(fields(&a.fields, ctx));
    if let Some(img) = &a.image {
        col = col.push(image_box(img, "image", ctx));
    }
    if !a.footer.is_empty() {
        col = col.push(text(a.footer.as_str()).size(12).style(text::secondary));
    }
    if !a.actions.is_empty() {
        // Inert: no `on_press`, so the buttons render disabled.
        let buttons = a.actions.iter().map(|label| {
            button(text(label.as_str()).size(13))
                .style(button::secondary)
                .into()
        });
        col = col.push(row(buttons).spacing(6));
    }
    container(row![bar, container(col).padding([2, 10])].spacing(0))
        .max_width(520)
        .style(move |_: &Theme| {
            container::Style::default()
                .background(ctx.palette.background.weak.color)
                .border(Border {
                    radius: 4.0.into(),
                    ..Border::default()
                })
        })
        .into()
}

/// Short fields go two to a row; a long field takes a row of its own.
fn fields<'a>(list: &'a [AttachmentField], ctx: Ctx<'a>) -> Vec<Element<'a, Message>> {
    let cell = |f: &'a AttachmentField| -> Element<'a, Message> {
        column![
            text(f.title.as_str()).size(13).font(font(true, false)),
            blocks(&f.value, ctx)
        ]
        .width(Fill)
        .into()
    };
    let mut out = Vec::new();
    let mut pending: Option<&'a AttachmentField> = None;
    for f in list {
        if !f.short {
            if let Some(p) = pending.take() {
                out.push(row![cell(p), Space::new().width(Fill)].spacing(12).into());
            }
            out.push(cell(f));
        } else if let Some(p) = pending.take() {
            out.push(row![cell(p), cell(f)].spacing(12).into());
        } else {
            pending = Some(f);
        }
    }
    if let Some(p) = pending {
        out.push(row![cell(p), Space::new().width(Fill)].spacing(12).into());
    }
    out
}

#[cfg(test)]
mod tests;
