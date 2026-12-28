//! Tool calls a model printed as text instead of making them: a DeepSeek model in its own markup, a
//! local model as the `<tool_call>{...}</tool_call>` that Qwen and Hermes models are trained to write.

use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde_json::{Map, Value, json};

use super::normalize::{arguments, lenient, malformed, unfence};

const TAG_OPEN: &str = "<tool_call>";
const TAG_CLOSE: &str = "</tool_call>";
static TAGGED: LazyLock<Regex> = LazyLock::new(|| regex(TAG_OPEN));
/// What may be the start of [`TAG_OPEN`] at the end of a chunk.
static TAGGED_START: LazyLock<Regex> =
    LazyLock::new(|| regex("<(?:tool_call|tool_cal|tool_ca|tool_c|tool_|tool|too|to|t)?$"));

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

/// A tool's name and its arguments.
type Printed = (String, Value);

/// Lets an answer through until it seems to call a tool in its text, and keeps the rest.
pub(super) struct Leaks {
    mark: &'static Regex,
    /// What may be the start of `mark` at the end of a chunk.
    start: &'static Regex,
    /// Whether markup after this text is only talked about.
    is_mention: fn(&str) -> bool,
    /// The whole answer, because only its beginning tells whether a tag is quoted.
    text: String,
    shown: usize,
    pub(super) found: bool,
}

impl Leaks {
    /// Finds DeepSeek's own markup, which has no place in an answer unless it is quoted.
    pub(super) fn dsml() -> Self {
        Self::new(&MARK, &START, is_quoted)
    }

    /// Finds `<tool_call>`, which is a call only at the beginning of a line.
    pub(super) fn tagged() -> Self {
        Self::new(&TAGGED, &TAGGED_START, |before| {
            is_quoted(before) || !begins_line(before)
        })
    }

    fn new(mark: &'static Regex, start: &'static Regex, is_mention: fn(&str) -> bool) -> Self {
        Self {
            mark,
            start,
            is_mention,
            text: String::new(),
            shown: 0,
            found: false,
        }
    }

    /// The text that is safe to show now.
    pub(super) fn push(&mut self, text: &str) -> String {
        self.text.push_str(text);
        if self.found {
            return String::new();
        }
        let mut from = self.shown;
        while let Some(mark) = self.mark.find_at(&self.text, from) {
            if !(self.is_mention)(&self.text[..mark.start()]) {
                self.found = true;
                return self.show(mark.start());
            }
            from = mark.end();
        }
        let end = self.start.find_at(&self.text, from);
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

    /// The `<tool_call>`s that end the answer, after the held back text before them. Earlier ones,
    /// with more text behind them, may be examples.
    pub(super) fn tagged_calls(&self) -> Option<(&str, Vec<Printed>)> {
        self.mark
            .find_iter(self.rest())
            .map(|mark| self.text.split_at(self.shown + mark.start()))
            .filter(|(before, _)| !(self.is_mention)(before))
            .find_map(|(before, end)| Some((&before[self.shown..], tagged_calls(end)?)))
    }

    /// The calls in DeepSeek's markup, if it is complete, names only tools in `known`, begins on its
    /// own line and ends the answer. Anything else may be a quotation or a slip.
    pub(super) fn dsml_calls(&self, known: &[String]) -> Option<Vec<Printed>> {
        if !begins_line(&self.text[..self.shown]) {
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

/// The calls in text that begins with one, if nothing else follows. The last closing tag is often
/// missing.
fn tagged_calls(text: &str) -> Option<Vec<Printed>> {
    let mut rest = text.trim_end();
    let mut calls = Vec::new();
    while !rest.is_empty() {
        let call = rest.strip_prefix(TAG_OPEN)?;
        let (body, after) = call.split_once(TAG_CLOSE).unwrap_or((call, ""));
        calls.push(tagged_call(body)?);
        rest = after.trim_start();
    }
    Some(calls)
}

fn tagged_call(body: &str) -> Option<Printed> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| regex(r#""name"\s*:\s*"([^"]+)""#));

    if let Some(Value::Object(mut call)) = lenient(unfence(body))
        && let Some(Value::String(name)) = call.remove("name")
    {
        let arguments = match call
            .remove("arguments")
            .or_else(|| call.remove("parameters"))
        {
            None | Some(Value::Null) => json!({}),
            Some(Value::String(raw)) => arguments(&raw),
            Some(value @ Value::Object(_)) => value,
            Some(other) => malformed(&other.to_string()),
        };
        return Some((name, arguments));
    }
    let name = NAME.captures(body)?[1].to_owned();
    Some((name, malformed(body.trim())))
}

/// Whether text after `before` is the first on its line.
fn begins_line(before: &str) -> bool {
    before
        .rsplit('\n')
        .next()
        .is_none_or(|line| line.trim().is_empty())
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
