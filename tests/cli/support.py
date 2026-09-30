"""Subprocess helpers for public CLI tests."""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

from pydantic import BaseModel

SENSITIVE_ENV_MARKERS = ("KEY", "PASSWORD", "SECRET", "TOKEN")
HEAVY_MODULE_PREFIXES = ("varuna.backends", "varuna.session")

IMPORT_PROBE = """
import json
import sys

from typer.testing import CliRunner

from varuna.cli import app

result = CliRunner().invoke(app, sys.argv[1:])
loaded = sorted(
    name
    for name in sys.modules
    if name.startswith(("varuna.backends", "varuna.session"))
)
print(json.dumps({"exit_code": result.exit_code, "loaded": loaded}))
"""


class ImportProbeResult(BaseModel):
    """Validated evidence returned by the fresh CLI process."""

    exit_code: int
    loaded: list[str]


def run_varuna(
    *arguments: str, cwd: Path | None = None
) -> subprocess.CompletedProcess[str]:
    """Invoke the public module entry point in a clean child environment."""
    return subprocess.run(
        [sys.executable, "-m", "varuna", *arguments],
        capture_output=True,
        text=True,
        check=False,
        env=_scrubbed_environment(),
        cwd=cwd,
    )


def start_varuna(*arguments: str) -> subprocess.Popen[str]:
    """Start the public entry point without waiting, for long-running commands."""
    return subprocess.Popen(
        [sys.executable, "-m", "varuna", *arguments],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=_scrubbed_environment(),
    )


def probe_cli_imports(*arguments: str) -> tuple[int, int, list[str], str]:
    """Return process, CLI, import, and stderr evidence for an invocation."""
    result = subprocess.run(
        [sys.executable, "-c", IMPORT_PROBE, *arguments],
        capture_output=True,
        text=True,
        check=False,
        env=_scrubbed_environment(),
    )
    payload = ImportProbeResult.model_validate_json(result.stdout)
    return result.returncode, payload.exit_code, payload.loaded, result.stderr


def _scrubbed_environment() -> dict[str, str]:
    environment = {
        name: value
        for name, value in os.environ.items()
        if not any(marker in name.upper() for marker in SENSITIVE_ENV_MARKERS)
    }
    environment["PYTHONDONTWRITEBYTECODE"] = "1"
    environment["PYTHONPATH"] = str(Path(__file__).resolve().parents[2])
    return environment
