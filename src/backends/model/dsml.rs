//! Tool calls a DeepSeek model printed as text, in its own markup, instead of calling the tool.

use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde_json::{Map, Value, json};

/// `<｜DSML｜`, or `<||DSML||` when the model loses its special token. V4.1 adds a space.
const TAG: &str = r"[｜|]{1,2}DSML[｜|]{1,2}\s*";

/// Any DeepSeek tool markup, including the older `<｜tool▁calls▁begin｜>`, which is never parsed.
static MARK: LazyLock<Regex> = LazyLock::new(|| regex(r"</?[｜|]{1,2}(?:DSML|tool[▁_])"));
/// What may be the start of [`MARK`] at the end of a chunk.
static START: LazyLock<Regex> =
    LazyLock::new(|| regex(r"</?(?:[｜|]{1,2}(?:DSML|DSM|DS|D|tool|too|to|t)?)?$"));

static OPEN: LazyLock<Regex> = LazyLock::new(|| tag(r"<~(?:function_calls|tool_calls|calls)>\s*"));
static CLOSE: LazyLock<Regex> =
    LazyLock::new(|| tag(r"</~(?:function_calls|tool_calls|calls)>\s*$"));
static INVOKE: LazyLock<Regex> = LazyLock::new(|| tag(r#"<~invoke\s+name="([^"]+)"\s*>\s*"#));
static INVOKED: LazyLock<Regex> = LazyLock::new(|| tag(r"</~invoke>\s*"));
static PARAMETER: LazyLock<Regex> = LazyLock::new(|| {
    tag(r#"<~parameter\s+name="([^"]+)"\s+string="(true|false)"\s*>((?s).*?)</~parameter>\s*"#)
});

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("constant pattern")
}

fn tag(pattern: &str) -> Regex {
    regex(&format!("^{}", pattern.replace('~', TAG)))
}

/// Lets an answer through until markup begins outside a quotation, and keeps the rest.
#[derive(Default)]
pub(super) struct Leaks {
    /// The whole answer, because only its beginning tells whether a tag is quoted.
    text: String,
    shown: usize,
    pub(super) found: bool,
}

impl Leaks {
    /// The text that is safe to show now.
    pub(super) fn push(&mut self, text: &str) -> String {
        self.text.push_str(text);
        if self.found {
            return String::new();
        }
        let mut from = self.shown;
        while let Some(mark) = MARK.find_at(&self.text, from) {
            if !is_quoted(&self.text[..mark.start()]) {
                self.found = true;
                return self.show(mark.start());
            }
            from = mark.end();
        }
        let end = START.find_at(&self.text, from);
        self.show(end.map_or(self.text.len(), |start| start.start()))
    }

    fn show(&mut self, end: usize) -> String {
        let ready = self.text[self.shown..end].to_owned();
        self.shown = end;
        ready
    }

    /// What was held back.
    pub(super) fn rest(&self) -> &str {
        &self.text[self.shown..]
    }

    /// The printed calls, if the markup is complete, names only tools in `known`, begins on its own
    /// line and ends the answer. Anything else may be a quotation or a slip.
    pub(super) fn calls(&self, known: &[String]) -> Option<Vec<(String, Value)>> {
        let line = self.text[..self.shown].rsplit('\n').next()?;
        if !line.trim().is_empty() {
            return None;
        }
        let mut rest = self.rest();
        eat(&mut rest, &OPEN)?;
        let mut calls = Vec::new();
        while let Some(invoke) = eat(&mut rest, &INVOKE) {
            // V4.1 writes `namespace::name`.
            let name = invoke[1].rsplit("::").next()?;
            if !known.iter().any(|tool| tool == name) {
                return None;
            }
            let mut arguments = Map::new();
            while let Some(parameter) = eat(&mut rest, &PARAMETER) {
                let raw = &parameter[3];
                if MARK.is_match(raw) {
                    return None;
                }
                let value = if &parameter[2] == "true" {
                    json!(raw)
                } else {
                    serde_json::from_str(raw).ok()?
                };
                if arguments.insert(parameter[1].to_owned(), value).is_some() {
                    return None;
                }
            }
            eat(&mut rest, &INVOKED)?;
            calls.push((name.to_owned(), Value::Object(arguments)));
        }
        eat(&mut rest, &CLOSE)?;
        (!calls.is_empty()).then_some(calls)
    }
}

fn eat<'a>(text: &mut &'a str, pattern: &Regex) -> Option<Captures<'a>> {
    let whole: &'a str = text;
    let found = pattern.captures(whole)?;
    *text = &whole[found.get(0)?.end()..];
    Some(found)
}

/// Whether text after `before` is inside a code block, inline code, a block quote or quote marks.
fn is_quoted(before: &str) -> bool {
    let (lines, line) = before.rsplit_once('\n').unwrap_or(("", before));
    let mut fence: Option<(char, usize)> = None;
    for line in lines.lines().map(str::trim) {
        let Some(mark) = line.chars().next().filter(|c| matches!(c, '`' | '~')) else {
            continue;
        };
        let after = line.trim_start_matches(mark);
        let length = line.len() - after.len();
        fence = match fence {
            None if length >= 3 => Some((mark, length)),
            Some((open, least)) if open == mark && length >= least && after.is_empty() => None,
            unchanged => unchanged,
        };
    }
    let mut code = 0;
    for run in line
        .split(|c| c != '`')
        .map(str::len)
        .filter(|run| *run > 0)
    {
        code = match code {
            0 => run,
            open if open == run => 0,
            open => open,
        };
    }
    fence.is_some()
        || code > 0
        || line.trim_start().starts_with('>')
        || line.starts_with("    ")
        || line.starts_with('\t')
        || line.ends_with(['"', '\'', '“', '‘'])
}
