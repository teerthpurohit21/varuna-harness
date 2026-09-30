"""Versioned, typed, non-secret session event contracts."""

from __future__ import annotations

from datetime import timedelta
from decimal import Decimal
from typing import Annotated, Literal

from pydantic import (
    AwareDatetime,
    BaseModel,
    ConfigDict,
    Field,
    TypeAdapter,
    field_validator,
)

Identifier = Annotated[str, Field(min_length=1, max_length=128, pattern=r"^[\w.:-]+$")]
TokenCount = Annotated[int, Field(ge=0)]


class EventData(BaseModel):
    """Strict non-secret fields permitted in a renderable event."""

    model_config = ConfigDict(
        extra="forbid", frozen=True, strict=True, hide_input_in_errors=True
    )


class SessionPayload(EventData):
    action: Literal["started", "resumed", "ended"]


class CallPayload(EventData):
    call_id: Identifier
    tool_name: Identifier


class ResultPayload(EventData):
    call_id: Identifier
    outcome: Literal["success", "error", "denied", "cancelled", "interrupted"]


class ErrorPayload(EventData):
    code: Identifier


class RoutingPayload(EventData):
    role: Literal[
        "plan", "edit", "search", "review", "compact", "commit", "vision", "escalate"
    ]
    backend: Identifier
    trigger: Literal["default", "verify_failure", "operator"]


class CostPayload(EventData):
    input_tokens: TokenCount
    output_tokens: TokenCount
    latency_ms: TokenCount
    monetary_cost: Annotated[Decimal, Field(ge=0)] | None
    billing_kind: Literal["metered", "subscription", "unknown"]
    pricing_revision: Identifier | None = None
    provider_request_id: Identifier | None = None


class RecoveryPayload(EventData):
    action: Literal["tail_repaired", "interrupted_calls_closed"]


class EventEnvelope(EventData):
    """Shared versioned fields; sequence, rather than time, orders a session."""

    schema_version: Literal[1]
    event_id: Identifier
    session_id: Identifier
    sequence: Annotated[int, Field(gt=0)]
    recorded_at: AwareDatetime

    @field_validator("recorded_at")
    @classmethod
    def require_utc(cls, value: AwareDatetime) -> AwareDatetime:
        if value.utcoffset() != timedelta(0):
            raise ValueError("recorded_at must be UTC")
        return value


class SessionEvent(EventEnvelope):
    type: Literal["session"]
    payload: SessionPayload


class CallEvent(EventEnvelope):
    type: Literal["call"]
    payload: CallPayload


class ResultEvent(EventEnvelope):
    type: Literal["result"]
    payload: ResultPayload


class ErrorEvent(EventEnvelope):
    type: Literal["error"]
    payload: ErrorPayload


class RoutingEvent(EventEnvelope):
    type: Literal["routing"]
    payload: RoutingPayload


class CostEvent(EventEnvelope):
    type: Literal["cost"]
    payload: CostPayload


class RecoveryEvent(EventEnvelope):
    type: Literal["recovery"]
    payload: RecoveryPayload


Event = Annotated[
    SessionEvent
    | CallEvent
    | ResultEvent
    | ErrorEvent
    | RoutingEvent
    | CostEvent
    | RecoveryEvent,
    Field(discriminator="type"),
]
EVENT_ADAPTER = TypeAdapter(Event)


def parse_event(raw: str) -> Event:
    """Validate one JSON line against the renderable v1 event contract."""
    return EVENT_ADAPTER.validate_json(raw)
