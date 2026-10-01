"""Behavioural tests for durable tool-call closure and cost records."""

from __future__ import annotations

import os
import re
import subprocess
import sys
from pathlib import Path

import pytest
from varuna.errors import LedgerInvariantError
from varuna.session.ledger import DurableLedger
from varuna.session.store import SessionRepository

CHILD_TIMEOUT_SECONDS = 10
ABRUPT_EXIT_CODE = 23


@pytest.fixture
def child_environment() -> dict[str, str]:
    environment = {
        name: value
        for name, value in os.environ.items()
        if not re.search(r"key|secret|token|password", name, re.IGNORECASE)
    }
    environment["PYTHONPATH"] = str(Path(__file__).resolve().parents[2])
    return environment


def _ledger(tmp_path: Path) -> DurableLedger:
    return DurableLedger(SessionRepository(tmp_path).create("session-a"))


def test_recovery_closes_each_pending_call_once_with_interrupted_result(
    tmp_path: Path,
) -> None:
    ledger = _ledger(tmp_path)
    ledger.emit_call("call-a", "bash", {"command": "echo safe"})
    ledger.session.close()

    resumed = DurableLedger(SessionRepository(tmp_path).resume("session-a"))
    resumed.recover_interrupted()
    resumed.recover_interrupted()

    results = [
        event
        for event in resumed.session.replay()
        if event.type == "tool_result_recorded"
    ]
    assert len(results) == 1
    assert results[0].payload["status"] == "interrupted"
    resumed.session.close()


def test_identical_result_is_idempotent_but_conflict_is_rejected(
    tmp_path: Path,
) -> None:
    ledger = _ledger(tmp_path)
    ledger.emit_call("call-a", "bash", {})
    ledger.record_result("call-a", "success", {"exit_code": 0})
    ledger.record_result("call-a", "success", {"exit_code": 0})

    with pytest.raises(LedgerInvariantError):
        ledger.record_result("call-a", "error", {"exit_code": 1})

    assert (
        len(
            [
                event
                for event in ledger.session.replay()
                if event.type == "tool_result_recorded"
            ]
        )
        == 1
    )
    ledger.session.close()


def test_session_cannot_complete_until_all_calls_have_terminal_results(
    tmp_path: Path,
) -> None:
    ledger = _ledger(tmp_path)
    ledger.emit_call("call-a", "bash", {})

    with pytest.raises(LedgerInvariantError):
        ledger.complete()

    ledger.record_result("call-a", "denied", {"reason": "policy"})
    ledger.record_cost(
        call_id="call-a",
        input_tokens=1,
        output_tokens=2,
        latency_ms=3,
        cost_usd="0.001",
        billing_kind="metered",
        pricing_revision="test-v1",
    )
    ledger.complete()

    assert ledger.total_cost_usd() == "0.001"
    with pytest.raises(LedgerInvariantError):
        ledger.emit_call("call-b", "bash", {})
    ledger.session.close()


def test_identical_secret_bearing_result_is_idempotent(tmp_path: Path) -> None:
    secret = "sentinel-private-result"
    repository = SessionRepository(tmp_path, known_secrets=(secret,))
    session = repository.create("session-a")
    ledger = DurableLedger(session)
    try:
        ledger.emit_call("call-a", "bash", {})
        ledger.record_result("call-a", "success", {"output": secret})
        ledger.record_result("call-a", "success", {"output": secret})
        results = [e for e in session.replay() if e.type == "tool_result_recorded"]
        assert len(results) == 1
        assert secret not in session.event_path.read_text(encoding="utf-8")
    finally:
        session.close()


@pytest.mark.parametrize("status", ["pending", "unknown", "", None])
def test_unsupported_result_status_leaves_call_pending(
    tmp_path: Path, status: str | None
) -> None:
    ledger = _ledger(tmp_path)
    try:
        ledger.emit_call("call-a", "bash", {})
        with pytest.raises(LedgerInvariantError):
            ledger.record_result("call-a", status, {})
        assert ledger.pending_call_ids() == ("call-a",)
    finally:
        ledger.session.close()


