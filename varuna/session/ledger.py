"""Restart-safe tool-call closure and canonical cost records."""

from __future__ import annotations

from decimal import Decimal, InvalidOperation
from typing import Any, Literal, get_args

from varuna.errors import LedgerInvariantError
from varuna.session.store import SessionHandle

ResultStatus = Literal["success", "error", "denied", "cancelled", "interrupted"]


class DurableLedger:
    """Derives pending calls from JSONL and persists every terminal transition."""

    def __init__(self, session: SessionHandle) -> None:
        self.session = session

    def emit_call(
        self, call_id: str, tool_name: str, arguments: dict[str, Any]
    ) -> None:
        """Durably emit one call before it can be dispatched."""
        self._reject_completed_session()
        if call_id in self._calls():
            raise LedgerInvariantError(f"Tool call '{call_id}' was already emitted.")
        self.session.append(
            "tool_call_emitted",
            {"call_id": call_id, "tool_name": tool_name, "arguments": arguments},
        )

    def record_result(
        self, call_id: str, status: ResultStatus, result: dict[str, Any]
    ) -> None:
        """Close one emitted call exactly once, allowing identical retry only."""
        if status not in get_args(ResultStatus):
            raise LedgerInvariantError(
                "Tool results require a supported terminal status."
            )
        if call_id not in self._calls():
            raise LedgerInvariantError(f"Tool call '{call_id}' was not emitted.")
        candidate = self.session.canonical_payload(
            {"call_id": call_id, "status": status, "result": result}
        )
        existing = self._results().get(call_id)
        if existing == candidate:
            return
        if existing is not None:
            raise LedgerInvariantError(
                f"Tool call '{call_id}' already has a different result."
            )
        self.session.append("tool_result_recorded", candidate)

    def recover_interrupted(self) -> None:
        """Owned restart recovery closes every pending call with a synthetic result."""
        for call_id in self.pending_call_ids():
            self.record_result(
                call_id, "interrupted", {"reason": "process interrupted"}
            )

    def complete(self) -> None:
        """Record completion only after every emitted call has a terminal result."""
        if self.pending_call_ids():
            raise LedgerInvariantError(
                "A session with pending tool calls cannot complete."
            )
        if not any(
            event.type == "session_completed" for event in self.session.replay()
        ):
            self.session.append("session_completed", {})

    def record_cost(
        self,
        *,
        call_id: str,
        input_tokens: int,
        output_tokens: int,
        latency_ms: int,
        cost_usd: str | None,
        billing_kind: str,
        pricing_revision: str,
        provider_request_id: str | None = None,
    ) -> None:
        """Record a precise, explicit cost or an honest unknown/subscription amount."""
        _validate_cost(cost_usd, input_tokens, output_tokens, latency_ms)
        if call_id not in self._calls():
            raise LedgerInvariantError("Costs must be linked to an emitted tool call.")
        self.session.append(
            "cost_recorded",
            {
                "call_id": call_id,
                "input_tokens": input_tokens,
                "output_tokens": output_tokens,
                "latency_ms": latency_ms,
                "cost_usd": cost_usd,
                "billing_kind": billing_kind,
                "pricing_revision": pricing_revision,
                "provider_request_id": provider_request_id,
            },
        )

    def total_cost_usd(self) -> str:
        """Return the exact metered total without turning unknown cost into zero."""
        total = sum(
            (
                Decimal(event.payload["cost_usd"])
                for event in self._costs()
                if event.payload["cost_usd"] is not None
            ),
            Decimal("0"),
        )
        return format(total, "f")

    def pending_call_ids(self) -> tuple[str, ...]:
        """Return emitted calls lacking a terminal result."""
        return tuple(
            call_id for call_id in self._calls() if call_id not in self._results()
        )

    def _calls(self) -> dict[str, dict[str, Any]]:
        return {
            event.payload["call_id"]: event.payload
            for event in self.session.replay()
            if event.type == "tool_call_emitted"
        }

    def _results(self) -> dict[str, dict[str, Any]]:
        return {
            event.payload["call_id"]: event.payload
            for event in self.session.replay()
            if event.type == "tool_result_recorded"
        }

    def _costs(self) -> tuple[Any, ...]:
        return tuple(
            event for event in self.session.replay() if event.type == "cost_recorded"
        )

    def _reject_completed_session(self) -> None:
        if any(event.type == "session_completed" for event in self.session.replay()):
            raise LedgerInvariantError(
                "A completed session cannot emit another tool call."
            )


def _validate_cost(
    cost_usd: str | None, input_tokens: int, output_tokens: int, latency_ms: int
) -> None:
    if any(
        type(value) is not int or value < 0
        for value in (input_tokens, output_tokens, latency_ms)
    ):
        raise LedgerInvariantError(
            "Token and latency values must be non-negative integers."
        )
    if cost_usd is None:
        return
    if not isinstance(cost_usd, str):
        raise LedgerInvariantError("Cost must be an exact decimal string or null.")
    try:
        amount = Decimal(cost_usd)
    except InvalidOperation as error:
        raise LedgerInvariantError(
            "Cost must be an exact decimal string or null."
        ) from error
    if not amount.is_finite() or amount < 0:
        raise LedgerInvariantError("Cost must be finite and non-negative.")
