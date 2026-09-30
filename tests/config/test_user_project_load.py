"""Behavioural tests for default, user, and shared-project precedence."""

from __future__ import annotations

from pathlib import Path

import pytest
from varuna.config import load
from varuna.errors import ConfigError

USER_CONFIG_FILENAME = "config.toml"
PROJECT_CONFIG_FILENAME = "varuna.toml"


def test_user_setting_applies_when_project_file_is_absent(tmp_path: Path) -> None:
    project_root = tmp_path / "project"
    user_root = tmp_path / "user"
    project_root.mkdir()
    user_root.mkdir()
    (user_root / USER_CONFIG_FILENAME).write_text(
        'output_format = "json"\n', encoding="utf-8"
    )

    assert load(project_root, user_config_root=user_root).output_format == "json"


def test_project_setting_overrides_user_setting(tmp_path: Path) -> None:
    project_root = tmp_path / "project"
    user_root = tmp_path / "user"
    project_root.mkdir()
    user_root.mkdir()
    (user_root / USER_CONFIG_FILENAME).write_text(
        'output_format = "json"\n', encoding="utf-8"
    )
    (project_root / PROJECT_CONFIG_FILENAME).write_text(
        'output_format = "text"\n', encoding="utf-8"
    )

    assert load(project_root, user_config_root=user_root).output_format == "text"


def test_absent_files_use_defaults_without_creating_config_dirs(tmp_path: Path) -> None:
    project_root = tmp_path / "project"
    user_root = tmp_path / "user"
    project_root.mkdir()

    settings = load(project_root, user_config_root=user_root)

    assert (
        settings.output_format == "text"
        and not user_root.exists()
        and list(project_root.iterdir()) == []
    )


def test_invalid_user_setting_reports_its_file_without_value(tmp_path: Path) -> None:
    project_root = tmp_path / "project"
    user_root = tmp_path / "user"
    project_root.mkdir()
    user_root.mkdir()
    user_path = user_root / USER_CONFIG_FILENAME
    sentinel = "SENSITIVE_USER_SENTINEL"
    user_path.write_text(f'output_format = "{sentinel}"\n', encoding="utf-8")

    with pytest.raises(ConfigError) as caught:
        load(project_root, user_config_root=user_root)

    assert str(user_path) in str(caught.value) and sentinel not in str(caught.value)
