"""Phase-0 smoke tests.

These assert against real state rather than self-reports, per
``.claude/rules/testing.md``: the package genuinely imports, and the CLI
genuinely runs as a subprocess through its real entry path.
"""

from __future__ import annotations

import subprocess
import sys

import varuna


def test_package_exposes_a_version() -> None:
    assert varuna.__version__


def test_cli_reports_its_version() -> None:
    result = subprocess.run(
        [sys.executable, "-m", "varuna", "--version"],
        capture_output=True,
        text=True,
        check=False,
    )

    assert result.returncode == 0, result.stderr
    assert varuna.__version__ in result.stdout
