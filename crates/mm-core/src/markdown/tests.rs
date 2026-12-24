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

fn list_depth(b: &[Block]) -> usize {
    b.iter()
        .map(|blk| match blk {
            Block::List { items, .. } => {
                1 + items
                    .iter()
                    .map(|i| list_depth(&i.blocks))
                    .max()
                    .unwrap_or(0)
            }
            _ => 0,
        })
        .max()
        .unwrap_or(0)
}

fn count_text(b: &[Block], needle: &str) -> usize {
    b.iter()
        .map(|blk| match blk {
            Block::Paragraph(i) => i.iter().filter(|x| x.text == needle).count(),
            Block::List { items, .. } => items.iter().map(|i| count_text(&i.blocks, needle)).sum(),
            Block::Quote(inner) => count_text(inner, needle),
            _ => 0,
        })
        .sum()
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
    let b = parse(&nested);
    assert_eq!(list_depth(&b), 6);
    assert_eq!(count_text(&b, "x"), 50);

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
