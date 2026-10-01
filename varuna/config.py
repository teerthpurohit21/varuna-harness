"""Layered configuration and the on-disk locations Varuna owns.

Precedence, lowest to highest: built-in defaults, user config, project
config, environment, command line. Nothing here touches credentials -
those live in the OS keyring behind :mod:`varuna.auth` (plan section 09).
"""

from __future__ import annotations

import os
import tomllib
from collections.abc import Mapping
from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path
from typing import Any, Literal, TypeVar

from platformdirs import user_config_path, user_data_path
from pydantic import BaseModel, ConfigDict, ValidationError

from varuna.errors import ConfigError
from varuna.redaction import is_secret_field_name

APP_NAME = "varuna"

#: Per-project runtime state: session database, graph index, checkpoints.
#: Gitignored - per-developer, rebuilt on clone.
PROJECT_STATE_DIRNAME = ".varuna"
CONFIG_FILENAME = "config.toml"
SHARED_PROJECT_CONFIG_FILENAME = "varuna.toml"
LOCAL_PROJECT_CONFIG_FILENAME = "varuna.local.toml"
ENVIRONMENT_PREFIX = "VARUNA_"
PROJECT_CONFIG_FILENAME = SHARED_PROJECT_CONFIG_FILENAME
USER_CONFIG_FILENAME = CONFIG_FILENAME
PROJECT_CONFIG_TEMPLATE = "# Varuna project configuration.\n"

ConfigModel = TypeVar("ConfigModel", bound=BaseModel)


class ConfigLayer(StrEnum):
    """The ordered configuration sources Varuna accepts."""

    DEFAULTS = "defaults"
    USER = "user"
    SHARED_PROJECT = "shared_project"
    LOCAL_PROJECT = "local_project"
    ENVIRONMENT = "environment"
    CLI = "cli"


class FieldProvenance(BaseModel):
    """The winning source for one effective dotted configuration field."""

    model_config = ConfigDict(frozen=True)

    layer: ConfigLayer
    source: str


class LoadedConfig(BaseModel):
    """A frozen typed configuration value with field-level provenance."""

    model_config = ConfigDict(frozen=True, arbitrary_types_allowed=True)

    value: BaseModel
    provenance: Mapping[str, FieldProvenance]


class VarunaSettings(BaseModel):
    """The currently supported process-wide settings."""

    model_config = ConfigDict(extra="forbid", frozen=True, hide_input_in_errors=True)

    output_format: Literal["text", "json"] = "text"
    log_level: str = "INFO"


VarunaConfig = VarunaSettings


@dataclass(frozen=True, slots=True)
class ConfigLocations:
    """Paths considered by a read-only configuration load."""

    user_config: Path | None
    shared_project_config: Path | None
    local_project_config: Path | None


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
    project_root: Path | None = None,
    *,
    user_config_root: Path | None = None,
    cli_overrides: Mapping[str, object] | None = None,
) -> VarunaSettings:
    """Resolve the effective configuration for a project.

    Args:
        project_root: Project being operated on, or None for global only.

    Returns:
        The frozen, typed configuration and winning source for every field.
    """
    return load_with_provenance(
        project_root, user_config_root=user_config_root, cli_overrides=cli_overrides
    ).value


def load_with_provenance(
    project_root: Path | None = None,
    *,
    user_config_root: Path | None = None,
    cli_overrides: Mapping[str, object] | None = None,
) -> LoadedConfig:
    """Resolve the shared CLI settings and source evidence without writes."""
    user_root = user_config_dir() if user_config_root is None else user_config_root
    _validate_directory(user_root, allow_missing=True)
    if project_root is not None:
        _validate_directory(project_root)
    locations = config_locations(project_root)
    return load_typed(
        VarunaSettings,
        locations=ConfigLocations(
            user_config=user_root / CONFIG_FILENAME,
            shared_project_config=locations.shared_project_config,
            local_project_config=locations.local_project_config,
        ),
        environment=os.environ,
        cli_overrides=cli_overrides,
    )


def initialize_project(project_root: Path) -> tuple[Path, bool]:
    """Create the VAR-6 project marker without replacing an existing file."""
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
    """Read the shared project file through the source-aware typed boundary."""
    _validate_directory(project_root)
    return load_typed(
        VarunaSettings,
        locations=ConfigLocations(None, project_root / PROJECT_CONFIG_FILENAME, None),
        environment={},
    ).value


def _validate_directory(path: Path, *, allow_missing: bool = False) -> None:
    if (path.exists() or not allow_missing) and not path.is_dir():
        raise ConfigError(
            source=str(path),
            field="<directory>",
            expected="an existing directory",
            hint="Choose a directory for this configuration source.",
        )


def config_locations(project_root: Path | None = None) -> ConfigLocations:
    """Return standard paths without creating any files or directories."""
    return ConfigLocations(
        user_config=user_config_dir() / CONFIG_FILENAME,
        shared_project_config=(
            project_root / SHARED_PROJECT_CONFIG_FILENAME
            if project_root is not None
            else None
        ),
        local_project_config=(
            project_root / LOCAL_PROJECT_CONFIG_FILENAME
            if project_root is not None
            else None
        ),
    )


