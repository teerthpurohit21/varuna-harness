"""Public event-rendering contracts over checked-in fixtures."""

from __future__ import annotations

import json
from pathlib import Path

import pytest
from varuna.protocol.events import Event, parse_event
from varuna.ui.events import render_events

FIXTURE_PATH = Path(__file__).parent / "fixtures" / "events_v1.jsonl"


def fixture_events() -> list[Event]:
    return [
        parse_event(line)
        for line in FIXTURE_PATH.read_text(encoding="utf-8").splitlines()
    ]


def test_fixture_renders_stable_terminal_text() -> None:
    expected = (
        "[1] Session started (session-1)\n"
        "[2] Call call-1: read\n"
        "[3] Result call-1: success\n"
        "[4] Error: verify_failed\n"
        "[5] Routing review to local (verify_failure)\n"
        "[6] Cost: 120 in, 30 out, 400 ms, 0.0012 metered\n"
        "[7] Recovery: interrupted_calls_closed\n"
    )

    assert render_events(fixture_events(), output_format="text") == expected


def test_fixture_renders_equivalent_valid_json() -> None:
    rendered = render_events(fixture_events(), output_format="json")

    assert json.loads(rendered) == [
        json.loads(line)
        for line in FIXTURE_PATH.read_text(encoding="utf-8").splitlines()
    ]


def test_unknown_event_type_is_rejected() -> None:
    unknown = json.loads(FIXTURE_PATH.read_text(encoding="utf-8").splitlines()[0])
    unknown["type"] = "unknown"

    with pytest.raises(ValueError):
        parse_event(json.dumps(unknown))


def test_raw_tool_output_is_rejected() -> None:
    call = json.loads(FIXTURE_PATH.read_text(encoding="utf-8").splitlines()[1])
    call["payload"]["output"] = "sensitive sentinel"

    with pytest.raises(ValueError):
        parse_event(json.dumps(call))


def test_non_utc_event_time_is_rejected() -> None:
    session = json.loads(FIXTURE_PATH.read_text(encoding="utf-8").splitlines()[0])
    session["recorded_at"] = "2026-09-16T15:30:00+05:30"

    with pytest.raises(ValueError):
        parse_event(json.dumps(session))


def test_unsupported_output_format_is_rejected() -> None:
    with pytest.raises(ValueError):
        render_events(fixture_events(), output_format="xml")
