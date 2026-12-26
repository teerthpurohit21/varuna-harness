# VAR-17 — Agent-backend delegation and lifecycle ownership

- Owner: Teerth Purohit
- Linear: [VAR-17](https://linear.app/varuna/issue/VAR-17/w7-teerth-agent-backend-delegation-and-lifecycle-ownership)
- Status: Done (local, 2026-12-26) · Milestone: Remaining providers & agent backends · Estimate: 8 points
- Branch: `teerth2108/var-17-w7-teerth-agent-backend-delegation-and-lifecycle-ownership`
- HTML source: §§08–09, 13–14

## Rust result (2026-12-26)

Rust: `src/backends/agent/`. Claude, Codex and Antigravity each ran a real task. `varuna trace` reads a delegate's log by id.

The commands under the evidence gate below are the old Python ones; use `cargo test`.

## Outcome

Add Claude and Codex agent CLIs as bounded task-level delegates with explicit
trust and lifecycle ownership, never as step-level model backends.

## Work slices

1. Define the agent-backend task/result protocol and capability boundary.
2. Require a canonical-directory project-trust decision before process launch.
3. Launch `claude -p` and `codex exec` with bounded streaming capture.
4. Give each delegation a typed contract: objective, inputs, scope, artifact,
   verifier, budget, and stop condition.
5. Implement cancellation, listener shutdown, signal/kill, awaited reap, and
   temporary-resource cleanup to quiescence.
6. Exclude delegate runs from step routing and model-gradient metrics.

## Acceptance checks

- A fake process receives one task and returns a typed bounded result.
- Cancellation kills and reaps the child; no job or temp resource survives.
- An untrusted project is denied before launch.
- An agent backend cannot be selected for a normal model step.
- Raw delegate traces stay out of coordinator context unless retrieved by ID.

## Evidence gate

```powershell
python -m pytest tests/backends/test_agent_backends.py tests/runtime/test_subprocess_lifecycle.py -q
python -m pytest -q
python -m ruff check varuna tests
python -m ruff format --check varuna tests
```

## Checkpoint and handoff

Handoff process-state evidence, platform-specific teardown results, trust
fixtures, delegate schemas, trace references, and any inconclusive Windows
process-tree behavior for VAR-19 integration.

