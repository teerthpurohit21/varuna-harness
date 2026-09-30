"""Incremental reading of a growing session JSONL event file."""

from __future__ import annotations

import time
from collections.abc import Callable, Iterator
from pathlib import Path
from typing import TextIO

from pydantic import ValidationError

from varuna.errors import EventStreamError
from varuna.protocol.events import Event, parse_event

DEFAULT_POLL_INTERVAL_SECONDS = 0.1
FIRST_SEQUENCE = 1


class _IdleWait:
    """Sleep between polls and decide when a quiet stream has ended."""

    def __init__(
        self,
        idle_timeout: float | None,
        poll_interval: float,
        sleep: Callable[[float], None],
        clock: Callable[[], float],
    ) -> None:
        self._idle_timeout = idle_timeout
        self._poll_interval = poll_interval
        self._sleep = sleep
        self._clock = clock
        self._last_activity = clock()

    def record_activity(self) -> None:
        self._last_activity = self._clock()

    def wait_or_give_up(self) -> bool:
        """Sleep one poll interval, or return False once idle for too long."""
        if (
            self._idle_timeout is not None
            and self._clock() - self._last_activity >= self._idle_timeout
        ):
            return False
        self._sleep(self._poll_interval)
        return True


def follow_events(
    path: Path,
    *,
    idle_timeout: float | None = None,
    poll_interval: float = DEFAULT_POLL_INTERVAL_SECONDS,
    sleep: Callable[[float], None] = time.sleep,
    clock: Callable[[], float] = time.monotonic,
) -> Iterator[Event]:
    """Yield validated events as complete lines are appended to ``path``.

    Ends once the file has been quiet for ``idle_timeout`` seconds; with no
    timeout it waits until the caller stops iterating. A malformed line or a
    sequence that is not exactly one more than the last raises
    :class:`EventStreamError`, because the canonical record cannot be trusted.
    """
    waiting = _IdleWait(idle_timeout, poll_interval, sleep, clock)
    expected_sequence = FIRST_SEQUENCE
    with path.open(encoding="utf-8", newline="") as event_file:
        for line_number, line in enumerate(_complete_lines(event_file, waiting), 1):
            event = _parse_line(line, line_number)
            if event.sequence != expected_sequence:
                raise EventStreamError(f"Event sequence gap at line {line_number}.")
            expected_sequence += 1
            yield event


def _complete_lines(event_file: TextIO, waiting: _IdleWait) -> Iterator[str]:
    """Yield newline-terminated lines, holding back a partly written last line."""
    pending = ""
    while True:
        chunk = event_file.readline()
        if not chunk:
            if not waiting.wait_or_give_up():
                return
            continue
        waiting.record_activity()
        pending += chunk
        if pending.endswith("\n"):
            yield pending
            pending = ""


def _parse_line(line: str, line_number: int) -> Event:
    try:
        return parse_event(line)
    except ValidationError as error:
        raise EventStreamError(f"Invalid event at line {line_number}.") from error
