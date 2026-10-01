"""Contract tests for secret-free credential listing."""

from __future__ import annotations

import json
from pathlib import Path

from typer.testing import CliRunner
from varuna.auth.credential import CredentialSummary
from varuna.auth.store import CredentialCatalog
from varuna.cli import app

runner = CliRunner()


def _catalog(path: Path, *summaries: CredentialSummary) -> None:
    path.write_text(
        CredentialCatalog(credentials=summaries).model_dump_json(), encoding="utf-8"
    )


def test_auth_list_outputs_sorted_persistent_and_environment_summaries(
    monkeypatch, tmp_path: Path
) -> None:
    data_dir = tmp_path / "data"
    data_dir.mkdir()
    _catalog(
        data_dir / "credentials.json",
        CredentialSummary(id="openai-work", provider="openai", label="work"),
        CredentialSummary(id="anthropic-personal", provider="anthropic"),
    )
    monkeypatch.setattr("varuna.cli.user_data_dir", lambda: data_dir)
    monkeypatch.setenv("OPENAI_API_KEY", "openai-secret")
    monkeypatch.setenv("ANTHROPIC_API_KEY", "anthropic-secret")

    result = runner.invoke(app, ["auth", "list"])

    assert result.exit_code == 0, result.output
    assert result.output == (
        '[{"id":"anthropic-personal","kind":"api_key","label":null,'
        '"persistent":true,"provider":"anthropic"},'
        '{"id":"environment:ANTHROPIC_API_KEY","kind":"api_key",'
        '"label":"ANTHROPIC_API_KEY","persistent":false,"provider":"anthropic"},'
        '{"id":"openai-work","kind":"api_key","label":"work",'
        '"persistent":true,"provider":"openai"},'
        '{"id":"environment:OPENAI_API_KEY","kind":"api_key",'
        '"label":"OPENAI_API_KEY","persistent":false,"provider":"openai"}]\n'
    )
    assert "openai-secret" not in result.output
    assert "anthropic-secret" not in result.output


def test_auth_list_returns_empty_json_without_creating_data_dir(
    monkeypatch, tmp_path: Path
) -> None:
    data_dir = tmp_path / "missing-data"
    monkeypatch.setattr("varuna.cli.user_data_dir", lambda: data_dir)
    monkeypatch.delenv("OPENAI_API_KEY", raising=False)
    monkeypatch.delenv("ANTHROPIC_API_KEY", raising=False)

    result = runner.invoke(app, ["auth", "list"])

    assert result.exit_code == 0, result.output
    assert result.output == "[]\n"
    assert not data_dir.exists()


def test_auth_list_reports_invalid_catalog_without_secret_or_traceback(
    monkeypatch, tmp_path: Path
) -> None:
    data_dir = tmp_path / "data"
    data_dir.mkdir()
    secret = "catalog-secret-never-displayed"
    (data_dir / "credentials.json").write_text(
        json.dumps({"credentials": secret}), encoding="utf-8"
    )
    monkeypatch.setattr("varuna.cli.user_data_dir", lambda: data_dir)
    monkeypatch.delenv("OPENAI_API_KEY", raising=False)
    monkeypatch.delenv("ANTHROPIC_API_KEY", raising=False)

    result = runner.invoke(app, ["auth", "list"])

    assert result.exit_code == 1
    assert "Credential catalog is unreadable or invalid." in result.output
    assert secret not in result.output
    assert "Traceback" not in result.output