@pytest.mark.parametrize("field", ["input_tokens", "output_tokens", "latency_ms"])
@pytest.mark.parametrize("value", [True, False, 1.5, "1", -1, None])
def test_cost_rejects_non_integer_or_negative_counts(
    tmp_path: Path, field: str, value: object
) -> None:
    ledger = _ledger(tmp_path)
    try:
        ledger.emit_call("call-a", "bash", {})
        counts = {"input_tokens": 1, "output_tokens": 1, "latency_ms": 1}
        counts[field] = value
        with pytest.raises(LedgerInvariantError):
            ledger.record_cost(
                call_id="call-a",
                **counts,
                cost_usd="0.01",
                billing_kind="metered",
                pricing_revision="test-v1",
            )
        assert not any(e.type == "cost_recorded" for e in ledger.session.replay())
    finally:
        ledger.session.close()


@pytest.mark.parametrize(
    "amount", ["NaN", "sNaN", "Infinity", "-Infinity", "-1", "invalid", 1.5, True]
)
def test_cost_rejects_nonfinite_negative_or_non_string_amounts(
    tmp_path: Path, amount: object
) -> None:
    ledger = _ledger(tmp_path)
    try:
        ledger.emit_call("call-a", "bash", {})
        with pytest.raises(LedgerInvariantError):
            ledger.record_cost(
                call_id="call-a",
                input_tokens=1,
                output_tokens=1,
                latency_ms=1,
                cost_usd=amount,
                billing_kind="metered",
                pricing_revision="test-v1",
            )
        assert not any(e.type == "cost_recorded" for e in ledger.session.replay())
    finally:
        ledger.session.close()


def test_null_subscription_cost_remains_unknown(tmp_path: Path) -> None:
    ledger = _ledger(tmp_path)
    try:
        ledger.emit_call("call-a", "bash", {})
        ledger.record_cost(
            call_id="call-a",
            input_tokens=0,
            output_tokens=0,
            latency_ms=0,
            cost_usd=None,
            billing_kind="subscription",
            pricing_revision="unknown",
        )
        assert ledger.session.replay()[-1].payload["cost_usd"] is None
    finally:
        ledger.session.close()


def test_abrupt_process_exit_releases_lock_and_recovers_pending_call_once(
    tmp_path: Path, child_environment: dict[str, str]
) -> None:
    script = """
import os
import sys
from pathlib import Path
from varuna.session.ledger import DurableLedger
from varuna.session.store import SessionRepository
ledger = DurableLedger(SessionRepository(Path(sys.argv[1])).create("session-a"))
ledger.emit_call("call-a", "bash", {})
os._exit(int(sys.argv[2]))
"""
    completed = subprocess.run(
        [sys.executable, "-c", script, str(tmp_path), str(ABRUPT_EXIT_CODE)],
        env=child_environment,
        capture_output=True,
        timeout=CHILD_TIMEOUT_SECONDS,
        check=False,
    )
    assert completed.returncode == ABRUPT_EXIT_CODE, completed.stderr
    session = SessionRepository(tmp_path).resume("session-a")
    try:
        ledger = DurableLedger(session)
        ledger.recover_interrupted()
        ledger.recover_interrupted()
        results = [
            e.payload for e in session.replay() if e.type == "tool_result_recorded"
        ]
        assert results == [
            {
                "call_id": "call-a",
                "status": "interrupted",
                "result": {"reason": "process interrupted"},
            }
        ]
    finally:
        session.close()


def test_other_process_cannot_take_owned_session(
    tmp_path: Path, child_environment: dict[str, str]
) -> None:
    session = SessionRepository(tmp_path).create("session-a")
    script = """
import sys
from pathlib import Path
from varuna.errors import SessionBusyError
from varuna.session.store import SessionRepository
try:
    session = SessionRepository(Path(sys.argv[1])).resume("session-a")
except SessionBusyError:
    sys.exit(0)
session.close()
sys.exit(1)
"""
    try:
        completed = subprocess.run(
            [sys.executable, "-c", script, str(tmp_path)],
            env=child_environment,
            capture_output=True,
            timeout=CHILD_TIMEOUT_SECONDS,
            check=False,
        )
        assert completed.returncode == 0, completed.stderr
    finally:
        session.close()
