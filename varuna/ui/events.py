"""Deterministic terminal and JSON views of typed session events."""

from __future__ import annotations

import json
from collections.abc import Iterable
from typing import Literal

from varuna.protocol.events import (
    CallEvent,
    CostEvent,
    ErrorEvent,
    Event,
    RecoveryEvent,
    ResultEvent,
    RoutingEvent,
    SessionEvent,
)


def render_events(
    events: Iterable[Event], *, output_format: Literal["text", "json"] = "text"
) -> str:
    """Render ordered events without storage, a model backend, or live state."""
    if output_format not in ("text", "json", "rich"):
        raise ValueError("Output format must be text, json or rich")
    ordered_events = tuple(events)
    if output_format == "rich":
        from varuna.ui.rich_events import render_rich

        return render_rich(ordered_events)
    if output_format == "json":
        values = [event.model_dump(mode="json") for event in ordered_events]
        return json.dumps(values, sort_keys=True, separators=(",", ":")) + "\n"
    return "".join(render_event(event) for event in ordered_events)


def render_event(
    event: Event, *, output_format: Literal["text", "json"] = "text"
) -> str:
    """Render one event as a text line or one compact JSON object per line."""
    if output_format == "json":
        value = event.model_dump(mode="json")
        return json.dumps(value, sort_keys=True, separators=(",", ":")) + "\n"
    return f"[{event.sequence}] {describe_event(event)}\n"


def describe_event(event: Event) -> str:
    """Describe one event without its sequence number."""
    if isinstance(event, SessionEvent):
        return f"Session {event.payload.action} ({event.session_id})"
    if isinstance(event, CallEvent):
        return f"Call {event.payload.call_id}: {event.payload.tool_name}"
    if isinstance(event, ResultEvent):
        return f"Result {event.payload.call_id}: {event.payload.outcome}"
    if isinstance(event, ErrorEvent):
        return f"Error: {event.payload.code}"
    if isinstance(event, RoutingEvent):
        payload = event.payload
        return f"Routing {payload.role} to {payload.backend} ({payload.trigger})"
    if isinstance(event, CostEvent):
        payload = event.payload
        cost = (
            "unknown" if payload.monetary_cost is None else str(payload.monetary_cost)
        )
        return (
            f"Cost: {payload.input_tokens} in, {payload.output_tokens} out, "
            f"{payload.latency_ms} ms, {cost} {payload.billing_kind}"
        )
    if isinstance(event, RecoveryEvent):
        return f"Recovery: {event.payload.action}"
    raise ValueError("Unsupported event type")
