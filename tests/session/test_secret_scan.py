"""Sentinel-secret acceptance tests across VAR-5 durable boundaries."""

from __future__ import annotations

from pathlib import Path

from varuna.redaction import REDACTION_MARKER
from varuna.session.projection import SQLiteProjection
from varuna.session.store import SessionRepository


def test_registered_secret_never_reaches_jsonl_blobs_or_sqlite(tmp_path: Path) -> None:
    secret = "sentinel-var5-secret"
    repository = SessionRepository(tmp_path / "canonical", known_secrets=(secret,))
    session = repository.create("session-a")
    blob = session.put_blob(f"output {secret}".encode())
    session.append(
        "tool_result_recorded",
        {
            "api_key": secret,
            "message": f"provider said {secret}",
            "blob": blob.model_dump(),
        },
    )
    session.close()
    projection = SQLiteProjection(tmp_path / "projection.sqlite3")
    projection.rebuild(repository, "session-a")
    projection.close()

    persisted = b"".join(
        path.read_bytes() for path in tmp_path.rglob("*") if path.is_file()
    )

    assert secret.encode() not in persisted
    assert REDACTION_MARKER.encode() in persisted


def test_registered_secret_in_mapping_keys_never_reaches_durable_storage(
    tmp_path: Path,
) -> None:
    secret = "key-sentinel-var5-secret"
    repository = SessionRepository(tmp_path / "canonical", known_secrets=(secret,))
    session = repository.create("session-a")
    session.append(
        "output_saved", {secret: "value", "nested": {f"prefix-{secret}": "safe"}}
    )
    session.put_blob(f'{{"{secret}":"safe"}}'.encode())
    session.close()
    projection = SQLiteProjection(tmp_path / "projection.sqlite3")
    projection.rebuild(repository, "session-a")
    projection.close()

    persisted = b"".join(
        path.read_bytes() for path in tmp_path.rglob("*") if path.is_file()
    )
    assert secret.encode() not in persisted
