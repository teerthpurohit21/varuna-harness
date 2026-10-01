"""Canonical append-only JSONL session storage and durable blob references."""

from __future__ import annotations

import hashlib
import os
import re
import uuid
from collections.abc import Sequence
from datetime import UTC, datetime
from pathlib import Path
from typing import Any, BinaryIO

from pydantic import BaseModel, ConfigDict, Field, ValidationError

from varuna.errors import SessionBusyError, SessionCorruptError
from varuna.redaction import redact_value

SCHEMA_VERSION = 1
FIRST_SEQUENCE = 1
SESSION_ID_PATTERN = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$")


class BlobReference(BaseModel):
    """Content-addressed durable payload metadata."""

    model_config = ConfigDict(frozen=True)

    sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    size_bytes: int = Field(ge=0)


class SessionEvent(BaseModel):
    """One immutable canonical JSONL event envelope."""

    model_config = ConfigDict(frozen=True)

    schema_version: int = SCHEMA_VERSION
    event_id: str = Field(min_length=1)
    session_id: str = Field(min_length=1)
    sequence: int = Field(ge=FIRST_SEQUENCE)
    recorded_at: datetime
    type: str = Field(min_length=1)
    payload: dict[str, Any]

    @classmethod
    def create(
        cls,
        session_id: str,
        sequence: int,
        event_type: str,
        payload: dict[str, Any],
        known_secrets: Sequence[str],
    ) -> SessionEvent:
        """Create an event with a UTC recording time and opaque identity."""
        return cls(
            event_id=str(uuid.uuid4()),
            session_id=session_id,
            sequence=sequence,
            recorded_at=datetime.now(UTC),
            type=event_type,
            payload=redact_value(payload, known_secrets=known_secrets),
        )


class SessionRepository:
    """Locates canonical sessions, blobs, locks, and recovery artifacts."""

    def __init__(self, root: Path, *, known_secrets: Sequence[str] = ()) -> None:
        self._root = root
        self._known_secrets = tuple(known_secrets)

    def create(self, session_id: str | None = None) -> SessionHandle:
        """Create one newly owned canonical session."""
        identifier = _validate_session_id(session_id or str(uuid.uuid4()))
        handle = SessionHandle(self, identifier)
        handle.acquire()
        initialized = False
        try:
            if handle.event_path.exists():
                raise SessionCorruptError(f"Session '{identifier}' already exists.")
            handle.append("session_started", {})
            initialized = True
            return handle
        finally:
            if not initialized:
                handle.close()

    def resume(self, session_id: str) -> SessionHandle:
        """Acquire a session for restart-safe recovery and new durable work."""
        handle = SessionHandle(self, _validate_session_id(session_id))
        handle.acquire()
        initialized = False
        try:
            handle.recover_tail()
            handle.replay()
            initialized = True
            return handle
        finally:
            if not initialized:
                handle.close()

    def read(self, session_id: str) -> tuple[SessionEvent, ...]:
        """Strictly replay a session without acquiring writer ownership."""
        return SessionHandle(self, _validate_session_id(session_id)).replay()

    def event_path(self, session_id: str) -> Path:
        """Return a deterministic session stream path."""
        return self._root / "sessions" / f"{session_id}.jsonl"

    @property
    def known_secrets(self) -> tuple[str, ...]:
        """Return registered exact secrets for durable-boundary redaction only."""
        return self._known_secrets

    def blob_path(self, sha256: str) -> Path:
        """Return a deterministic blob path for a digest."""
        return self._root / "blobs" / sha256

    def recovery_path(self, session_id: str) -> Path:
        """Return a unique artifact path for rejected incomplete tail bytes."""
        return self._root / "recovery" / f"{session_id}-{uuid.uuid4().hex}.tail"

    def stream_digest(self, session_id: str) -> str:
        """Return byte-level integrity evidence for the canonical event stream."""
        return hashlib.sha256(
            self.event_path(_validate_session_id(session_id)).read_bytes()
        ).hexdigest()


