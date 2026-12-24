use super::*;
use iced::theme::palette::Extended;
use mm_core::Image;

fn ready(w: u32, h: u32) -> MediaState {
    MediaState::Ready(Image {
        width: w,
        height: h,
        rgba: vec![0u8; (w * h * 4) as usize].into(),
    })
}

#[test]
fn fit_rules() {
    assert_eq!(fit(0, 0), (400.0, 225.0));
    assert_eq!(fit(0, 100), (400.0, 225.0));
    assert_eq!(fit(100, 50), (100.0, 50.0));
    assert_eq!(fit(800, 600), (400.0, 300.0));
    assert_eq!(fit(1600, 400), (400.0, 100.0));
    assert_eq!(fit(400, 1200), (100.0, 300.0));
}

#[test]
fn human_size_rules() {
    assert_eq!(human_size(0), "0 B");
    assert_eq!(human_size(139), "139 B");
    assert_eq!(human_size(1023), "1023 B");
    assert_eq!(human_size(1024), "1.0 KB");
    assert_eq!(human_size(1229), "1.2 KB");
    assert_eq!(human_size(3_565_158), "3.4 MB");
    assert_eq!(human_size(1 << 30), "1.0 GB");
    assert_eq!(human_size(-5), "0 B");
}

#[test]
fn safe_link_rules() {
    assert!(safe_link("http://a.example"));
    assert!(safe_link("https://a.example/x?y=1"));
    assert!(safe_link("HTTPS://A.EXAMPLE"));
    assert!(safe_link("mailto:a@b.co"));
    assert!(!safe_link("javascript:alert(1)"));
    assert!(!safe_link("file:///etc/passwd"));
    assert!(!safe_link("ftp://a"));
    assert!(!safe_link("data:text/html,x"));
    assert!(!safe_link("//a.example"));
    assert!(!safe_link(""));
    assert!(!safe_link("https://a b"));
}

#[test]
fn heading_sizes() {
    let sizes: Vec<f32> = (1..=6).map(heading_size).collect();
    assert_eq!(sizes, [24.0, 20.0, 18.0, 16.0, 15.0, 14.0]);
    assert_eq!(heading_size(0), 24.0);
    assert_eq!(heading_size(9), 14.0);
}

#[test]
fn token_colors_use_palette_slots() {
    let p = Extended::generate(iced::theme::Palette::LIGHT);
    assert_eq!(token_color(TokenClass::Keyword, &p), p.primary.strong.color);
    assert_eq!(token_color(TokenClass::String, &p), p.success.base.color);
    assert_eq!(token_color(TokenClass::Number, &p), p.warning.base.color);
    assert_eq!(token_color(TokenClass::Type, &p), p.primary.base.color);
    assert_eq!(token_color(TokenClass::Function, &p), p.danger.base.color);
    assert_eq!(token_color(TokenClass::Plain, &p), p.background.base.text);
    assert_eq!(
        token_color(TokenClass::Punctuation, &p),
        p.background.base.text
    );
    let c = token_color(TokenClass::Comment, &p);
    assert_eq!(c.a, 0.6);
    assert_eq!((c.r, c.g, c.b), {
        let t = p.background.strong.text;
        (t.r, t.g, t.b)
    });
}

#[test]
fn image_handles_reuse_unchanged_entries() {
    let a = MediaKey::External("a".into());
    let b = MediaKey::External("b".into());
    let mut media = HashMap::new();
    media.insert(a.clone(), ready(2, 2));
    media.insert(b.clone(), MediaState::Loading);
    media.insert(MediaKey::External("c".into()), MediaState::Failed);

    let mut handles = ImageHandles::default();
    handles.refresh(&media);
    assert_eq!(handles.len(), 1);
    let first = handles.get(&a).unwrap().clone();
    assert!(handles.get(&b).is_none());

    // Same snapshot: the handle (and its texture id) stays.
    handles.refresh(&media);
    assert_eq!(*handles.get(&a).unwrap(), first);

    // A new entry arrives; `a` keeps its handle.
    media.insert(b.clone(), ready(3, 3));
    handles.refresh(&media);
    assert_eq!(handles.len(), 2);
    assert_eq!(*handles.get(&a).unwrap(), first);

    // Same key, new bytes: a new handle.
    media.insert(a.clone(), ready(2, 2));
    handles.refresh(&media);
    assert_ne!(*handles.get(&a).unwrap(), first);

    // Gone from the snapshot: dropped.
    media.remove(&b);
    handles.refresh(&media);
    assert_eq!(handles.len(), 1);
    assert!(handles.get(&b).is_none());
}

#[test]
fn post_body_builds_every_block_kind() {
    use mm_core::markdown::{ParseContext, parse_markdown};
    use mm_core::{Attachment, AttachmentField, FileItem, ImageRef, PostItem, RichPost};

    let md = "# H\n\n**b** _i_ ~~s~~ `c` [l](https://x.example) [bad](javascript:x) @alice @here ~town :smile:\n\n\
              > quote\n\n- a\n- [x] b\n\n1. one\n\n```rust\nfn main() {}\n```\n\n```\nplain\n```\n\n\
              | a | b |\n|:-|-:|\n| 1 | 2 |\n| 3 |\n\n---\n\n![alt](https://i.example/p.png)";
    let ctx = ParseContext {
        custom_emoji: &[],
        channel_mentions: &serde_json::Value::Null,
    };
    let mut blocks = parse_markdown(md, &ctx);
    mm_core::highlight_blocks(&mut blocks);
    let img = ImageRef {
        key: MediaKey::External("https://i.example/p.png".into()),
        width: 0,
        height: 0,
        link: Some("https://i.example/p.png".into()),
    };
    let rich = RichPost {
        blocks,
        jumbo: false,
        images: vec![img.clone()],
        attachments: vec![Attachment {
            color: Some("#ff0000".into()),
            pretext: vec![],
            author_name: "bot".into(),
            title: "t".into(),
            title_link: Some("javascript:x".into()),
            text: vec![],
            fields: vec![
                AttachmentField {
                    title: "s1".into(),
                    value: vec![],
                    short: true,
                },
                AttachmentField {
                    title: "s2".into(),
                    value: vec![],
                    short: true,
                },
                AttachmentField {
                    title: "s3".into(),
                    value: vec![],
                    short: true,
                },
            ],
            image: Some(img.clone()),
            thumb: None,
            footer: "f".into(),
            actions: vec!["Go".into()],
        }],
        files: vec![
            FileItem {
                name: "a.zip".into(),
                size: 10,
                image: None,
            },
            FileItem {
                name: "p.png".into(),
                size: 10,
                image: Some(img),
            },
        ],
    };
    let post = PostItem {
        id: "p".into(),
        author: "a".into(),
        create_at: 0,
        body: Arc::new(rich),
        continuation: false,
        is_system: false,
        media: vec![],
    };
    let vm = mm_core::ViewModel {
        session: mm_core::SessionState::Starting,
        connection: mm_core::ConnState::Offline,
        teams: vec![],
        current_team: None,
        sections: vec![],
        last_server: None,
        open_channel: None,
        posts: vec![],
        error: None,
        media: Default::default(),
        me_username: "alice".into(),
    };
    let handles = ImageHandles::default();
    let theme = iced::Theme::Dark;
    let _ = post_body(&post, &vm, &handles, &theme);
}
