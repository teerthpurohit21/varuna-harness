"""Shared translation of typed Varuna errors into messages and exit codes."""

from __future__ import annotations

import pytest
import typer
from varuna.cli_errors import (
    EXIT_ENVIRONMENT,
    EXIT_INVALID_INPUT,
    EXIT_OK,
    translated_errors,
)
from varuna.errors import ConfigError, EventStreamError, VarunaError


class UnmappedError(VarunaError):
    """A future error type that has no dedicated entry yet."""


def test_exit_code_table_is_stable() -> None:
    assert (EXIT_OK, EXIT_ENVIRONMENT, EXIT_INVALID_INPUT) == (0, 1, 2)


def test_config_error_becomes_a_prefixed_message_and_environment_exit(
    capsys: pytest.CaptureFixture[str],
) -> None:
    with pytest.raises(typer.Exit) as raised, translated_errors():
        raise ConfigError("boom")

    captured = capsys.readouterr()
    assert (raised.value.exit_code, captured.out, captured.err) == (
        EXIT_ENVIRONMENT,
        "",
        "Configuration error: boom\n",
    )


def test_event_stream_error_becomes_an_invalid_input_exit(
    capsys: pytest.CaptureFixture[str],
) -> None:
    with pytest.raises(typer.Exit) as raised, translated_errors():
        raise EventStreamError("Invalid event at line 2.")

    assert (raised.value.exit_code, capsys.readouterr().err) == (
        EXIT_INVALID_INPUT,
        "Invalid event at line 2.\n",
    )


def test_unmapped_varuna_error_defaults_to_environment_exit(
    capsys: pytest.CaptureFixture[str],
) -> None:
    with pytest.raises(typer.Exit) as raised, translated_errors():
        raise UnmappedError("new failure")

    assert (raised.value.exit_code, capsys.readouterr().err) == (
        EXIT_ENVIRONMENT,
        "new failure\n",
    )


def test_translated_exit_keeps_the_original_error_as_its_cause() -> None:
    original = ConfigError("boom")

    with pytest.raises(typer.Exit) as raised, translated_errors():
        raise original

    assert raised.value.__cause__ is original


def test_errors_that_are_not_varuna_errors_are_not_swallowed() -> None:
    with pytest.raises(RuntimeError, match="bug"), translated_errors():
        raise RuntimeError("bug")


def test_a_clean_block_completes_without_output(
    capsys: pytest.CaptureFixture[str],
) -> None:
    with translated_errors():
        pass

    captured = capsys.readouterr()
    assert (captured.out, captured.err) == ("", "")
