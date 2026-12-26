//! Secret redaction at every durable and presentation boundary.

use serde_json::Value;

pub const MARKER: &str = "[REDACTED]";

/// Whether a field name conservatively signals secret material.
pub fn is_secret_field(_name: &str) -> bool {
    todo!("group A")
}

/// Exact known secrets, plus well-known token shapes (sk-..., ghp_..., Bearer ...).
pub fn redact_text(_text: &str, _known_secrets: &[String]) -> String {
    todo!("group A")
}

/// Recursive. Secret-named fields are replaced whole.
pub fn redact_value(_value: &Value, _known_secrets: &[String]) -> Value {
    todo!("group A")
}
