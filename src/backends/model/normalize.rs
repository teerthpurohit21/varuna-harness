//! Repairs tool calls from weak models.
//!
//! Cut-off JSON is never closed on the model's behalf: half a file must not be written.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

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

pub(super) fn lenient(text: &str) -> Option<Value> {
    serde_json::from_str(text)
        .or_else(|_| serde_json::from_str(&without_trailing_commas(text)))
        .ok()
}

pub(super) fn unfence(text: &str) -> &str {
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

    #[test]
    fn foreign_ids_become_acceptable() {
        assert_eq!(wire_name("functions.bash:0"), "functions_bash_0");
        assert_eq!(wire_name(""), "unknown");
        assert_eq!(call_id("x"), "x");
        assert_ne!(call_id(""), call_id(""));
    }
}
