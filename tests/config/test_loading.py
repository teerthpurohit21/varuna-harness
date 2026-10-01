"""Behavioural tests for the typed, read-only configuration boundary."""

from __future__ import annotations

import traceback
from pathlib import Path

import pytest
from pydantic import BaseModel, ConfigDict
from varuna.config import ConfigLayer, ConfigLocations, load_typed
from varuna.errors import ConfigError


class ExampleConfig(BaseModel):
    """A small feature schema used to verify generic loader contracts."""

    model_config = ConfigDict(extra="forbid", frozen=True)

    retries: int = 1
    labels: list[str] = ["default"]


def _locations(tmp_path: Path) -> ConfigLocations:
    return ConfigLocations(
        user_config=tmp_path / "user.toml",
        shared_project_config=tmp_path / "varuna.toml",
        local_project_config=tmp_path / "varuna.local.toml",
    )


def test_load_typed_applies_precedence_and_records_leaf_provenance(
    tmp_path: Path,
) -> None:
    locations = _locations(tmp_path)
    locations.user_config.write_text('retries = 2\nlabels = ["user"]\n')
    locations.shared_project_config.write_text('retries = 3\nlabels = ["shared"]\n')
    locations.local_project_config.write_text('retries = 4\nlabels = ["local"]\n')

    loaded = load_typed(
        ExampleConfig,
        locations=locations,
        environment={"VARUNA_RETRIES": "5"},
        cli_overrides={"retries": 6},
    )

    assert loaded.value.retries == 6
    assert loaded.value.labels == ["local"]
    assert loaded.provenance["retries"].layer is ConfigLayer.CLI
    assert loaded.provenance["labels"].layer is ConfigLayer.LOCAL_PROJECT


def test_load_typed_rejects_unknown_key_without_echoing_secret_value(
    tmp_path: Path,
) -> None:
    secret = "sentinel-never-display"
    locations = _locations(tmp_path)
    locations.user_config.write_text(f'api_key = "{secret}"\n')

    with pytest.raises(ConfigError) as raised:
        load_typed(ExampleConfig, locations=locations)

    assert "api_key" in str(raised.value)
    assert secret not in str(raised.value)


def test_load_typed_redacts_access_key_from_the_formatted_exception(
    tmp_path: Path,
) -> None:
    secret = "sentinel-never-display"

    with pytest.raises(ConfigError) as raised:
        load_typed(
            ExampleConfig,
            locations=_locations(tmp_path),
            environment={"VARUNA_ACCESS_KEY": secret},
        )

    rendered = "".join(traceback.format_exception(raised.type, raised.value, None))

    assert "access_key" in rendered
    assert secret not in rendered


def test_load_typed_rejects_malformed_toml_with_its_source(tmp_path: Path) -> None:
    locations = _locations(tmp_path)
    locations.shared_project_config.write_text("retries = [\n")

    with pytest.raises(ConfigError) as raised:
        load_typed(ExampleConfig, locations=locations)

    assert str(locations.shared_project_config) in str(raised.value)


def test_load_typed_is_read_only_when_no_layers_exist(tmp_path: Path) -> None:
    locations = _locations(tmp_path)

    loaded = load_typed(ExampleConfig, locations=locations)

    assert loaded.value.retries == 1
    assert not any(tmp_path.iterdir())


def test_load_typed_honours_an_explicitly_empty_environment(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("VARUNA_RETRIES", "9")

    loaded = load_typed(ExampleConfig, locations=_locations(tmp_path), environment={})

    assert loaded.value.retries == 1


def test_load_typed_rejects_conflicting_environment_paths(tmp_path: Path) -> None:
    with pytest.raises(ConfigError) as raised:
        load_typed(
            ExampleConfig,
            locations=_locations(tmp_path),
            environment={"VARUNA_A": "value", "VARUNA_A__B": "value"},
        )

    assert raised.value.source == "environment"


def test_load_typed_rejects_conflicting_command_line_paths(tmp_path: Path) -> None:
    with pytest.raises(ConfigError) as raised:
        load_typed(
            ExampleConfig,
            locations=_locations(tmp_path),
            cli_overrides={"a": "value", "a.b": "value"},
        )

    assert raised.value.source == "command line"