class SessionHandle:
    """The single-writer handle for one session's canonical event stream."""

    def __init__(self, repository: SessionRepository, session_id: str) -> None:
        self._repository = repository
        self.session_id = session_id
        self._lock_file: BinaryIO | None = None

    @property
    def event_path(self) -> Path:
        """Return the authoritative JSONL path for this handle."""
        return self._repository.event_path(self.session_id)

    def acquire(self) -> None:
        """Acquire an advisory lock that permits exactly one writer."""
        if self._lock_file is not None:
            return
        lock_path = self.event_path.with_suffix(".lock")
        lock_path.parent.mkdir(parents=True, exist_ok=True)
        lock_file = lock_path.open("a+b")
        if not _try_lock(lock_file):
            lock_file.close()
            raise SessionBusyError(f"Session '{self.session_id}' is already owned.")
        self._lock_file = lock_file

    def close(self) -> None:
        """Release writer ownership; the durable stream itself remains immutable."""
        if self._lock_file is not None:
            _unlock(self._lock_file)
            self._lock_file.close()
            self._lock_file = None

    def append(self, event_type: str, payload: dict[str, Any]) -> SessionEvent:
        """Fsync one redacted event after assigning the next canonical sequence."""
        self._require_owner()
        existing_events = self.replay() if self.event_path.exists() else ()
        event = SessionEvent.create(
            self.session_id,
            len(existing_events) + FIRST_SEQUENCE,
            event_type,
            payload,
            self._repository.known_secrets,
        )
        self.event_path.parent.mkdir(parents=True, exist_ok=True)
        with self.event_path.open("ab") as stream:
            stream.write(event.model_dump_json().encode("utf-8") + b"\n")
            stream.flush()
            os.fsync(stream.fileno())
        _fsync_directory(self.event_path.parent)
        return event

    def canonical_payload(self, payload: dict[str, Any]) -> dict[str, Any]:
        """Normalize payloads exactly as they appear in the redacted event stream."""
        event = SessionEvent.create(
            self.session_id,
            FIRST_SEQUENCE,
            "payload_normalization",
            payload,
            self._repository.known_secrets,
        )
        return event.model_dump(mode="json")["payload"]

    def replay(self) -> tuple[SessionEvent, ...]:
        """Strictly replay valid, complete canonical history."""
        if not self.event_path.is_file():
            raise SessionCorruptError(f"Session '{self.session_id}' does not exist.")
        raw_lines = self.event_path.read_bytes().splitlines()
        events = tuple(_decode_event(line, self.session_id) for line in raw_lines)
        _validate_sequence(events)
        return events

    def recover_tail(self) -> bool:
        """Preserve and remove only an incomplete final JSONL line."""
        self._require_owner()
        if not self.event_path.exists():
            raise SessionCorruptError(f"Session '{self.session_id}' does not exist.")
        raw = self.event_path.read_bytes()
        if not raw or raw.endswith(b"\n"):
            return False
        valid, separator, tail = raw.rpartition(b"\n")
        if not separator:
            raise SessionCorruptError("Session has no complete event before its tail.")
        if _decode_event(tail, self.session_id, allow_failure=True) is not None:
            raise SessionCorruptError(
                "A complete final event is missing only its newline."
            )
        artifact = self._repository.recovery_path(self.session_id)
        artifact.parent.mkdir(parents=True, exist_ok=True)
        _write_durable(artifact, tail)
        _write_durable(self.event_path, valid + separator)
        self.append("session_recovered", {"rejected_tail": artifact.name})
        return True

    def put_blob(self, content: bytes) -> BlobReference:
        """Durably write a content-addressed blob before any event can refer to it."""
        redacted_content = _redact_blob(content, self._repository.known_secrets)
        digest = hashlib.sha256(redacted_content).hexdigest()
        path = self._repository.blob_path(digest)
        if not path.exists():
            path.parent.mkdir(parents=True, exist_ok=True)
            _write_durable(path, redacted_content)
        return BlobReference(sha256=digest, size_bytes=len(redacted_content))

    def _require_owner(self) -> None:
        if self._lock_file is None:
            raise SessionBusyError("A session writer lock is required for mutation.")


def _decode_event(
    line: bytes, session_id: str, *, allow_failure: bool = False
) -> SessionEvent | None:
    try:
        event = SessionEvent.model_validate_json(line)
    except (ValidationError, ValueError) as error:
        if allow_failure:
            return None
        raise SessionCorruptError(
            "Session contains malformed canonical JSONL."
        ) from error
    if event.session_id != session_id or event.schema_version != SCHEMA_VERSION:
        raise SessionCorruptError("Session event identity or schema is inconsistent.")
    return event


def _validate_sequence(events: tuple[SessionEvent, ...]) -> None:
    event_ids: set[str] = set()
    for expected, event in enumerate(events, start=FIRST_SEQUENCE):
        if event.sequence != expected:
            raise SessionCorruptError("Session sequence has a gap or duplicate.")
        if event.event_id in event_ids:
            raise SessionCorruptError("Session event identities must be unique.")
        event_ids.add(event.event_id)


def _write_durable(path: Path, content: bytes) -> None:
    temporary = path.with_name(f".{path.name}.{uuid.uuid4().hex}.tmp")
    with temporary.open("wb") as stream:
        stream.write(content)
        stream.flush()
        os.fsync(stream.fileno())
    os.replace(temporary, path)
    _fsync_directory(path.parent)


def _redact_blob(content: bytes, known_secrets: Sequence[str]) -> bytes:
    for secret in known_secrets:
        content = content.replace(secret.encode("utf-8"), b"[REDACTED]")
    try:
        text = content.decode("utf-8")
    except UnicodeDecodeError:
        return content
    return redact_value(text, known_secrets=known_secrets).encode("utf-8")


def _validate_session_id(session_id: str) -> str:
    if not SESSION_ID_PATTERN.fullmatch(session_id):
        raise SessionCorruptError("Session identifiers must be portable opaque tokens.")
    return session_id


def _fsync_directory(directory: Path) -> None:
    if os.name == "nt":
        return
    descriptor = os.open(directory, os.O_RDONLY)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def _try_lock(stream: BinaryIO) -> bool:
    stream.seek(0)
    if os.name == "nt":
        import msvcrt

        try:
            msvcrt.locking(stream.fileno(), msvcrt.LK_NBLCK, 1)
        except OSError:
            return False
        return True
    import fcntl

    try:
        fcntl.flock(stream.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        return False
    return True


def _unlock(stream: BinaryIO) -> None:
    stream.seek(0)
    if os.name == "nt":
        import msvcrt

        msvcrt.locking(stream.fileno(), msvcrt.LK_UNLCK, 1)
        return
    import fcntl

    fcntl.flock(stream.fileno(), fcntl.LOCK_UN)
