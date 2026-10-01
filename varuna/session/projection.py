"""Disposable SQLite projection rebuilt exclusively from canonical JSONL."""

from __future__ import annotations

import json
import os
import sqlite3
import uuid
from hashlib import sha256
from pathlib import Path

from varuna.session.store import SessionEvent, SessionRepository


class SQLiteProjection:
    """A query-only SQLite projection that never becomes session authority."""

    def __init__(self, path: Path) -> None:
        self.path = path
        self.connection = self._connect_or_quarantine()
        initialized = False
        try:
            self._create_schema()
            initialized = True
        finally:
            if not initialized:
                self.connection.close()

    def rebuild(self, repository: SessionRepository, session_id: str) -> None:
        """Replace one projection slice from strict canonical replay."""
        events = repository.read(session_id)
        digest = repository.stream_digest(session_id)
        with self.connection:
            self.connection.execute(
                "DELETE FROM events WHERE session_id = ?", (session_id,)
            )
            self.connection.execute(
                "DELETE FROM cursors WHERE session_id = ?", (session_id,)
            )
            self.connection.executemany(
                "INSERT INTO events VALUES (?, ?, ?, ?, ?, ?)",
                tuple(_projection_row(event) for event in events),
            )
            last_event = events[-1]
            projection_digest = self._projection_digest(session_id)
            self.connection.execute(
                "INSERT INTO cursors VALUES (?, ?, ?, ?, ?)",
                (
                    session_id,
                    last_event.sequence,
                    last_event.event_id,
                    digest,
                    projection_digest,
                ),
            )

    def is_current(self, repository: SessionRepository, session_id: str) -> bool:
        """Detect projection drift by comparing its cursor to canonical bytes."""
        row = self.connection.execute(
            "SELECT source_digest, projection_digest FROM cursors WHERE session_id = ?",
            (session_id,),
        ).fetchone()
        return (
            row is not None
            and row[0] == repository.stream_digest(session_id)
            and row[1] == self._projection_digest(session_id)
        )

    def event_count(self, session_id: str) -> int:
        """Return the derived event count for a session."""
        row = self.connection.execute(
            "SELECT count(*) FROM events WHERE session_id = ?", (session_id,)
        ).fetchone()
        return int(row[0])

    def events(self, session_id: str) -> tuple[dict[str, object], ...]:
        """Return derived rows for inspection; callers still trust JSONL first."""
        rows = self.connection.execute(
            "SELECT sequence, event_id, type, payload FROM events WHERE session_id = ? ORDER BY sequence",
            (session_id,),
        ).fetchall()
        return tuple(
            {
                "sequence": row[0],
                "event_id": row[1],
                "type": row[2],
                "payload": json.loads(row[3]),
            }
            for row in rows
        )

    def close(self) -> None:
        """Close the disposable projection connection."""
        self.connection.close()

    def _connect_or_quarantine(self) -> sqlite3.Connection:
        if not self.path.exists():
            return sqlite3.connect(self.path)
        connection: sqlite3.Connection | None = None
        try:
            # Read-only inspection preserves crash sidecars before quarantine.
            connection = sqlite3.connect(
                self.path.resolve().as_uri() + "?mode=ro", uri=True
            )
            result = connection.execute("PRAGMA integrity_check").fetchone()
            if result != ("ok",):
                raise sqlite3.DatabaseError("integrity check failed")
        except sqlite3.DatabaseError:
            if connection is not None:
                connection.close()
                connection = None
            self._quarantine()
        finally:
            if connection is not None:
                connection.close()
        return sqlite3.connect(self.path)

    def _quarantine(self) -> None:
        quarantine_name = f"{self.path.name}.corrupt-{uuid.uuid4().hex}"
        for suffix in ("", "-wal", "-shm", "-journal"):
            source = self.path.with_name(self.path.name + suffix)
            if source.exists():
                os.replace(source, self.path.with_name(quarantine_name + suffix))

    def _create_schema(self) -> None:
        self.connection.execute(
            "CREATE TABLE IF NOT EXISTS events (session_id TEXT, sequence INTEGER, event_id TEXT, type TEXT, payload TEXT, recorded_at TEXT, PRIMARY KEY(session_id, sequence))"
        )
        self.connection.execute(
            "CREATE TABLE IF NOT EXISTS cursors (session_id TEXT PRIMARY KEY, sequence INTEGER, event_id TEXT, source_digest TEXT, projection_digest TEXT)"
        )
        columns = {
            row[1] for row in self.connection.execute("PRAGMA table_info(cursors)")
        }
        if "projection_digest" not in columns:
            self.connection.execute(
                "ALTER TABLE cursors ADD COLUMN projection_digest TEXT"
            )
        self.connection.commit()

    def _projection_digest(self, session_id: str) -> str:
        rows = self.connection.execute(
            "SELECT sequence, event_id, type, payload, recorded_at FROM events WHERE session_id = ? ORDER BY sequence",
            (session_id,),
        ).fetchall()
        payload = json.dumps(rows, separators=(",", ":"), ensure_ascii=True)
        return sha256(payload.encode("utf-8")).hexdigest()


def _projection_row(event: SessionEvent) -> tuple[str, int, str, str, str, str]:
    return (
        event.session_id,
        event.sequence,
        event.event_id,
        event.type,
        json.dumps(event.payload, separators=(",", ":"), sort_keys=True),
        event.recorded_at.isoformat(),
    )
