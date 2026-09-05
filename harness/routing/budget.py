"""Cost ledger and context budget (plan section 07).

Every model call records tokens in and out, cache hits and misses,
latency, backend, role and cost. This is the raw material for the metrics
in plan section 23 - in particular the escalation rate, which is the
number the project exists to argue about - so it is written from the
first phase rather than added before the benchmark run.
"""

from __future__ import annotations

from dataclasses import dataclass


@dataclass(frozen=True, slots=True)
class CallCost:
    """What one model call consumed."""

    backend: str
    role: str
    input_tokens: int
    output_tokens: int
    cached_input_tokens: int
    latency_ms: int
    usd: float | None
    """None when billed against a subscription rather than per token."""


class CostLedger:
    """Accumulates per-call cost for a session."""

    def record(self, cost: CallCost) -> None:
        """Add one call to the ledger."""
        raise NotImplementedError("phase 0")

    def total_usd(self) -> float:
        """Metered spend so far. Excludes subscription-billed calls."""
        raise NotImplementedError("phase 0")
