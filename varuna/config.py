"""Layered configuration and the on-disk locations Varuna owns.

Precedence, lowest to highest: built-in defaults, user config, project
config, environment, command line. Nothing here touches credentials -
those live in the OS keyring behind :mod:`varuna.auth` (plan section 09).
"""

from __future__ import annotations

import tomllib
from pathlib import Path
from typing import Literal

from platformdirs import user_config_path, user_data_path
from pydantic import BaseModel, ConfigDict, ValidationError

from varuna.errors import ConfigError

APP_NAME = "varuna"

#: Per-project runtime state: session database, graph index, checkpoints.
#: Gitignored - per-developer, rebuilt on clone.
PROJECT_STATE_DIRNAME = ".varuna"
PROJECT_CONFIG_FILENAME = "varuna.toml"
USER_CONFIG_FILENAME = "config.toml"
PROJECT_CONFIG_TEMPLATE = "# Varuna project configuration.\n"


class VarunaSettings(BaseModel):
    """Validated non-secret settings shared by config sources."""

    model_config = ConfigDict(
        extra="forbid", frozen=True, strict=True, hide_input_in_errors=True
    )

    output_format: Literal["text", "json"] = "text"


def initialize_project(project_root: Path) -> tuple[Path, bool]:
    """Create the shared project config without replacing an existing file."""
    config_path = project_root / PROJECT_CONFIG_FILENAME
    try:
        with config_path.open("x", encoding="utf-8", newline="\n") as config_file:
            config_file.write(PROJECT_CONFIG_TEMPLATE)
    except FileExistsError:
        if not config_path.is_file():
            raise
        return config_path, False
    return config_path, True


def read_project_settings(project_root: Path) -> VarunaSettings:
    """Read and validate shared project settings without writing state."""
    values = _read_settings_file(_project_config_path(project_root))
    return VarunaSettings.model_validate(values)


def _project_config_path(project_root: Path) -> Path:
    if not project_root.is_dir():
        raise ConfigError(f"Project directory does not exist: {project_root}")
    return project_root / PROJECT_CONFIG_FILENAME


def _read_settings_file(config_path: Path) -> dict[str, object]:
    try:
        with config_path.open("rb") as config_file:
            values = tomllib.load(config_file)
    except FileNotFoundError:
        return {}
    except tomllib.TOMLDecodeError as error:
        raise ConfigError(f"Malformed TOML in {config_path}") from error
    except OSError as error:
        raise ConfigError(f"Unable to read project config: {config_path}") from error

    try:
        settings = VarunaSettings.model_validate(values)
    except ValidationError as error:
        raise ConfigError(f"Invalid settings in {config_path}: {error}") from error
    return settings.model_dump(exclude_unset=True)


def user_config_dir() -> Path:
    """Global configuration, shared across every project."""
    return user_config_path(APP_NAME)


def user_data_dir() -> Path:
    """Global data: trust decisions, credential index, provider metadata."""
    return user_data_path(APP_NAME)


def project_state_dir(project_root: Path) -> Path:
    """Per-project state directory.

    Asking for the path does not create it; creation is the caller's
    decision, so a read-only command never leaves a directory behind.
    """
    return project_root / PROJECT_STATE_DIRNAME


def load(
    project_root: Path | None = None, *, user_config_root: Path | None = None
) -> VarunaSettings:
    """Merge built-in, user, and shared-project settings without writes.

    Args:
        project_root: Project being operated on, or None for user-wide only.
        user_config_root: Injected user config location for isolated callers.

    Returns:
        The validated effective settings for the implemented sources.
    """
    user_root = user_config_dir() if user_config_root is None else user_config_root
    if user_root.exists() and not user_root.is_dir():
        raise ConfigError(f"User config directory is not a directory: {user_root}")
    values = _read_settings_file(user_root / USER_CONFIG_FILENAME)
    if project_root is not None:
        values.update(_read_settings_file(_project_config_path(project_root)))
    return VarunaSettings.model_validate(values)
