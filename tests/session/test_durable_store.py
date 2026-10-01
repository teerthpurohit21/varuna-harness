"""Acceptance tests for canonical JSONL session storage."""

from __future__ import annotations

from pathlib import Path

import pytest
from varuna.errors import SessionBusyError, SessionCorruptError
from varuna.session.store import SessionHandle, SessionRepository


def test_jsonl_session_replays_in_sequence_after_restart(tmp_path: Path) -> None:
    repository = SessionRepository(tmp_path)
    session = repository.create("session-a")
    session.append("step_started", {"goal": "write durable state"})
    session.close()

    resumed = repository.resume("session-a")
    events = resumed.replay()

    assert [event.sequence for event in events] == [1, 2]
    assert [event.type for event in events] == ["session_started", "step_started"]
    resumed.close()


def test_second_writer_is_rejected_while_the_first_owns_the_session(
    tmp_path: Path,
) -> None:
    repository = SessionRepository(tmp_path)
    first = repository.create("session-a")

    with pytest.raises(SessionBusyError):
        repository.resume("session-a")

    first.close()


def test_incomplete_tail_is_preserved_then_recovered_without_rewriting_history(
    tmp_path: Path,
) -> None:
    repository = SessionRepository(tmp_path)
    session = repository.create("session-a")
    session.close()
    event_path = tmp_path / "sessions" / "session-a.jsonl"
    valid_history = event_path.read_bytes()
    event_path.write_bytes(valid_history + b'{"incomplete":')

    recovered = repository.resume("session-a")
    events = recovered.replay()

    assert events[-1].type == "session_recovered"
    assert event_path.read_bytes().startswith(valid_history)
    assert list((tmp_path / "recovery").glob("session-a-*.tail"))
    recovered.close()


def test_interior_corruption_and_sequence_gaps_fail_loudly(tmp_path: Path) -> None:
    repository = SessionRepository(tmp_path)
    session = repository.create("session-a")
    session.append("step_started", {"goal": "test corruption"})
    session.close()
    event_path = tmp_path / "sessions" / "session-a.jsonl"
    lines = event_path.read_text(encoding="utf-8").splitlines()
    event_path.write_text(f"{lines[0]}\nnot-json\n{lines[1]}\n", encoding="utf-8")

    with pytest.raises(SessionCorruptError):
        repository.read("session-a")


def test_complete_event_without_a_final_newline_is_not_discarded(
    tmp_path: Path,
) -> None:
    repository = SessionRepository(tmp_path)
    session = repository.create("session-a")
    session.close()
    event_path = tmp_path / "sessions" / "session-a.jsonl"
    event_path.write_bytes(event_path.read_bytes().rstrip(b"\n"))

    with pytest.raises(SessionCorruptError):
        repository.resume("session-a")


def test_blob_is_durable_before_an_event_references_it(tmp_path: Path) -> None:
    repository = SessionRepository(tmp_path)
    session = repository.create("session-a")

    blob = session.put_blob(b"large durable payload")
    session.append("output_saved", {"blob": blob.model_dump(mode="json")})

    assert (tmp_path / "blobs" / blob.sha256).read_bytes() == b"large durable payload"
    assert session.replay()[-1].payload["blob"]["sha256"] == blob.sha256
    session.close()


def test_session_identifier_cannot_escape_the_storage_root(tmp_path: Path) -> None:
    repository = SessionRepository(tmp_path)

    with pytest.raises(SessionCorruptError):
        repository.create("../outside")


def test_failed_resume_releases_writer_ownership(tmp_path: Path) -> None:
    repository = SessionRepository(tmp_path)
    session = repository.create("session-a")
    session.close()
    original = session.event_path.read_bytes()
    session.event_path.write_bytes(b"not-json\n")

    with pytest.raises(SessionCorruptError) as failure:
        repository.resume("session-a")

    session.event_path.write_bytes(original)
    resumed = repository.resume("session-a")
    resumed.close()
    assert failure.value is not None


def test_failed_create_releases_writer_ownership(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repository = SessionRepository(tmp_path)
    original_append = SessionHandle.append

    def fail_append(self: SessionHandle, event_type: str, payload: dict) -> None:
        raise OSError("injected disk failure")

    monkeypatch.setattr(SessionHandle, "append", fail_append)
    with pytest.raises(OSError) as failure:
        repository.create("session-a")

    monkeypatch.setattr(SessionHandle, "append", original_append)
    session = repository.create("session-a")
    session.close()
    assert failure.value is not None
