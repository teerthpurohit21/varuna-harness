"""Deterministic Rich view of the checked-in event fixture."""

from __future__ import annotations

from pathlib import Path

from varuna.protocol.events import Event, parse_event
from varuna.ui.events import render_events

FIXTURE_PATH = Path(__file__).parent / "fixtures" / "events_v1.jsonl"
ESCAPE = "\x1b"


def fixture_events() -> list[Event]:
    return [
        parse_event(line)
        for line in FIXTURE_PATH.read_text(encoding="utf-8").splitlines()
    ]


def rendered_rows() -> list[list[str]]:
    lines = render_events(fixture_events(), output_format="rich").splitlines()
    data_lines = [line for line in lines if line.startswith("| ")]
    return [
        [cell.strip() for cell in line.strip("|").split("|")] for line in data_lines
    ]


def test_rich_view_has_header_and_one_row_per_event() -> None:
    rows = rendered_rows()

    assert [row[0] for row in rows] == ["Seq", "1", "2", "3", "4", "5", "6", "7"]


def test_rich_view_shows_the_same_detail_as_plain_text() -> None:
    rows = rendered_rows()

    assert rows[6] == ["6", "cost", "Cost: 120 in, 30 out, 400 ms, 0.0012 metered"]


def test_rich_view_is_repeatable() -> None:
    first = render_events(fixture_events(), output_format="rich")
    second = render_events(fixture_events(), output_format="rich")

    assert first == second


def test_rich_view_contains_no_terminal_escape_codes() -> None:
    assert ESCAPE not in render_events(fixture_events(), output_format="rich")


def test_plain_text_is_unchanged_by_the_rich_view() -> None:
    text = render_events(fixture_events(), output_format="text")

    assert text.splitlines()[0] == "[1] Session started (session-1)"
