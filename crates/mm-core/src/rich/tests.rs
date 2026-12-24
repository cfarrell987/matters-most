use super::*;
use crate::markdown::{Block, EmojiRef, InlineKind};
use mm_api::{FileInfo, Post};
use serde_json::json;

fn fixture(json: &str) -> Post {
    serde_json::from_str(json).unwrap()
}

fn all_inlines(blocks: &[Block]) -> Vec<&Inline> {
    let mut out = Vec::new();
    for b in blocks {
        if let Block::Paragraph(l) | Block::Heading { inlines: l, .. } = b {
            out.extend(l.iter());
        }
    }
    out
}

#[test]
fn rich_post_from_fixture() {
    let rich = rich_post(&fixture(include_str!(
        "../../../mm-api/tests/fixtures/post_rich.json"
    )));
    assert_eq!(rich.files.len(), 1);
    let image = rich.files[0].image.as_ref().unwrap();
    assert_eq!(
        image.key,
        MediaKey::FilePreview("9y5chtg1cf8jp8xxibwwbz9uic".into())
    );
    assert_eq!((image.width, image.height), (64, 48));

    assert_eq!(rich.attachments.len(), 1);
    let a = &rich.attachments[0];
    assert_eq!(a.color.as_deref(), Some("#ff0000"));
    assert_eq!(a.title, "Title");
    assert_eq!(a.title_link.as_deref(), Some("https://example.com"));
    assert_eq!(a.fields.len(), 1);
    assert_eq!(a.fields[0].title, "F1");
    assert!(a.fields[0].short);
    assert_eq!(a.actions, ["Click"]);
    assert!(!a.pretext.is_empty() && !a.text.is_empty());

    let inlines = all_inlines(&rich.blocks);
    let has = |f: &dyn Fn(&InlineKind) -> bool| inlines.iter().any(|i| f(&i.kind));
    assert!(has(
        &|k| matches!(k, InlineKind::Mention { name, .. } if name == "alice")
    ));
    assert!(has(
        &|k| matches!(k, InlineKind::ChannelLink(n) if n == "town-square")
    ));
    assert!(has(&|k| matches!(
        k,
        InlineKind::Emoji(EmojiRef::Unicode(_))
    )));
    assert!(has(
        &|k| matches!(k, InlineKind::Emoji(EmojiRef::Custom { name, .. }) if name == "redsq")
    ));
    assert!(rich.blocks.iter().any(|b| matches!(
        b,
        Block::Code { lang: Some(l), lines: Some(_), .. } if l == "rust"
    )));
    assert!(!rich.jumbo);
}

#[test]
fn image_link_fixture_makes_external_image() {
    let rich = rich_post(&fixture(include_str!(
        "../../../mm-api/tests/fixtures/post_image_link.json"
    )));
    let url =
        "https://upload.wikimedia.org/wikipedia/commons/4/47/PNG_transparency_demonstration_1.png";
    assert_eq!(
        rich.images,
        [ImageRef {
            key: MediaKey::External(url.into()),
            width: 800,
            height: 600,
            link: Some(url.into()),
        }]
    );
}

#[test]
fn system_post_is_plain_text() {
    let rich = rich_post(&fixture(include_str!(
        "../../../mm-api/tests/fixtures/post_system_header.json"
    )));
    assert_eq!(rich.blocks.len(), 1);
    let Block::Paragraph(l) = &rich.blocks[0] else {
        panic!("not a paragraph")
    };
    assert_eq!(l.len(), 1);
    assert_eq!(l[0].text, "admin updated the channel header to: new header");
    assert_eq!(l[0].kind, InlineKind::Plain);
    assert!(rich.images.is_empty() && rich.attachments.is_empty() && rich.files.is_empty());
}

fn with_attachments(att: serde_json::Value) -> RichPost {
    rich_post(&Post {
        props: json!({ "attachments": att }),
        ..Default::default()
    })
}

#[test]
fn attachment_named_colors_and_bad_color() {
    let rich = with_attachments(json!([
        {"color": "good"}, {"color": "warning"}, {"color": "danger"},
        {"color": "#ABCDEF"}, {"color": "blue"}, {"color": "#12"}, {"color": 5},
        "not an object", 7
    ]));
    let colors: Vec<_> = rich.attachments.iter().map(|a| a.color.clone()).collect();
    assert_eq!(
        colors,
        [
            Some("#2eb886".into()),
            Some("#daa038".into()),
            Some("#a30200".into()),
            Some("#abcdef".into()),
            None,
            None,
            None
        ]
    );
}

