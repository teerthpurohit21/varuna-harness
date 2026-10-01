"""Structured redaction for durable and presentation boundaries."""

from __future__ import annotations

import re
from collections.abc import Mapping, Sequence
from typing import Any

REDACTION_MARKER = "[REDACTED]"
SECRET_FIELD_PATTERN = re.compile(
    r"(?:^|[_-])(?:api[_-]?key|access[_-]?key|private[_-]?key|authorization|credential|password|secret|token|cookie)(?:$|[_-])",
    re.IGNORECASE,
)


def is_secret_field_name(name: str) -> bool:
    """Whether a field name conservatively signals secret material."""
    return SECRET_FIELD_PATTERN.search(name) is not None


def redact_text(value: str, *, known_secrets: Sequence[str] = ()) -> str:
    """Replace exact known secret values without changing ordinary diagnostics."""
    redacted = value
    for secret in known_secrets:
        if secret:
            redacted = redacted.replace(secret, REDACTION_MARKER)
    return redacted


def redact_value(value: Any, *, known_secrets: Sequence[str] = ()) -> Any:
    """Redact secret-named fields and registered values in structured content."""
    if isinstance(value, str):
        return redact_text(value, known_secrets=known_secrets)
    if isinstance(value, Mapping):
        return _redact_mapping(value, known_secrets)
    if isinstance(value, list):
        return [redact_value(item, known_secrets=known_secrets) for item in value]
    if isinstance(value, tuple):
        return tuple(redact_value(item, known_secrets=known_secrets) for item in value)
    return value


def _redact_mapping(value: Mapping[Any, Any], known_secrets: Sequence[str]) -> dict:
    """Sanitize keys as well as values without dropping colliding entries."""
    redacted: dict[Any, Any] = {}
    for key, item in value.items():
        safe_key = (
            redact_text(key, known_secrets=known_secrets)
            if isinstance(key, str)
            else key
        )
        candidate = safe_key
        suffix = 0
        while candidate in redacted:
            suffix += 1
            candidate = f"{safe_key}-{suffix}"
        redacted[candidate] = (
            REDACTION_MARKER
            if is_secret_field_name(str(key))
            else redact_value(item, known_secrets=known_secrets)
        )
    return redacted
