//! Repairs tool calls from weak models.
//!
//! Cut-off JSON is never closed on the model's behalf: half a file must not be written.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const OPEN: &str = "<tool_call>";
const CLOSE: &str = "</tool_call>";

/// Arguments nobody could decode. The engine answers the call with an error instead of losing it.
pub(super) fn malformed(raw: &str) -> Value {
    json!({ "_malformed": raw })
}

/// Always an object: the decoded arguments, or [`malformed`].
pub(super) fn arguments(raw: &str) -> Value {
    repair(raw).unwrap_or_else(|| malformed(raw))
}

fn repair(raw: &str) -> Option<Value> {
    let text = unfence(raw);
    if text.is_empty() {
        return Some(json!({}));
    }
    match lenient(text)? {
        value @ Value::Object(_) => Some(value),
        Value::Null => Some(json!({})),
        // The object was encoded twice.
        Value::String(inner) => repair(&inner),
        _ => None,
    }
}

fn lenient(text: &str) -> Option<Value> {
    serde_json::from_str(text)
        .or_else(|_| serde_json::from_str(&without_trailing_commas(text)))
        .ok()
}

fn unfence(text: &str) -> &str {
    let text = text.trim();
    let Some(body) = text
        .strip_prefix("```")
        .and_then(|rest| rest.strip_suffix("```"))
    else {
        return text;
    };
    body.trim_start_matches(|c: char| c.is_ascii_alphabetic())
        .trim()
}

fn without_trailing_commas(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let (mut in_string, mut escaped) = (false, false);
    for (at, c) in text.char_indices() {
        if in_string {
            in_string = escaped || c != '"';
            escaped = !escaped && c == '\\';
        } else if c == '"' {
            in_string = true;
        } else if c == ',' && text[at + 1..].trim_start().starts_with(['}', ']']) {
            continue;
        }
        out.push(c);
    }
    out
}

/// The provider's id, or a new one when it is missing.
pub(super) fn call_id(id: &str) -> String {
    if id.is_empty() {
        format!("call_{}", uuid::Uuid::new_v4().simple())
    } else {
        id.to_owned()
    }
}

