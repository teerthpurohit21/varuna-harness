"""Tests for the central structured redaction boundary."""

from __future__ import annotations

from varuna.redaction import REDACTION_MARKER, redact_text, redact_value


def test_redacting_distinct_secret_keys_preserves_each_payload_entry() -> None:
    payload = {"opaque-a": "first", "opaque-b": "second", "[REDACTED]": "third"}
    redacted = redact_value(payload, known_secrets=("opaque-a", "opaque-b"))

    assert len(redacted) == len(payload)
    assert set(redacted.values()) == {"first", "second", "third"}
    assert "opaque-a" not in repr(redacted) and "opaque-b" not in repr(redacted)


def test_redact_value_removes_known_secret_and_secret_named_fields() -> None:
    secret = "sentinel-never-display"

    redacted = redact_value(
        {"api_key": secret, "nested": {"message": f"token={secret}"}},
        known_secrets=(secret,),
    )

    assert redacted["api_key"] == REDACTION_MARKER
    assert redacted["nested"]["message"] == f"token={REDACTION_MARKER}"


def test_redact_text_does_not_change_non_secret_text() -> None:
    assert redact_text("safe diagnostic") == "safe diagnostic"
