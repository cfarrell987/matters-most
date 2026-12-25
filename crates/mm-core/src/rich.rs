//! Assembles a post into its immutable, ready-to-render form. Done once, when
//! the store ingests the post.

use mm_api::{FileInfo, Post};
use serde_json::Value;

use crate::highlight::highlight_blocks;
use crate::markdown::{
    Block, EmojiRef, Inline, InlineKind, ParseContext, allowed_link, jumbo_emoji, parse_markdown,
};

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MediaKey {
    FilePreview(String),
    Emoji(String),
    External(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRef {
    pub key: MediaKey,
    /// The server's dimensions; `0` when unknown.
    pub width: u32,
    pub height: u32,
    /// URL to open on click: external images only.
    pub link: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentField {
    pub title: String,
    pub value: Vec<Block>,
    pub short: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    /// Normalised to `#rrggbb`.
    pub color: Option<String>,
    pub pretext: Vec<Block>,
    pub author_name: String,
    pub title: String,
    pub title_link: Option<String>,
    pub text: Vec<Block>,
    pub fields: Vec<AttachmentField>,
    pub image: Option<ImageRef>,
    pub thumb: Option<ImageRef>,
    pub footer: String,
    /// Button and menu labels; rendered inert.
    pub actions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileItem {
    pub name: String,
    pub size: i64,
    pub image: Option<ImageRef>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RichPost {
    /// The post's raw text, for the inline editor.
    pub source: String,
    pub blocks: Vec<Block>,
    pub jumbo: bool,
    /// `Block::Image` URLs plus the first image embed. A `Block::Image` also
    /// stays in `blocks`; the renderer finds it here by URL.
    pub images: Vec<ImageRef>,
    pub attachments: Vec<Attachment>,
    pub files: Vec<FileItem>,
    /// Every key the post can show, from `media_keys`; computed once here.
    pub media: Vec<MediaKey>,
}

static NULL: Value = Value::Null;

pub fn rich_post(post: &Post) -> RichPost {
    if post.kind.starts_with("system_") {
        return RichPost {
            source: post.message.clone(),
            blocks: vec![Block::Paragraph(vec![Inline {
                text: post.message.clone(),
                style: Default::default(),
                kind: InlineKind::Plain,
            }])],
            jumbo: false,
            images: Vec::new(),
            attachments: Vec::new(),
            files: Vec::new(),
            media: Vec::new(),
        };
    }
    let ctx = ParseContext {
        custom_emoji: &post.metadata.emojis,
        channel_mentions: post.props.get("channel_mentions").unwrap_or(&NULL),
    };
    let parse = |text: &str| {
        let mut blocks = parse_markdown(text, &ctx);
        highlight_blocks(&mut blocks);
        blocks
    };
    let blocks = parse(&post.message);
    let jumbo = jumbo_emoji(&blocks);

    let dims = |url: &str| {
        post.metadata
            .images
            .get(url)
            .map_or((0, 0), |i| (i.width, i.height))
    };
    let external = |url: &str| {
        let (width, height) = dims(url);
        ImageRef {
            key: MediaKey::External(url.to_string()),
            width,
            height,
            link: Some(url.to_string()),
        }
    };

    let attachments: Vec<Attachment> = post
        .props
        .get("attachments")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_object)
                .map(|obj| attachment(obj, &parse, &external))
                .collect()
        })
        .unwrap_or_default();

    let mut urls = Vec::new();
    collect_image_urls(&blocks, &mut urls);
    if let Some(embed) = post.metadata.embeds.iter().find(|e| e.kind == "image") {
        urls.push(embed.url.clone());
    }
    // Markdown images inside attachments render like the post's own.
    for a in &attachments {
        collect_image_urls(&a.pretext, &mut urls);
        collect_image_urls(&a.text, &mut urls);
        for f in &a.fields {
            collect_image_urls(&f.value, &mut urls);
        }
    }
    let mut images: Vec<ImageRef> = Vec::new();
    for url in urls {
        let image = external(&url);
        if !images.iter().any(|i| i.key == image.key) {
            images.push(image);
        }
    }

    let mut rich = RichPost {
        source: post.message.clone(),
        blocks,
        jumbo,
        images,
        attachments,
        files: post.metadata.files.iter().map(file_item).collect(),
        media: Vec::new(),
    };
    rich.media = media_keys(&rich);
    rich
}

fn file_item(f: &FileInfo) -> FileItem {
    let ext = f.extension.to_ascii_lowercase();
    // The server renders a preview only when it says so.
    let is_image = f.has_preview_image
        && f.mime_type.starts_with("image/")
        && ext != "svg"
        && ext != "psd"
        && f.width > 0;
    FileItem {
        name: f.name.clone(),
        size: f.size,
        image: is_image.then(|| ImageRef {
            key: MediaKey::FilePreview(f.id.clone()),
            width: f.width,
            height: f.height,
            link: None,
        }),
    }
}

fn attachment(
    obj: &serde_json::Map<String, Value>,
    parse: &dyn Fn(&str) -> Vec<Block>,
    external: &dyn Fn(&str) -> ImageRef,
) -> Attachment {
    let s = |key: &str| obj.get(key).and_then(Value::as_str).unwrap_or_default();
    let opt = |key: &str| Some(s(key)).filter(|v| !v.is_empty());
    let fields = obj
        .get("fields")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_object)
                .map(|f| {
                    let value = match f.get("value") {
                        None | Some(Value::Null) => String::new(),
                        Some(Value::String(v)) => v.clone(),
                        Some(other) => other.to_string(),
                    };
                    AttachmentField {
                        title: f
                            .get("title")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        value: parse(&value),
                        short: f.get("short").and_then(Value::as_bool).unwrap_or(false),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let actions = obj
        .get("actions")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|a| a.get("name").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    Attachment {
        color: normalise_color(s("color")),
        pretext: parse(s("pretext")),
        author_name: s("author_name").to_string(),
        title: s("title").to_string(),
        // The view checks again; this keeps a bad link out of the store.
        title_link: opt("title_link")
            .filter(|l| allowed_link(l))
            .map(str::to_string),
        text: parse(s("text")),
        fields,
        image: opt("image_url").map(external),
        thumb: opt("thumb_url").map(external),
        footer: s("footer").to_string(),
        actions,
    }
}

fn normalise_color(raw: &str) -> Option<String> {
    match raw {
        "good" => Some("#2eb886".into()),
        "warning" => Some("#daa038".into()),
        "danger" => Some("#a30200".into()),
        _ => {
            let hex = raw.strip_prefix('#')?.to_ascii_lowercase();
            if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            match hex.len() {
                6 => Some(format!("#{hex}")),
                // `#f00` is `#ff0000`.
                3 => Some(hex.chars().fold(String::from("#"), |mut out, c| {
                    out.extend([c, c]);
                    out
                })),
                _ => None,
            }
        }
    }
}

fn collect_image_urls(blocks: &[Block], out: &mut Vec<String>) {
    for block in blocks {
        match block {
            Block::Image { url, .. } => out.push(url.clone()),
            Block::Quote(inner) => collect_image_urls(inner, out),
            Block::List { items, .. } => {
                for item in items {
                    collect_image_urls(&item.blocks, out);
                }
            }
            _ => {}
        }
    }
}

fn collect_emoji(blocks: &[Block], out: &mut Vec<MediaKey>) {
    let inlines = |list: &[Inline], out: &mut Vec<MediaKey>| {
        for i in list {
            if let InlineKind::Emoji(EmojiRef::Custom { id, .. }) = &i.kind {
                out.push(MediaKey::Emoji(id.clone()));
            }
        }
    };
    for block in blocks {
        match block {
            Block::Paragraph(list) | Block::Heading { inlines: list, .. } => inlines(list, out),
            Block::Quote(inner) => collect_emoji(inner, out),
            Block::List { items, .. } => {
                for item in items {
                    collect_emoji(&item.blocks, out);
                }
            }
            Block::Table { header, rows, .. } => {
                for cell in header.iter().chain(rows.iter().flatten()) {
                    inlines(cell, out);
                }
            }
            _ => {}
        }
    }
}

/// Every media key the post can show, without duplicates. Thumbnails are
/// not rendered, so they are not listed.
pub fn media_keys(post: &RichPost) -> Vec<MediaKey> {
    let mut keys: Vec<MediaKey> = post.images.iter().map(|i| i.key.clone()).collect();
    keys.extend(
        post.files
            .iter()
            .filter_map(|f| f.image.as_ref())
            .map(|i| i.key.clone()),
    );
    for a in &post.attachments {
        keys.extend(a.image.iter().map(|i| i.key.clone()));
        collect_emoji(&a.pretext, &mut keys);
        collect_emoji(&a.text, &mut keys);
        for f in &a.fields {
            collect_emoji(&f.value, &mut keys);
        }
    }
    collect_emoji(&post.blocks, &mut keys);
    let mut seen = std::collections::HashSet::new();
    keys.retain(|k| seen.insert(k.clone()));
    keys
}

#[cfg(test)]
mod tests;
