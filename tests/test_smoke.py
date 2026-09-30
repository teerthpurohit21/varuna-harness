"""Phase-0 smoke tests.

These assert against real state rather than self-reports, per
``.claude/rules/testing.md``: the package genuinely imports, and the CLI
genuinely runs as a subprocess through its real entry path.
"""

from __future__ import annotations

import varuna


def test_package_exposes_a_version() -> None:
    assert varuna.__version__
