# VAR-5 — Durable session, configuration, and ledger foundations

- Owner: Teerth Purohit
- Linear: [VAR-5](https://linear.app/varuna/issue/VAR-5/w1-teerth-durable-session-configuration-and-ledger-foundations)
- Status: Backlog · Milestone: Foundations · Estimate: 8 points
- Branch: `teerth2108/var-5-w1-teerth-durable-session-configuration-and-ledger`
- HTML source: §§09, 12, 22–23

## Outcome

Deliver the durable core that every later task can consume without knowing a
storage or credential implementation detail.

## Work slices

1. Freeze typed configuration precedence, validation, and actionable errors.
2. Define canonical per-session JSONL events for sessions, steps, attempts,
   calls, results, and costs; add strict replay, recovery, and restart-safe
   repositories. Keep SQLite as an optional rebuildable query projection.
3. Enforce the ledger invariant with typed synthetic interrupted results.
4. Add structured redacted logs and the root Varuna exception hierarchy.
5. Define the keyring-backed credential reference/store boundary and API-key
   configuration for OpenAI and Anthropic.
6. Add OAuth connection preflight only; do not persist secret values or pull
   the full account-flow implementation into this ticket.

## Acceptance checks

- A session survives process restart and can be resumed from JSONL and queried
  through an optional rebuildable SQLite projection.
- Invalid configuration is rejected before execution with a typed error.
- Simulated interruption leaves exactly one terminal result for every call.
- JSONL, SQLite, logs, reports, and config contain references, never secrets.
- Redacted live API-key smoke calls authenticate OpenAI and Anthropic.
- OAuth preflight reaches each approved connection flow without secret leakage.

## Evidence gate

```powershell
python -m pytest tests/session tests/config tests/credentials -q
python -m varuna --version
python -m varuna auth test --provider openai
python -m varuna auth test --provider anthropic
python -m varuna auth connect --provider openai --preflight
python -m varuna auth connect --provider anthropic --preflight
python -m pytest -q
python -m ruff check varuna tests
python -m ruff format --check varuna tests
```

## Checkpoint and handoff

Checkpoint only after the restart, interruption, and redaction fixtures pass.
Handoff the schema/migration version, public repository interfaces, fixture IDs,
live-smoke evidence references, open risks, and the exact W2 wiring action.
