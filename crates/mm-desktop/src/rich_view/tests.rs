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
fn plain_tokens_use_the_text_colour() {
    let p = Extended::generate(iced::theme::Palette::LIGHT);
    assert_eq!(token_color(TokenClass::Plain, &p), p.background.base.text);
    assert_eq!(
        token_color(TokenClass::Punctuation, &p),
        p.background.base.text
    );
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
        source: String::new(),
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
        media: vec![],
    };
    let post = PostItem {
        id: "p".into(),
        author: "a".into(),
        create_at: 0,
        body: Arc::new(rich),
        continuation: false,
        is_system: false,
        root_id: String::new(),
        thread: None,
        reply_to: None,
        reactions: Vec::new(),
        edited: false,
        can_edit: false,
        can_delete: false,
        reply_count: 0,
        reaction_media: Vec::new(),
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
        reply_mode: mm_core::ReplyMode::Inline,
        reply_mode_scope: mm_core::ModeScope::ThisApp,
        thread_pane: None,
        threads_view: None,
        threads_entry: None,
        typing: None,
        quick_reactions: Vec::new(),
        recent_emoji: Vec::new(),
        custom_emoji: Default::default(),
    };
    let file_key = MediaKey::External("https://i.example/f.png".into());
    let mut post = post;
    {
        let rich = Arc::make_mut(&mut post.body);
        if let Some(FileItem {
            image: Some(img), ..
        }) = rich.files.get_mut(1)
        {
            img.key = file_key.clone();
        }
    }
    let kinds: Vec<&str> = post.body.blocks.iter().map(block_kind).collect();
    for kind in [
        "heading",
        "paragraph",
        "quote",
        "list",
        "code",
        "table",
        "rule",
        "image",
    ] {
        assert!(kinds.contains(&kind), "the post has no {kind} block");
    }
    // Every media state an image can be in: absent, loading, ready (with a
    // handle) and failed.
    let states = [
        vec![],
        vec![
            (img_key(&post), MediaState::Loading),
            (file_key.clone(), MediaState::Loading),
        ],
        vec![
            (img_key(&post), ready(2, 2)),
            (file_key.clone(), MediaState::Failed),
        ],
    ];
    for theme in [iced::Theme::Dark, iced::Theme::Light] {
        for media in &states {
            let vm = mm_core::ViewModel {
                media: Arc::new(media.iter().cloned().collect()),
                ..vm.clone()
            };
            let mut handles = ImageHandles::default();
            handles.refresh(&vm.media);
            // The whole post, then each block on its own.
            let _ = post_body(&post, &vm, &handles, &theme);
            for i in 0..post.body.blocks.len() {
                let mut one = post.clone();
                Arc::make_mut(&mut one.body).blocks = vec![post.body.blocks[i].clone()];
                let _ = post_body(&one, &vm, &handles, &theme);
            }
        }
    }
}

fn img_key(post: &mm_core::PostItem) -> MediaKey {
    post.body.images[0].key.clone()
}

/// A name for each top-level block kind, so the smoke test can say which
/// kinds its post covers.
fn block_kind(b: &Block) -> &'static str {
    match b {
        Block::Heading { .. } => "heading",
        Block::Paragraph(_) => "paragraph",
        Block::Quote(_) => "quote",
        Block::List { .. } => "list",
        Block::Code { .. } => "code",
        Block::Table { .. } => "table",
        Block::Rule => "rule",
        Block::Image { .. } => "image",
    }
}

#[test]
fn token_colors_contrast_with_the_code_background() {
    for theme in [Theme::Light, Theme::Dark] {
        let p = theme.extended_palette();
        for class in [
            TokenClass::Keyword,
            TokenClass::String,
            TokenClass::Comment,
            TokenClass::Number,
            TokenClass::Type,
            TokenClass::Function,
            TokenClass::Punctuation,
            TokenClass::Plain,
        ] {
            let ratio = contrast(token_color(class, p), p.background.weak.color);
            assert!(ratio >= 3.0, "{theme:?} {class:?}: {ratio:.2}");
        }
    }
}

#[test]
fn own_mention_is_case_insensitive() {
    assert!(highlights_mention("alice", false, "Alice"));
    assert!(highlights_mention("ALICE", false, "alice"));
    assert!(highlights_mention("bob", true, "alice"));
    assert!(!highlights_mention("bob", false, "alice"));
    assert!(!highlights_mention("alice", false, ""));
}

#[test]
fn attachment_bar_uses_normalised_color() {
    assert_eq!(bar_rgb(Some("#ff0000")), Some(Color::from_rgb8(255, 0, 0)));
    assert_eq!(
        bar_rgb(Some("#2eb886")),
        Some(Color::from_rgb8(0x2e, 0xb8, 0x86))
    );
    assert_eq!(bar_rgb(Some("#f00")), None);
    assert_eq!(bar_rgb(None), None);
}

#[test]
fn attachment_images_render_inside_the_attachment_only() {
    use mm_core::{Attachment, ImageRef, RichPost};
    let ext = |u: &str| ImageRef {
        key: MediaKey::External(u.into()),
        width: 0,
        height: 0,
        link: Some(u.into()),
    };
    let img_block = |u: &str| Block::Image {
        url: u.into(),
        alt: String::new(),
    };
    let rich = RichPost {
        source: String::new(),
        blocks: vec![img_block("https://e/body.png")],
        jumbo: false,
        images: vec![
            ext("https://e/body.png"),
            ext("https://e/att.png"),
            ext("https://e/embed.png"),
        ],
        attachments: vec![Attachment {
            color: None,
            pretext: vec![],
            author_name: String::new(),
            title: String::new(),
            title_link: None,
            text: vec![img_block("https://e/att.png")],
            fields: vec![],
            image: None,
            thumb: None,
            footer: String::new(),
            actions: vec![],
        }],
        files: vec![],
        media: vec![],
    };
    let loose: Vec<_> = loose_images(&rich).map(|i| &i.key).collect();
    assert_eq!(loose, [&MediaKey::External("https://e/embed.png".into())]);
}
