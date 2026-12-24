//! Syntax highlighting into theme-independent [`TokenClass`]es.

use std::sync::LazyLock;

use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxSet};

use crate::markdown::{Block, TokenClass};

type Lines = Vec<Vec<(TokenClass, String)>>;

const MAX_BYTES: usize = 20_000;
const MAX_LINES: usize = 500;

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);

/// Scope prefix to class, checked against the innermost scope first.
static RULES: LazyLock<Vec<(Scope, TokenClass)>> = LazyLock::new(|| {
    [
        ("constant.numeric", TokenClass::Number),
        ("keyword", TokenClass::Keyword),
        ("storage", TokenClass::Keyword),
        ("entity.name.type", TokenClass::Type),
        ("support.type", TokenClass::Type),
        ("entity.name.class", TokenClass::Type),
        ("entity.name.function", TokenClass::Function),
        ("support.function", TokenClass::Function),
        ("punctuation", TokenClass::Punctuation),
    ]
    .into_iter()
    .map(|(s, c)| (Scope::new(s).expect("valid scope"), c))
    .collect()
});

static COMMENT: LazyLock<Scope> = LazyLock::new(|| Scope::new("comment").expect("valid scope"));
static STRING: LazyLock<Scope> = LazyLock::new(|| Scope::new("string").expect("valid scope"));

fn classify(stack: &ScopeStack) -> TokenClass {
    let scopes = stack.as_slice();
    // Comments and strings win over the punctuation nested inside them
    // (e.g. the `//` or quote marks), so a whole comment is one class.
    if scopes.iter().any(|s| COMMENT.is_prefix_of(*s)) {
        return TokenClass::Comment;
    }
    if scopes.iter().any(|s| STRING.is_prefix_of(*s)) {
        return TokenClass::String;
    }
    for scope in scopes.iter().rev() {
        if let Some((_, class)) = RULES.iter().find(|(p, _)| p.is_prefix_of(*scope)) {
            return *class;
        }
    }
    TokenClass::Plain
}

fn push(line: &mut Vec<(TokenClass, String)>, class: TokenClass, text: &str) {
    if text.is_empty() {
        return;
    }
    match line.last_mut() {
        Some((c, s)) if *c == class => s.push_str(text),
        _ => line.push((class, text.to_owned())),
    }
}

/// Highlight `text` as `lang`. `None` for unknown languages, blocks over
/// 20,000 bytes or 500 lines, or a parser error. Each returned line holds
/// its source line's tokens without the line terminator.
pub fn highlight(lang: &str, text: &str) -> Option<Lines> {
    if text.len() > MAX_BYTES || text.lines().count() > MAX_LINES {
        return None;
    }
    let set = &*SYNTAXES;
    let syntax = set.find_syntax_by_token(lang)?;
    let mut state = ParseState::new(syntax);
    let mut stack = ScopeStack::new();
    let mut out = Vec::new();
    for src in text.lines() {
        let with_nl = format!("{src}\n");
        let ops = state.parse_line(&with_nl, set).ok()?;
        let mut tokens = Vec::new();
        let mut pos = 0;
        for (at, op) in ops {
            let at = at.min(src.len());
            if at > pos {
                push(&mut tokens, classify(&stack), &src[pos..at]);
                pos = at;
            }
            stack.apply(&op).ok()?;
        }
        push(&mut tokens, classify(&stack), &src[pos..]);
        out.push(tokens);
    }
    Some(out)
}

/// Fill `lines` on every `Code` block, recursing into quotes and lists.
pub fn highlight_blocks(blocks: &mut [Block]) {
    for block in blocks {
        match block {
            Block::Code { lang, text, lines } => {
                *lines = lang.as_deref().and_then(|l| highlight(l, text));
            }
            Block::Quote(inner) => highlight_blocks(inner),
            Block::List { items, .. } => {
                for item in items {
                    highlight_blocks(&mut item.blocks);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::ListItem;

    fn flat(lines: &Lines) -> Vec<(TokenClass, &str)> {
        lines
            .iter()
            .flatten()
            .map(|(c, s)| (*c, s.as_str()))
            .collect()
    }

    #[test]
    fn rust_keyword_string_comment() {
        let l = highlight("rust", "fn main() { let s = \"x\"; // c }").unwrap();
        let t = flat(&l);
        assert!(t.contains(&(TokenClass::Keyword, "fn")));
        assert!(
            t.iter()
                .any(|(c, s)| *c == TokenClass::String && s.contains("\"x\""))
        );
        assert!(
            t.iter()
                .any(|(c, s)| *c == TokenClass::Comment && s.starts_with("//"))
        );
    }

    #[test]
    fn unknown_language_is_none() {
        assert!(highlight("nosuchlang", "x").is_none());
    }

    #[test]
    fn oversized_block_is_none() {
        let many_lines = "a\n".repeat(501);
        assert!(highlight("rust", &many_lines).is_none());
        let big = format!("// {}", "x".repeat(20_001));
        assert!(highlight("rust", &big).is_none());
        assert!(highlight("rust", &"a\n".repeat(500)).is_some());
    }

    #[test]
    fn lines_preserve_text() {
        let samples = [
            ("rust", "fn a() {\n    let x = 1; // hi\n}\n\nstruct S;"),
            ("py", "def f(x):\n    return \"s\" + str(x)  # c\n"),
            ("js", "const a = `t`;\nfunction g() { return 1 }\r\nlet z"),
        ];
        for (lang, src) in samples {
            let l = highlight(lang, src).unwrap();
            let src_lines: Vec<&str> = src.lines().collect();
            assert_eq!(l.len(), src_lines.len(), "{lang}");
            for (toks, line) in l.iter().zip(src_lines) {
                let joined: String = toks.iter().map(|(_, s)| s.as_str()).collect();
                assert_eq!(joined, line, "{lang}");
            }
        }
    }

    #[test]
    fn adjacent_same_class_tokens_are_merged() {
        let l = highlight("rust", "let a = 1;").unwrap();
        for line in &l {
            for w in line.windows(2) {
                assert_ne!(w[0].0, w[1].0);
            }
        }
    }

    fn code(lang: &str, text: &str) -> Block {
        Block::Code {
            lang: Some(lang.into()),
            text: text.into(),
            lines: None,
        }
    }

    #[test]
    fn highlight_blocks_recurses_into_quotes() {
        let mut blocks = vec![
            Block::Quote(vec![code("rust", "fn x() {}")]),
            Block::List {
                start: None,
                items: vec![ListItem {
                    task: None,
                    blocks: vec![code("rust", "let a = 1;")],
                }],
            },
            code("nosuchlang", "zzz"),
        ];
        highlight_blocks(&mut blocks);
        let Block::Quote(q) = &blocks[0] else {
            panic!()
        };
        assert!(matches!(&q[0], Block::Code { lines: Some(_), .. }));
        let Block::List { items, .. } = &blocks[1] else {
            panic!()
        };
        assert!(matches!(
            &items[0].blocks[0],
            Block::Code { lines: Some(_), .. }
        ));
        assert!(matches!(&blocks[2], Block::Code { lines: None, .. }));
    }
}
