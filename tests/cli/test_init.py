"""Behavioural tests for project initialization through the public CLI."""

from __future__ import annotations

import tomllib
from pathlib import Path

from tests.cli.support import run_varuna

PROJECT_CONFIG_FILENAME = "varuna.toml"


def test_init_creates_valid_non_secret_project_config(tmp_path: Path) -> None:
    result = run_varuna("init", cwd=tmp_path)
    config_path = tmp_path / PROJECT_CONFIG_FILENAME

    assert (
        result.returncode == 0
        and result.stderr == ""
        and config_path.is_file()
        and tomllib.loads(config_path.read_text(encoding="utf-8")) == {}
        and "key" not in config_path.read_text(encoding="utf-8").lower()
    )


def test_init_preserves_existing_project_config(tmp_path: Path) -> None:
    config_path = tmp_path / PROJECT_CONFIG_FILENAME
    original = "# Keep this project setting.\n"
    config_path.write_text(original, encoding="utf-8")

    result = run_varuna("init", cwd=tmp_path)

    assert (
        result.returncode == 0 and config_path.read_text(encoding="utf-8") == original
    )