#[test]
fn non_string_field_value_stringified() {
    let rich = with_attachments(json!([{"fields": [{"title": "n", "value": 3}]}]));
    let Block::Paragraph(l) = &rich.attachments[0].fields[0].value[0] else {
        panic!("not a paragraph")
    };
    assert_eq!(l[0].text, "3");
}

fn file(id: &str, ext: &str, mime: &str, w: u32) -> FileInfo {
    FileInfo {
        id: id.into(),
        name: format!("f.{ext}"),
        extension: ext.into(),
        mime_type: mime.into(),
        size: 10,
        width: w,
        height: w,
        has_preview_image: true,
    }
}

#[test]
fn svg_file_is_placeholder_only() {
    let mut post = Post::default();
    post.metadata.files = vec![
        file("a", "svg", "image/svg+xml", 10),
        file("b", "psd", "image/vnd.adobe.photoshop", 10),
        file("c", "png", "image/png", 0),
        file("d", "txt", "text/plain", 0),
        file("e", "png", "image/png", 5),
        // The server made no preview for it.
        FileInfo {
            has_preview_image: false,
            ..file("g", "png", "image/png", 5)
        },
    ];
    let rich = rich_post(&post);
    let has_image: Vec<bool> = rich.files.iter().map(|f| f.image.is_some()).collect();
    assert_eq!(has_image, [false, false, false, false, true, false]);
}

#[test]
fn media_keys_lists_all() {
    let mut post = Post {
        message: "![x](https://e.com/i.png) :redsq: :redsq:".into(),
        props: json!({"attachments": [{
            "image_url": "https://e.com/a.png",
            "thumb_url": "https://e.com/t.png",
            "text": ":redsq: :other:"
        }]}),
        ..Default::default()
    };
    post.metadata.emojis = vec![
        mm_api::CustomEmoji {
            id: "e1".into(),
            name: "redsq".into(),
        },
        mm_api::CustomEmoji {
            id: "e2".into(),
            name: "other".into(),
        },
    ];
    post.metadata.files = vec![file("f1", "png", "image/png", 4)];
    let rich = rich_post(&post);
    // Computed once at ingest.
    assert_eq!(rich.media, media_keys(&rich));
    // The thumbnail is kept but never rendered, so never fetched.
    assert!(rich.attachments[0].thumb.is_some());
    assert_eq!(
        rich.media,
        [
            MediaKey::External("https://e.com/i.png".into()),
            MediaKey::FilePreview("f1".into()),
            MediaKey::External("https://e.com/a.png".into()),
            MediaKey::Emoji("e1".into()),
            MediaKey::Emoji("e2".into()),
        ]
    );
}

#[test]
fn attachment_markdown_images_have_media() {
    let rich = with_attachments(json!([{
        "pretext": "![p](https://e.com/p.png)",
        "text": "see ![t](https://e.com/t.png)",
        "fields": [{"title": "f", "value": "![f](https://e.com/f.png)"}]
    }]));
    let a = &rich.attachments[0];
    assert!(matches!(&a.pretext[0], Block::Image { url, .. } if url == "https://e.com/p.png"));
    let urls = [
        "https://e.com/p.png",
        "https://e.com/t.png",
        "https://e.com/f.png",
    ];
    for url in urls {
        let key = MediaKey::External(url.into());
        assert!(
            rich.images.iter().any(|i| i.key == key),
            "{url} has no ImageRef"
        );
        assert!(rich.media.contains(&key), "{url} has no media key");
    }
}

#[test]
fn three_digit_hex_expands() {
    let rich = with_attachments(json!([
        {"color": "#f00"}, {"color": "#AbC"}, {"color": "#ff"}, {"color": "#ggg"}
    ]));
    let colors: Vec<_> = rich.attachments.iter().map(|a| a.color.clone()).collect();
    assert_eq!(
        colors,
        [Some("#ff0000".into()), Some("#aabbcc".into()), None, None]
    );
}

#[test]
fn title_link_filtered_at_ingest() {
    let rich = with_attachments(json!([
        {"title": "a", "title_link": "javascript:alert(1)"},
        {"title": "b", "title_link": "https://e.com/x"},
        {"title": "c", "title_link": "ftp://e.com/x"},
        {"title": "d", "title_link": "MAILTO:a@e.com"}
    ]));
    let links: Vec<_> = rich
        .attachments
        .iter()
        .map(|a| a.title_link.as_deref())
        .collect();
    assert_eq!(
        links,
        [None, Some("https://e.com/x"), None, Some("MAILTO:a@e.com")]
    );
}
