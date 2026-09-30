"""Behavioural tests for the public CLI help option."""

from __future__ import annotations

from tests.cli.support import probe_cli_imports, run_varuna

HELP_MARKERS = (
    "Usage:",
    "A model-agnostic control plane for coding agents.",
    "--version",
    "--help",
    "init",
    "config",
    "auth",
)


def test_help_describes_the_available_cli() -> None:
    result = run_varuna("--help")

    assert (
        result.returncode == 0
        and result.stderr == ""
        and all(marker in result.stdout for marker in HELP_MARKERS)
    )


def test_help_does_not_import_heavy_runtime_modules() -> None:
    assert probe_cli_imports("--help") == (0, 0, [], "")
