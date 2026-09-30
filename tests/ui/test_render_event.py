"""Single-event rendering shared by batch and following views."""

from __future__ import annotations

import json
from pathlib import Path

from varuna.protocol.events import parse_event
from varuna.ui.events import render_event, render_events

FIXTURE_PATH = Path(__file__).parent / "fixtures" / "events_v1.jsonl"


def fixture_events() -> list:
    return [
        parse_event(line)
        for line in FIXTURE_PATH.read_text(encoding="utf-8").splitlines()
    ]


def test_text_lines_joined_equal_the_batch_text_view() -> None:
    events = fixture_events()

    assert "".join(render_event(event) for event in events) == render_events(events)


def test_json_line_is_one_compact_sorted_object_ending_in_newline() -> None:
    event = fixture_events()[1]

    line = render_event(event, output_format="json")

    assert (
        line
        == json.dumps(
            event.model_dump(mode="json"), sort_keys=True, separators=(",", ":")
        )
        + "\n"
    )
