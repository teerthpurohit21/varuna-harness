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
    if output_format not in ("text", "json"):
        raise ValueError("Output format must be text or json")
    ordered_events = tuple(events)
    if output_format == "json":
        values = [event.model_dump(mode="json") for event in ordered_events]
        return json.dumps(values, sort_keys=True, separators=(",", ":")) + "\n"
    return "".join(_render_text(event) + "\n" for event in ordered_events)


def _render_text(event: Event) -> str:
    prefix = f"[{event.sequence}]"
    if isinstance(event, SessionEvent):
        return f"{prefix} Session {event.payload.action} ({event.session_id})"
    if isinstance(event, CallEvent):
        return f"{prefix} Call {event.payload.call_id}: {event.payload.tool_name}"
    if isinstance(event, ResultEvent):
        return f"{prefix} Result {event.payload.call_id}: {event.payload.outcome}"
    if isinstance(event, ErrorEvent):
        return f"{prefix} Error: {event.payload.code}"
    if isinstance(event, RoutingEvent):
        payload = event.payload
        return (
            f"{prefix} Routing {payload.role} to {payload.backend} ({payload.trigger})"
        )
    if isinstance(event, CostEvent):
        payload = event.payload
        cost = (
            "unknown" if payload.monetary_cost is None else str(payload.monetary_cost)
        )
        return (
            f"{prefix} Cost: {payload.input_tokens} in, {payload.output_tokens} out, "
            f"{payload.latency_ms} ms, {cost} {payload.billing_kind}"
        )
    if isinstance(event, RecoveryEvent):
        return f"{prefix} Recovery: {event.payload.action}"
    raise ValueError("Unsupported event type")
