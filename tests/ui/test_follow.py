"""Behaviour of incremental event following over a growing JSONL file."""

from __future__ import annotations

from collections.abc import Callable
from pathlib import Path

import pytest
from varuna.errors import EventStreamError
from varuna.ui.follow import follow_events

FIXTURE_PATH = Path(__file__).parent / "fixtures" / "events_v1.jsonl"
POLL_INTERVAL = 1.0
IDLE_TIMEOUT = 2.0


def fixture_lines() -> list[str]:
    return FIXTURE_PATH.read_text(encoding="utf-8").splitlines()


class FakeTime:
    """Deterministic clock whose sleep advances time and can act on the file."""

    def __init__(self, on_sleep: Callable[[], None] = lambda: None) -> None:
        self.now = 0.0
        self.sleeps = 0
        self._on_sleep = on_sleep

    def clock(self) -> float:
        return self.now

    def sleep(self, seconds: float) -> None:
        self.now += seconds
        self.sleeps += 1
        self._on_sleep()


def write_lines(path: Path, lines: list[str]) -> None:
    with path.open("w", encoding="utf-8", newline="\n") as event_file:
        event_file.writelines(line + "\n" for line in lines)


def append_text(path: Path, text: str) -> None:
    with path.open("a", encoding="utf-8", newline="\n") as event_file:
        event_file.write(text)


def follow(path: Path, fake_time: FakeTime) -> list[int]:
    return [
        event.sequence
        for event in follow_events(
            path,
            idle_timeout=IDLE_TIMEOUT,
            poll_interval=POLL_INTERVAL,
            sleep=fake_time.sleep,
            clock=fake_time.clock,
        )
    ]


def test_yields_existing_events_in_order_then_stops_when_idle(tmp_path: Path) -> None:
    path = tmp_path / "events.jsonl"
    write_lines(path, fixture_lines())

    assert follow(path, FakeTime()) == [1, 2, 3, 4, 5, 6, 7]


def test_yields_events_appended_while_waiting(tmp_path: Path) -> None:
    path = tmp_path / "events.jsonl"
    lines = fixture_lines()
    write_lines(path, lines[:2])
    appended = False

    def append_rest() -> None:
        nonlocal appended
        if not appended:
            appended = True
            append_text(path, "".join(line + "\n" for line in lines[2:]))

    assert follow(path, FakeTime(append_rest)) == [1, 2, 3, 4, 5, 6, 7]


def test_holds_back_an_incomplete_last_line_until_it_is_finished(
    tmp_path: Path,
) -> None:
    path = tmp_path / "events.jsonl"
    first, second = fixture_lines()[:2]
    split_at = len(second) // 2
    path.write_text(first + "\n" + second[:split_at], encoding="utf-8", newline="\n")
    yielded: list[int] = []
    yielded_when_sleeping: list[int] = []
    finished = False

    def finish_line() -> None:
        nonlocal finished
        yielded_when_sleeping.append(len(yielded))
        if not finished:
            finished = True
            append_text(path, second[split_at:] + "\n")

    fake_time = FakeTime(finish_line)
    for event in follow_events(
        path,
        idle_timeout=IDLE_TIMEOUT,
        poll_interval=POLL_INTERVAL,
        sleep=fake_time.sleep,
        clock=fake_time.clock,
    ):
        yielded.append(event.sequence)

    assert (yielded, yielded_when_sleeping[0]) == ([1, 2], 1)


def test_rejects_a_sequence_gap_after_yielding_earlier_events(tmp_path: Path) -> None:
    path = tmp_path / "events.jsonl"
    lines = fixture_lines()
    write_lines(path, [lines[0], lines[1], lines[3]])
    yielded: list[int] = []

    with pytest.raises(EventStreamError, match="sequence gap at line 3"):
        for event in follow_events(path, idle_timeout=0.0):
            yielded.append(event.sequence)

    assert yielded == [1, 2]


def test_rejects_a_stream_that_does_not_start_at_sequence_one(tmp_path: Path) -> None:
    path = tmp_path / "events.jsonl"
    write_lines(path, fixture_lines()[1:])

    with pytest.raises(EventStreamError, match="sequence gap at line 1"):
        list(follow_events(path, idle_timeout=0.0))


def test_invalid_line_names_the_line_without_echoing_its_content(
    tmp_path: Path,
) -> None:
    path = tmp_path / "events.jsonl"
    write_lines(path, [fixture_lines()[0], '{"secret":"sentinel-value"}'])

    with pytest.raises(EventStreamError) as raised:
        list(follow_events(path, idle_timeout=0.0))

    assert str(raised.value) == "Invalid event at line 2."


def test_closing_the_generator_releases_the_file(tmp_path: Path) -> None:
    path = tmp_path / "events.jsonl"
    write_lines(path, fixture_lines())
    stream = follow_events(path, idle_timeout=0.0)
    next(stream)

    stream.close()
    path.unlink()

    assert not path.exists()
