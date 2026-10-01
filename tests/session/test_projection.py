"""Acceptance tests for the optional, rebuildable SQLite projection."""

from __future__ import annotations

import sqlite3
from pathlib import Path

import pytest
from varuna.session.projection import SQLiteProjection
from varuna.session.store import SessionRepository


def test_projection_rebuilds_from_jsonl_and_quarantines_a_bad_database(
    tmp_path: Path,
) -> None:
    repository = SessionRepository(tmp_path / "canonical")
    session = repository.create("session-a")
    session.append("step_started", {"goal": "derive sqlite"})
    session.close()
    projection_path = tmp_path / "projection.sqlite3"
    projection = SQLiteProjection(projection_path)

    projection.rebuild(repository, "session-a")
    assert projection.event_count("session-a") == 2
    projection.close()
    projection_path.write_bytes(b"not a sqlite database")

    recovered = SQLiteProjection(projection_path)
    recovered.rebuild(repository, "session-a")

    assert recovered.event_count("session-a") == 2
    assert list(tmp_path.glob("projection.sqlite3.corrupt-*"))
    recovered.close()


def test_projection_drift_never_changes_canonical_replay(tmp_path: Path) -> None:
    repository = SessionRepository(tmp_path / "canonical")
    session = repository.create("session-a")
    session.append("step_started", {"goal": "canonical wins"})
    session.close()
    projection = SQLiteProjection(tmp_path / "projection.sqlite3")
    projection.rebuild(repository, "session-a")
    assert projection.is_current(repository, "session-a")
    resumed = repository.resume("session-a")
    resumed.append("step_finished", {})
    resumed.close()
    assert not projection.is_current(repository, "session-a")
    projection.connection.execute(
        "UPDATE events SET type = 'tampered' WHERE session_id = ? AND sequence = ?",
        ("session-a", 2),
    )
    projection.connection.commit()

    projection.rebuild(repository, "session-a")

    assert projection.events("session-a")[-1]["type"] == "step_finished"
    assert repository.read("session-a")[-1].type == "step_finished"
    projection.close()


def test_corrupt_projection_quarantines_all_sidecars(tmp_path: Path) -> None:
    path = tmp_path / "projection.sqlite3"
    path.write_bytes(b"invalid database")
    contents = {
        suffix: f"preserved {suffix}".encode()
        for suffix in ("-wal", "-shm", "-journal")
    }
    for suffix, content in contents.items():
        path.with_name(path.name + suffix).write_bytes(content)

    projection = SQLiteProjection(path)
    try:
        quarantine = next(tmp_path.glob("projection.sqlite3.corrupt-*"))
        for suffix, content in contents.items():
            assert (
                quarantine.with_name(quarantine.name + suffix).read_bytes() == content
            )
            assert not path.with_name(path.name + suffix).exists()
    finally:
        projection.close()


def test_schema_failure_closes_projection_connection(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    connections: list[sqlite3.Connection] = []
    original_connect = sqlite3.connect

    def capture_connection(path: Path) -> sqlite3.Connection:
        connection = original_connect(path)
        connections.append(connection)
        return connection

    def fail_schema(self: SQLiteProjection) -> None:
        raise sqlite3.DatabaseError("injected schema failure")

    monkeypatch.setattr(sqlite3, "connect", capture_connection)
    monkeypatch.setattr(SQLiteProjection, "_create_schema", fail_schema)
    with pytest.raises(sqlite3.DatabaseError):
        SQLiteProjection(tmp_path / "projection.sqlite3")
    with pytest.raises(sqlite3.ProgrammingError, match="closed"):
        connections[0].execute("SELECT 1")
