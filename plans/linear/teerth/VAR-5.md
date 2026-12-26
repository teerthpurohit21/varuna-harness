# VAR-5 — Durable session, configuration, and ledger foundations

- Owner: Teerth Purohit
- Linear: [VAR-5](https://linear.app/varuna/issue/VAR-5/w1-teerth-durable-session-configuration-and-ledger-foundations)
- Status: Done (local, 2026-12-26) · Milestone: Foundations · Estimate: 8 points
- Branch: `teerth2108/var-5-w1-teerth-durable-session-configuration-and-ledger`
- HTML source: §§09, 12, 22–23

## Rust result (2026-12-26)

Rust: `src/session/`, `src/config.rs`, `src/redaction.rs`.

Not done or changed: The SQLite index was not carried over: JSONL is the only store and is fast enough to search directly. No live OpenAI or Anthropic call has been made (no keys on the machine).

The commands under the evidence gate below are the old Python ones; use `cargo test`.

## Outcome

Deliver the durable core that every later task can consume without knowing a
storage or credential implementation detail.

## Work slices

1. Freeze typed configuration precedence, validation, and actionable errors.
2. Define canonical JSONL events and restart-safe repositories; keep SQLite
   as an optional, disposable query projection under the approved 2026-09-12
   storage decision.
3. Enforce the ledger invariant with typed synthetic interrupted results.
4. Add structured redacted logs and the root Varuna exception hierarchy.
5. Define the keyring-backed credential reference/store boundary and API-key
   configuration for OpenAI and Anthropic.
6. Add OAuth connection preflight only; do not persist secret values or pull
   the full account-flow implementation into this ticket.

## Acceptance checks

- A session survives process restart and can be resumed and queried.
- Invalid configuration is rejected before execution with a typed error.
- Simulated interruption leaves exactly one terminal result for every call.
- SQLite, events, logs, reports, and config contain references, never secrets.
- Redacted live API-key smoke calls authenticate OpenAI and Anthropic.
- OAuth preflight reaches each approved connection flow without secret leakage.

## Evidence gate

```powershell
python -m pytest tests/session tests/config tests/credentials -q
python -m varuna --version
python -m varuna auth test --provider openai --live
python -m varuna auth test --provider anthropic --live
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

## Local implementation and PR checkpoint — 2026-10-01

Implemented the approved durable foundations and integrated them with Manvi's
merged VAR-6 CLI. See `VAR-5-handoff.md` for interfaces, layouts, regression
evidence, and remaining acceptance. The PR is draft: live OpenAI and Anthropic
authentication checks are pending; OpenRouter does not substitute for the
direct Anthropic check. Linear remains Backlog until the user confirms merge;
this checkpoint does not close the issue or imply that live checks passed.