def load_typed(
    config_type: type[ConfigModel],
    *,
    locations: ConfigLocations,
    environment: Mapping[str, str] | None = None,
    cli_overrides: Mapping[str, object] | None = None,
) -> LoadedConfig:
    """Load a strict Pydantic configuration type from the approved layers."""
    defaults = _default_values(config_type)
    merged = dict(defaults)
    provenance = _provenance_for(defaults, ConfigLayer.DEFAULTS, "built-in defaults")
    for layer, path in _file_layers(locations):
        values = _read_toml(path, layer)
        merged = _merge_values(merged, values)
        provenance.update(_provenance_for(values, layer, str(path)))
    environment_values = _environment_values(
        os.environ if environment is None else environment
    )
    merged = _merge_values(merged, environment_values)
    provenance.update(
        _provenance_for(environment_values, ConfigLayer.ENVIRONMENT, "environment")
    )
    cli_values = _normalise_overrides(cli_overrides or {})
    merged = _merge_values(merged, cli_values)
    provenance.update(_provenance_for(cli_values, ConfigLayer.CLI, "command line"))
    return LoadedConfig(
        value=_validate(config_type, merged, provenance), provenance=provenance
    )


def _default_values(config_type: type[ConfigModel]) -> dict[str, Any]:
    try:
        return config_type.model_validate({}).model_dump(mode="python")
    except ValidationError as error:
        raise ConfigError(
            source="built-in defaults",
            field="<root>",
            expected="a valid configuration schema with defaults",
            hint="Provide defaults for required configuration fields.",
        ) from error


def _file_layers(locations: ConfigLocations) -> tuple[tuple[ConfigLayer, Path], ...]:
    paths = (
        (ConfigLayer.USER, locations.user_config),
        (ConfigLayer.SHARED_PROJECT, locations.shared_project_config),
        (ConfigLayer.LOCAL_PROJECT, locations.local_project_config),
    )
    return tuple((layer, path) for layer, path in paths if path is not None)


def _read_toml(path: Path, layer: ConfigLayer) -> dict[str, Any]:
    if not path.is_file():
        return {}
    try:
        with path.open("rb") as config_file:
            values = tomllib.load(config_file)
    except tomllib.TOMLDecodeError:
        raise ConfigError(
            source=str(path),
            field="<document>",
            expected="valid TOML",
            hint="Repair the TOML syntax and try again.",
        ) from None
    except OSError as error:
        raise ConfigError(
            source=str(path),
            field="<document>",
            expected="readable TOML",
            hint="Check the file permissions and try again.",
        ) from error
    _ensure_safe_keys(values, source=str(path))
    return values


def _environment_values(environment: Mapping[str, str]) -> dict[str, Any]:
    values: dict[str, Any] = {}
    for name, value in environment.items():
        if name.startswith(ENVIRONMENT_PREFIX):
            dotted_name = (
                name.removeprefix(ENVIRONMENT_PREFIX).lower().replace("__", ".")
            )
            _set_dotted_value(values, dotted_name, value, source="environment")
    _ensure_safe_keys(values, source="environment")
    return values


def _normalise_overrides(overrides: Mapping[str, object]) -> dict[str, Any]:
    values: dict[str, Any] = {}
    for name, value in overrides.items():
        _set_dotted_value(values, name, value, source="command line")
    _ensure_safe_keys(values, source="command line")
    return values


def _set_dotted_value(
    values: dict[str, Any],
    dotted_name: str,
    value: object,
    *,
    source: str,
) -> None:
    current = values
    parts = dotted_name.split(".")
    for part in parts[:-1]:
        existing = current.get(part)
        if existing is None:
            nested: dict[str, Any] = {}
            current[part] = nested
            current = nested
        elif isinstance(existing, dict):
            current = existing
        else:
            _raise_path_conflict(source, dotted_name)
    if isinstance(current.get(parts[-1]), Mapping):
        _raise_path_conflict(source, dotted_name)
    current[parts[-1]] = value


def _raise_path_conflict(source: str, field: str) -> None:
    raise ConfigError(
        source=source,
        field=field,
        expected="a non-conflicting dotted configuration path",
        hint="Choose either the parent field or its nested fields, not both.",
    )


def _ensure_safe_keys(
    values: Mapping[str, Any], *, source: str, prefix: str = ""
) -> None:
    for name, value in values.items():
        field = f"{prefix}.{name}" if prefix else name
        if is_secret_field_name(name):
            raise ConfigError(
                source=source,
                field=field,
                expected="a non-secret configuration field",
                hint="Store credentials in the OS keyring or environment boundary.",
            )
        if isinstance(value, Mapping):
            _ensure_safe_keys(value, source=source, prefix=field)


def _merge_values(base: dict[str, Any], override: Mapping[str, Any]) -> dict[str, Any]:
    merged = dict(base)
    for name, value in override.items():
        existing = merged.get(name)
        if isinstance(existing, Mapping) and isinstance(value, Mapping):
            merged[name] = _merge_values(dict(existing), value)
        else:
            merged[name] = value
    return merged


def _provenance_for(
    values: Mapping[str, Any],
    layer: ConfigLayer,
    source: str,
    prefix: str = "",
) -> dict[str, FieldProvenance]:
    provenance: dict[str, FieldProvenance] = {}
    for name, value in values.items():
        field = f"{prefix}.{name}" if prefix else name
        if isinstance(value, Mapping):
            provenance.update(_provenance_for(value, layer, source, field))
        else:
            provenance[field] = FieldProvenance(layer=layer, source=source)
    return provenance


def _validate(
    config_type: type[ConfigModel],
    values: Mapping[str, Any],
    provenance: Mapping[str, FieldProvenance],
) -> ConfigModel:
    try:
        return config_type.model_validate(values)
    except ValidationError as error:
        detail = error.errors()[0]
        field = ".".join(str(part) for part in detail["loc"]) or "<root>"
        source = provenance.get(
            field,
            FieldProvenance(layer=ConfigLayer.DEFAULTS, source="built-in defaults"),
        ).source
        raise ConfigError(
            source=source,
            field=field,
            expected=str(detail["type"]).replace("_", " "),
            hint="Correct the field type or remove the unsupported field.",
        ) from None
