"""Behavioural tests for the public read-only config command."""

from __future__ import annotations

import json
from pathlib import Path

from tests.cli.support import run_varuna

PROJECT_CONFIG_FILENAME = "varuna.toml"


def test_config_show_displays_defaults_without_creating_files(tmp_path: Path) -> None:
    result = run_varuna(
        "config", "show", "--user-config-dir", str(tmp_path / "user"), cwd=tmp_path
    )

    assert (
        result.returncode == 0
        and result.stdout == 'output_format = "text"\n'
        and result.stderr == ""
        and list(tmp_path.iterdir()) == []
    )


def test_config_show_uses_json_format_from_project_file(tmp_path: Path) -> None:
    config_path = tmp_path / PROJECT_CONFIG_FILENAME
    original = 'output_format = "json"\n'
    config_path.write_text(original, encoding="utf-8")

    result = run_varuna(
        "config", "show", "--user-config-dir", str(tmp_path / "user"), cwd=tmp_path
    )

    assert (
        result.returncode == 0
        and json.loads(result.stdout) == {"output_format": "json"}
        and result.stderr == ""
        and config_path.read_text(encoding="utf-8") == original
        and list(tmp_path.iterdir()) == [config_path]
    )


def test_config_show_reports_invalid_file_without_exposing_value(
    tmp_path: Path,
) -> None:
    config_path = tmp_path / PROJECT_CONFIG_FILENAME
    sentinel = "SENSITIVE_CONFIG_SENTINEL"
    config_path.write_text(f'output_format = "{sentinel}"\n', encoding="utf-8")

    result = run_varuna(
        "config", "show", "--user-config-dir", str(tmp_path / "user"), cwd=tmp_path
    )

    assert (
        result.returncode == 1
        and result.stdout == ""
        and str(config_path) in result.stderr
        and sentinel not in result.stderr
        and list(tmp_path.iterdir()) == [config_path]
    )
