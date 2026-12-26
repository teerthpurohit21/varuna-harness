# VAR-7 — Step-centric agent loop and streaming backend contract

- Owner: Teerth Purohit
- Linear: [VAR-7](https://linear.app/varuna/issue/VAR-7/w2-teerth-step-centric-agent-loop-and-streaming-backend-contract)
- Status: Done, live API check open (local, 2026-12-26) · Milestone: Loop, tools, permissions · Estimate: 8 points
- Branch: `teerth2108/var-7-w2-teerth-step-centric-agent-loop-and-streaming-backend`
- HTML source: §§03–04, 07, 09, 18

## Rust result (2026-12-26)

Rust: `src/engine/`. The loop is tested with a scripted model; real tasks ran through the claude, codex and agy command-line tools.

Not done or changed: No live call through a provider API key yet: the direct-model path was run against a local stand-in server. Without any credential or agent, Varuna refuses to start instead of offering read-only planning.

The commands under the evidence gate below are the old Python ones; use `cargo test`.

## Outcome

Implement the provider-neutral async loop whose durable unit is a step and
whose live output is one typed event stream.

## Work slices

1. Define task, plan, step, attempt, backend, and approval state transitions.
2. Implement input governance before each model call and read-only planning
   when no credential is available.
3. Define the streaming provider interface and Claude adapter boundary.
4. Emit ordered text, tool-call, tool-result, usage, error, and completion events.
5. Journal emitted calls before execution and close interruption paths with a
   terminal result.
6. Exercise a multi-step fake provider, then one explicitly opted-in redacted
   live read-only smoke task.

## Acceptance checks

- A fake provider completes multiple steps and persists every attempt.
- Durable event ordering and call/result cardinality are deterministic.
- Transport/auth failures normalize to typed results.
- A missing credential still permits read-only planning.
- The live smoke proves streaming text and one read-only tool call without
  exposing credential material.

## Evidence gate

```powershell
python -m pytest tests/loop tests/backends/test_claude.py -q
python -m varuna --output-format json "inspect this repository"
python -m varuna run --live-smoke --read-only "list the repository root"
python -m pytest -q
python -m ruff check varuna tests
python -m ruff format --check varuna tests
```

## Checkpoint and handoff

Force a context reset after a verified fake-provider step and confirm the next
worker resumes from durable state rather than UI state. Handoff event schemas,
provider fakes, state-transition evidence, and the read-only tool registry seam.

