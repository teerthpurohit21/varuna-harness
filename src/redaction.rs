//! Secret redaction at every durable and presentation boundary.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

pub const MARKER: &str = "[REDACTED]";

static SECRET_FIELD: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i:(?:^|[_-])(?:(?:api|access|private|secret)[_-]?key|authorization|credentials?",
        r"|password|passwd|secret|token|cookie)(?:$|[_-]))",
        // `accessToken`, but not `inputTokens`.
        r"|[a-z0-9](?:(?:Api|Access|Private|Secret)Key|Authorization|Credentials?",
        r"|Password|Passwd|Secret|Token|Cookie)$",
    ))
    .ok()
});

/// The groups survive redaction: 1 and 2 before the secret, 3 after it.
static SECRET_SHAPE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(concat!(
        r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z)",
        r"|\b(?:sk-[A-Za-z0-9_-]{16,}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}",
        r"|[sr]k_(?:live|test)_[A-Za-z0-9]{16,}|glpat-[A-Za-z0-9_.-]{20,}|npm_[A-Za-z0-9]{36}",
        r"|hf_[A-Za-z0-9]{30,}",
        r"|xox[abprs]-[A-Za-z0-9-]{10,}|A[KS]IA[0-9A-Z]{16}|AIza[0-9A-Za-z_-]{35}",
        r"|eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,})",
        r"|\b((?i:bearer|authorization:\s*basic)\s+)[A-Za-z0-9._~+/-]{16,}=*",
        // Not `user:$PASSWORD@`, which only names it.
        r#"|\b([a-z][a-z0-9+.-]*://[^\s/?\#@:"']*:)[^\s/?\#@"'`$\{<%\[][^\s/?\#@"'`<]*(@)"#,
    ))
    .ok()
});

/// Whether a field name conservatively signals secret material.
pub fn is_secret_field(name: &str) -> bool {
    // The pattern is a constant; if it ever failed to compile, fail closed.
    SECRET_FIELD.as_ref().is_none_or(|re| re.is_match(name))
}

/// Exact known secrets, plus well-known token shapes (sk-..., ghp_..., Bearer ...).
pub fn redact_text(text: &str, known_secrets: &[String]) -> String {
    let mut known: Vec<&String> = known_secrets.iter().filter(|s| !s.is_empty()).collect();
    // Longest first, so a secret that contains another is not left half visible.
    known.sort_by_key(|s| std::cmp::Reverse(s.len()));
    let mut out = text.to_owned();
    for secret in known {
        out = out.replace(secret.as_str(), MARKER);
    }
    let Some(shape) = SECRET_SHAPE.as_ref() else {
        return MARKER.to_owned();
    };
    shape
        .replace_all(&out, |found: &regex::Captures| {
            let part = |group| found.get(group).map_or("", |part| part.as_str());
            format!("{}{}{MARKER}{}", part(1), part(2), part(3))
        })
        .into_owned()
}

/// Recursive. Secret-named fields are replaced whole.
pub fn redact_value(value: &Value, known_secrets: &[String]) -> Value {
    match value {
        Value::String(text) => Value::String(redact_text(text, known_secrets)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| redact_value(item, known_secrets))
                .collect(),
        ),
        Value::Object(fields) => {
            let mut out = Map::new();
            for (key, item) in fields {
                let safe = redact_text(key, known_secrets);
                // Two keys may redact to the same text; keep both entries.
                let mut name = safe.clone();
                let mut suffix = 0;
                while out.contains_key(&name) {
                    suffix += 1;
                    name = format!("{safe}-{suffix}");
                }
                let item = if is_secret_field(key) {
                    Value::String(MARKER.to_owned())
                } else {
                    redact_value(item, known_secrets)
                };
                out.insert(name, item);
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn field_names() {
        for secret in [
            "api_key",
            "X-API-KEY",
            "access_token",
            "password",
            "Authorization",
            "client_secret",
            "cookie",
            "accessToken",
            "refreshToken",
            "clientSecret",
            "apiKey",
            "secretKey",
            "userPassword",
            "passwd",
            "credentials",
        ] {
            assert!(is_secret_field(secret), "{secret}");
        }
        for plain in [
            "input_tokens",
            "cache_read_tokens",
            "max_output",
            "key",
            "tokenizer",
            "inputTokens",
            "promptTokenCount",
            "cacheKey",
            "compass",
        ] {
            assert!(!is_secret_field(plain), "{plain}");
        }
    }

    #[test]
    fn token_shapes_and_known_values() {
        // Assembled at run time so no token-shaped literal is committed.
        let body = "a1B2".repeat(10);
        for token in [
            format!("sk-ant-{body}"),
            format!("ghp_{body}"),
            format!("Bearer {body}"),
        ] {
            let out = redact_text(&format!("got {token} back"), &[]);
            assert!(!out.contains(&body) && out.contains(MARKER), "{out}");
        }
        for token in [
            format!("sk_{}_{body}", "live"),
            format!("rk_{}_{body}", "test"),
            format!("glpat-{body}"),
            format!("npm_{}", &body[..36]),
            format!("hf_{body}"),
            format!("ASIA{}", "A1B2".repeat(4)),
            format!("Authorization: Basic {body}=="),
        ] {
            let out = redact_text(&format!("got {token} back"), &[]);
            assert!(!out.contains("A1B2A") && !out.contains("a1B2a"), "{out}");
            assert!(out.starts_with("got ") && out.ends_with(" back"), "{out}");
        }
        assert_eq!(
            redact_text("postgres://admin:hunter2@db:5432/x and more", &[]),
            "postgres://admin:[REDACTED]@db:5432/x and more"
        );
        for ordinary in [
            "task-list-of-many-long-words-here",
            "bearer of bad news",
            "sk-short",
            "http://localhost:8080/a@b",
            "https://me@example.com/x",
            "postgres://admin:$PASSWORD@db/x",
            "npm_config_cache_directory_is_a_long_name_here",
            "basic understanding of authorization",
        ] {
            assert_eq!(redact_text(ordinary, &[]), ordinary);
        }
        let known = ["abc".to_owned(), "abcdef".to_owned(), String::new()];
        assert_eq!(redact_text("x abcdef y", &known), "x [REDACTED] y");
    }

    #[test]
    fn values_recurse_and_keep_colliding_keys() {
        let known = ["s1".to_owned(), "s2".to_owned()];
        let out = redact_value(
            &json!({"s1": 1, "s2": 2, "a": [{"token": {"deep": "x"}}]}),
            &known,
        );
        assert_eq!(
            out,
            json!({"[REDACTED]": 1, "[REDACTED]-1": 2, "a": [{"token": "[REDACTED]"}]})
        );
    }
}
