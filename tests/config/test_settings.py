"""Contracts for the typed W1 configuration settings."""

from __future__ import annotations

import pytest
from pydantic import ValidationError
from varuna.config import VarunaSettings


def test_default_output_format_is_text() -> None:
    assert VarunaSettings().output_format == "text"


def test_json_is_a_supported_output_format() -> None:
    assert (
        VarunaSettings.model_validate({"output_format": "json"}).output_format == "json"
    )


@pytest.mark.parametrize(
    "invalid_settings",
    [
        {"output_format": "xml"},
        {"output_format": 1},
        {"api_key": "must-not-be-accepted"},
    ],
)
def test_invalid_or_unknown_settings_are_rejected(
    invalid_settings: dict[str, object],
) -> None:
    with pytest.raises(ValidationError):
        VarunaSettings.model_validate(invalid_settings)
