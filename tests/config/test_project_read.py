"""Behavioural tests for reading a project's shared TOML settings."""

from __future__ import annotations

from pathlib import Path

import pytest
from varuna.config import PROJECT_CONFIG_FILENAME, read_project_settings
from varuna.errors import ConfigError


def test_project_file_selects_json_output(tmp_path: Path) -> None:
    config_path = tmp_path / PROJECT_CONFIG_FILENAME
    config_path.write_text('output_format = "json"\n', encoding="utf-8")

    assert read_project_settings(tmp_path).output_format == "json"


def test_missing_project_file_uses_defaults_without_writes(tmp_path: Path) -> None:
    settings = read_project_settings(tmp_path)

    assert settings.output_format == "text" and list(tmp_path.iterdir()) == []


def test_invalid_setting_reports_source_without_exposing_value(
    tmp_path: Path,
) -> None:
    config_path = tmp_path / PROJECT_CONFIG_FILENAME
    sentinel = "SENSITIVE_CONFIG_SENTINEL"
    config_path.write_text(f'output_format = "{sentinel}"\n', encoding="utf-8")

    with pytest.raises(ConfigError) as caught:
        read_project_settings(tmp_path)

    assert (
        str(config_path) in str(caught.value)
        and sentinel not in str(caught.value)
        and sentinel not in str(caught.value.__cause__)
    )


def test_malformed_toml_fails_without_changing_file(tmp_path: Path) -> None:
    config_path = tmp_path / PROJECT_CONFIG_FILENAME
    original = 'output_format = "json"\noutput_format = "text"\n'
    config_path.write_text(original, encoding="utf-8")

    with pytest.raises(ConfigError):
        read_project_settings(tmp_path)

    assert config_path.read_text(encoding="utf-8") == original


def test_missing_project_directory_is_an_error(tmp_path: Path) -> None:
    absent_directory = tmp_path / "missing"

    with pytest.raises(ConfigError):
        read_project_settings(absent_directory)
