# VAR-12 — Verification ladder and evidence reports

- Owner: Manvi Soni
- Linear: [VAR-12](https://linear.app/varuna/issue/VAR-12/w4-manvi-verification-ladder-and-evidence-reports)
- Status: Done, without language servers (local, 2026-12-26) · Milestone: Verification & repo intelligence · Estimate: 5 points
- Branch: `teerth2108/var-12-w4-manvi-verification-ladder-and-evidence-reports`
- HTML source: §§13, 17, 23

## Rust result (2026-12-26)

Rust: `src/verify/`. Syntax, format, lint, diagnostics and tests, with timeout, signal and exit kept apart.

Not done or changed: Diagnostics come from command-line checkers such as `cargo check` and `tsc`, not from a running language server.

The commands under the evidence gate below are the old Python ones; use `cargo test`.

## Outcome

Implement deterministic verification rungs and durable machine-readable evidence
without requiring the live agent loop.

## Work slices

1. Define evidence status as passed, failed, skipped, or unavailable.
2. Implement parse/syntax, formatter/lint, LSP, and focused-test runners.
3. Capture command, exit state, duration, affected scope, and bounded output.
4. Keep missing tooling visible as skipped/unavailable, never passed.
5. Exercise deliberately invalid, missing-tool, and passing fixtures.
6. Expose a stable evidence interface to permission checkpoints and Yama.

## Acceptance checks

- Invalid syntax fails the correct rung with evidence.
- Missing LSP tooling is reported as skipped, not passed.
- A focused passing test yields a durable machine-readable record.
- Timeout/signal/exit facts cannot produce a false green.

## Evidence gate

```powershell
python -m pytest tests/verify -q
python -m varuna verify --help
python -m pytest -q
python -m ruff check varuna tests
python -m ruff format --check varuna tests
```

## Checkpoint and handoff

Checkpoint only when positive and negative fixtures agree with real filesystem
and process state. Handoff evidence schemas, runner availability rules, bounded
output behavior, and the deterministic portfolio seam for VAR-14.

