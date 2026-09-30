"""Behavioural tests for the public CLI version option."""

from __future__ import annotations

import varuna

from tests.cli.support import probe_cli_imports, run_varuna


def test_version_reports_the_package_version() -> None:
    result = run_varuna("--version")

    assert (result.returncode, result.stdout, result.stderr) == (
        0,
        f"varuna {varuna.__version__}\n",
        "",
    )


def test_version_does_not_import_heavy_runtime_modules() -> None:
    assert probe_cli_imports("--version") == (0, 0, [], "")