/// Providers reject ids and names outside this alphabet, and history may come from another provider.
pub(super) fn wire_name(name: &str) -> String {
    if name.is_empty() {
        return "unknown".into();
    }
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// A call id that fits: exactly 9 letters and digits for Mistral, at most 40 characters elsewhere.
pub(super) fn wire_id(id: &str, mistral: bool) -> String {
    let wire = wire_name(id);
    let (most, fits) = if mistral {
        let plain = wire.bytes().all(|byte| byte.is_ascii_alphanumeric());
        (9, plain && wire.len() == 9)
    } else {
        (40, wire.len() <= 40)
    };
    if fits {
        return wire;
    }
    // A hash, because two long ids may differ only at the end.
    format!("{:x}", Sha256::digest(id))
        .chars()
        .take(most)
        .collect()
}

#[derive(Debug, PartialEq)]
pub(super) enum Piece {
    Text(String),
    Call { name: String, arguments: Value },
}

/// Finds `<tool_call>{...}</tool_call>` that a model printed as text, across any chunking.
#[derive(Default)]
pub(super) struct PrintedCalls {
    buffer: String,
    inside: bool,
}

impl PrintedCalls {
    pub(super) fn push(&mut self, text: &str) -> Vec<Piece> {
        self.buffer.push_str(text);
        let mut pieces = Vec::new();
        loop {
            let tag = if self.inside { CLOSE } else { OPEN };
            let Some(at) = self.buffer.find(tag) else {
                break;
            };
            let before = self.buffer[..at].to_owned();
            self.buffer.drain(..at + tag.len());
            if self.inside {
                pieces.push(
                    printed_call(&before)
                        .unwrap_or_else(|| Piece::Text(format!("{OPEN}{before}{CLOSE}"))),
                );
            } else if !before.is_empty() {
                pieces.push(Piece::Text(before));
            }
            self.inside = !self.inside;
        }
        if !self.inside {
            // Hold back what may be the start of a tag.
            let held = (1..OPEN.len())
                .rev()
                .find(|&n| self.buffer.ends_with(&OPEN[..n]))
                .unwrap_or(0);
            let ready = self.buffer.len() - held;
            if ready > 0 {
                pieces.push(Piece::Text(self.buffer.drain(..ready).collect()));
            }
        }
        pieces
    }

    /// Some models never print the closing tag.
    pub(super) fn finish(&mut self) -> Option<Piece> {
        let rest = std::mem::take(&mut self.buffer);
        if std::mem::take(&mut self.inside) {
            return Some(
                printed_call(&rest).unwrap_or_else(|| Piece::Text(format!("{OPEN}{rest}"))),
            );
        }
        (!rest.is_empty()).then_some(Piece::Text(rest))
    }
}

fn printed_call(body: &str) -> Option<Piece> {
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""name"\s*:\s*"([^"]+)""#).expect("constant pattern"));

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
        return Some(Piece::Call { name, arguments });
    }
    let name = NAME.captures(body)?[1].to_owned();
    Some(Piece::Call {
        name,
        arguments: malformed(body.trim()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repairs_what_weak_models_send() {
        let want = json!({"path": "a,]b", "n": [1, 2]});
        for raw in [
            r#"{"path":"a,]b","n":[1,2]}"#,
            r#""{\"path\":\"a,]b\",\"n\":[1,2]}""#,
            "{\"path\":\"a,]b\",\"n\":[1,2,],\n}",
            "```json\n{\"path\":\"a,]b\",\"n\":[1,2]}\n```",
            "```\n{\"path\":\"a,]b\",\"n\":[1,2,]}```",
        ] {
            assert_eq!(arguments(raw), want, "{raw}");
        }
        for empty in ["", "  \n", "null", "{}", "\"\"", "```json\n```"] {
            assert_eq!(arguments(empty), json!({}), "{empty:?}");
        }
        assert_eq!(
            arguments(r#"{"s":"quote \" , }",}"#),
            json!({"s": "quote \" , }"})
        );
    }

    #[test]
    fn unrepairable_arguments_keep_the_raw_text() {
        for raw in [
            r#"{"path":"a.rs","content":"fn ma"#,
            "[1,2]",
            "42",
            "read a.rs",
            "```",
        ] {
            assert_eq!(arguments(raw), json!({"_malformed": raw}), "{raw}");
        }
    }

    fn feed(text: &str, size: usize) -> (String, Vec<(String, Value)>) {
        let mut printed = PrintedCalls::default();
        let chars: Vec<char> = text.chars().collect();
        let mut pieces: Vec<Piece> = chars
            .chunks(size)
            .flat_map(|chunk| printed.push(&chunk.iter().collect::<String>()))
            .collect();
        pieces.extend(printed.finish());
        let (mut shown, mut calls) = (String::new(), Vec::new());
        for piece in pieces {
            match piece {
                Piece::Text(text) => shown.push_str(&text),
                Piece::Call { name, arguments } => calls.push((name, arguments)),
            }
        }
        (shown, calls)
    }

    #[test]
    fn finds_printed_calls_in_any_chunking() {
        let text = "Let me <b>look</b>. <tool_call>\n{\"name\":\"read\",\"arguments\":{\"path\":\"é.rs\"}}\n\
                    </tool_call> then <tool_call>{\"name\":\"ls\",\"parameters\":\"{}\",}</tool_call><tool";
        for size in 1..text.chars().count() {
            let (shown, calls) = feed(text, size);
            assert_eq!(shown, "Let me <b>look</b>.  then <tool", "chunks of {size}");
            assert_eq!(
                calls,
                [
                    ("read".into(), json!({"path": "é.rs"})),
                    ("ls".into(), json!({}))
                ],
                "chunks of {size}"
            );
        }
    }

    #[test]
    fn a_broken_printed_call_is_answered_not_lost() {
        let (shown, calls) = feed(
            "<tool_call>{\"name\": \"write\", \"arguments\": {\"a\": \"x",
            5,
        );
        assert_eq!(shown, "");
        assert_eq!(calls[0].0, "write");
        assert!(calls[0].1["_malformed"].is_string());

        // Nothing that names a tool: the text stays visible.
        let (shown, calls) = feed("the <tool_call>tag</tool_call> syntax", 4);
        assert_eq!(shown, "the <tool_call>tag</tool_call> syntax");
        assert!(calls.is_empty());
    }

    #[test]
    fn foreign_ids_become_acceptable() {
        assert_eq!(wire_name("functions.bash:0"), "functions_bash_0");
        assert_eq!(wire_name(""), "unknown");
        assert_eq!(call_id("x"), "x");
        assert_ne!(call_id(""), call_id(""));
    }
}
