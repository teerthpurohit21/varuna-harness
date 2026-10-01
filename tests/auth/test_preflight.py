"""Contract tests for provider OAuth preflight without browser or network use."""

from __future__ import annotations

import pytest
from typer.testing import CliRunner
from varuna.auth.provider import get_provider_preflight
from varuna.cli import app
from varuna.errors import AuthenticationPreflightError

runner = CliRunner()


def test_openai_preflight_describes_a_supported_flow_without_side_effects() -> None:
    preflight = get_provider_preflight("openai")

    assert preflight.provider == "openai"
    assert preflight.flow == "oauth"


def test_anthropic_preflight_describes_a_supported_flow_without_side_effects() -> None:
    preflight = get_provider_preflight("anthropic")

    assert preflight.provider == "anthropic"
    assert preflight.flow == "oauth"


def test_unknown_provider_has_a_typed_preflight_failure() -> None:
    with pytest.raises(AuthenticationPreflightError):
        get_provider_preflight("unsupported")


def test_auth_connect_preflight_runs_without_browser_or_network() -> None:
    result = runner.invoke(
        app, ["auth", "connect", "--provider", "openai", "--preflight"]
    )

    assert result.exit_code == 0, result.output
    assert "openai" in result.output
    assert "oauth" in result.output
