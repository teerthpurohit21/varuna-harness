//! HTML reduced to Markdown: headings and links survive, because a claim is cited by its link.

use std::sync::LazyLock;

use regex::{Captures, Regex};
use reqwest::Url;

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Document {
    pub title: Option<String>,
    pub text: String,
}

// shortcut: patterns, not a parser, so badly nested tags come out as plain text. Upgrade to an HTML
// parser when a page that matters reads wrongly.
fn pattern(source: &str) -> Regex {
    Regex::new(source).expect("constant pattern")
}

macro_rules! patterns {
    ($($name:ident = $source:expr;)*) => {
        $(static $name: LazyLock<Regex> = LazyLock::new(|| pattern($source));)*
    };
}

patterns! {
    TITLE = r"(?is)<title\b[^>]*>(.*?)</title\s*>";
    DROPPED = r"(?is)<!--.*?-->|<(script|style|noscript|svg|head)\b[^>]*>.*?</(script|style|noscript|svg|head)\s*>";
    CODE_BLOCK = r"(?is)<pre\b[^>]*>(.*?)</pre\s*>";
    CODE = r"(?is)<code\b[^>]*>(.*?)</code\s*>";
    HEADING = r"(?is)<h([1-6])\b[^>]*>(.*?)</h[1-6]\s*>";
    LINK = r#"(?is)<a\b[^>]*?\bhref\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))[^>]*>(.*?)</a\s*>"#;
    ITEM = r"(?i)<li\b[^>]*>";
    STRONG = r"(?i)</?(strong|b)\b[^>]*>";
    EMPHASIS = r"(?i)</?(em|i)\b[^>]*>";
    LINE_BREAK = r"(?i)</?(p|div|br|ul|ol|tr|table|blockquote|section|article|header|footer|nav)\b[^>]*>";
    TAG = r"<[^>]*>";
    ENTITY = r"&(#x?[0-9a-fA-F]+|amp|lt|gt|quot|apos|nbsp);";
    SPACES = r"[ \t]+";
    LINE_EDGE = r"(?m)^ | $";
    BLANK_LINES = r"\n\s*\n+";
    WHITESPACE = r"\s+";
    KEPT = r"\x00(\d+)\x00";
}

/// Marks where a kept piece goes back in. A page cannot write it: NUL is removed from what it sent.
const MARK: char = '\0';

/// Pieces that the later passes must not touch: code, and the address of a link.
#[derive(Default)]
struct Kept(Vec<String>);

impl Kept {
    fn hold(&mut self, piece: String) -> String {
        self.0.push(piece);
        format!("{MARK}{}{MARK}", self.0.len() - 1)
    }

    fn put_back(&self, text: &str) -> String {
        let piece = |found: &Captures| {
            let place: Option<usize> = found[1].parse().ok();
            place
                .and_then(|place| self.0.get(place))
                .cloned()
                .unwrap_or_default()
        };
        KEPT.replace_all(text, piece).into_owned()
    }
}

pub(super) fn from_html(html: &str, base: &Url) -> Document {
    let html = html.replace(MARK, "");
    let title = TITLE
        .captures(&html)
        .map(|found| one_line(&decoded(&found[1])))
        .filter(|title| !title.is_empty());

    let mut kept = Kept::default();
    let text = DROPPED.replace_all(&html, " ");
    let text = CODE_BLOCK.replace_all(&text, |found: &Captures| {
        let code = decoded(&TAG.replace_all(&found[1], ""));
        let fenced = format!("```\n{}\n```", code.trim_matches('\n'));
        format!("\n\n{}\n\n", kept.hold(fenced))
    });
    let text = CODE.replace_all(&text, "`$1`");
    let text = HEADING.replace_all(&text, |found: &Captures| {
        let level: usize = found[1].parse().unwrap_or(1);
        format!("\n\n{} {}\n\n", "#".repeat(level), one_line(&found[2]))
    });
    let text = LINK.replace_all(&text, |found: &Captures| link(found, base, &mut kept));
    let text = ITEM.replace_all(&text, "\n- ");
    let text = STRONG.replace_all(&text, "**");
    let text = EMPHASIS.replace_all(&text, "*");
    let text = LINE_BREAK.replace_all(&text, "\n");
    let text = TAG.replace_all(&text, "");
    let text = decoded(&text);
    let text = SPACES.replace_all(&text, " ");
    let text = LINE_EDGE.replace_all(&text, "");
    let text = BLANK_LINES.replace_all(&text, "\n\n");

    Document {
        title,
        text: kept.put_back(text.trim()),
    }
}

fn link(found: &Captures, base: &Url, kept: &mut Kept) -> String {
    let label = one_line(&found[4]);
    let href = found.get(1).or(found.get(2)).or(found.get(3));
    let address = href
        .and_then(|href| base.join(decoded(href.as_str()).trim()).ok())
        .filter(|address| matches!(address.scheme(), "http" | "https"));
    match address {
        Some(_) if TAG.replace_all(&label, "").trim().is_empty() => String::new(),
        // A bracket in the address would end the Markdown link and start another.
        Some(address) => {
            let closed = address.as_str().replace('(', "%28").replace(')', "%29");
            format!("[{label}]({})", kept.hold(closed))
        }
        None => label,
    }
}

pub(super) fn one_line(text: &str) -> String {
    WHITESPACE.replace_all(text.trim(), " ").into_owned()
}

fn decoded(text: &str) -> String {
    let character = |found: &Captures| {
        let name = &found[1];
        let character = match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ => match name.strip_prefix("#x") {
                Some(hex) => u32::from_str_radix(hex, 16).ok().and_then(char::from_u32),
                None => name[1..].parse().ok().and_then(char::from_u32),
            },
        };
        match character {
            Some(MARK) => String::new(),
            Some(character) => character.to_string(),
            None => found[0].to_string(),
        }
    };
    ENTITY.replace_all(text, character).into_owned()
}
