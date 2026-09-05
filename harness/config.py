"""Layered configuration and the on-disk locations Harness owns.

Precedence, lowest to highest: built-in defaults, user config, project
config, environment, command line. Nothing here touches credentials -
those live in the OS keyring behind :mod:`harness.auth` (plan section 09).
"""

from __future__ import annotations

from pathlib import Path

from platformdirs import user_config_path, user_data_path

APP_NAME = "harness"

#: Per-project runtime state: session database, graph index, checkpoints.
#: Gitignored - per-developer, rebuilt on clone.
PROJECT_STATE_DIRNAME = ".harness"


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


def load(project_root: Path | None = None) -> dict[str, object]:
    """Resolve the effective configuration for a project.

    Args:
        project_root: Project being operated on, or None for global only.

    Returns:
        The merged configuration mapping.
    """
    raise NotImplementedError("phase 0")
