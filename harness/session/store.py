"""The session database (plan section 12).

One SQLite file per project under ``.harness/``. Holds the **durable**
channel - turns, steps, tool calls and results, diffs, approvals, verify
runs, escalation events, the cost ledger. Live status is not stored here,
and nothing resumes from presentation state (plan section 04).
"""

from __future__ import annotations

from pathlib import Path


class SessionStore:
    """Durable, append-ordered session state."""

    def __init__(self, path: Path) -> None:
        self._path = path

    def open(self) -> None:
        """Open the database and apply migrations. WAL mode, for concurrency."""
        raise NotImplementedError("phase 0")

    def close(self) -> None:
        """Flush and close. Safe to call more than once."""
        raise NotImplementedError("phase 0")
