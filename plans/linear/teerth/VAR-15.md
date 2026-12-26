# VAR-15 — ToolCall normalizer, routing, recovery, and context control

- Owner: Teerth Purohit
- Linear: [VAR-15](https://linear.app/varuna/issue/VAR-15/w6-teerth-toolcall-normalizer-routing-recovery-and-context-control)
- Status: Done (local, 2026-12-26) · Milestone: Normalizer & context economics · Estimate: 8 points
- Branch: `teerth2108/var-15-w6-teerth-toolcall-normalizer-routing-recovery-and-context`
- HTML source: §§04, 07, 09, 13, 17

## Rust result (2026-12-26)

Rust: `src/backends/model/normalize.rs`, `src/engine/{router,model,context}.rs`.

The commands under the evidence gate below are the old Python ones; use `cargo test`.

## Outcome

Normalize backend calls and make routing, context economics, and bounded
recovery provider-neutral without confusing availability with quality.

## Work slices

1. Freeze canonical `ToolCall`, result, event, capability, and step-record shapes.
2. Normalize equivalent native backend calls and terminal failure forms.
3. Route by role and adapter-declared capability, never provider checks in core.
4. Allocate fixed, grounding, working, and reserve context regions; evict
   rehydratable output before summarizing.
5. Implement typed compaction and rebuild from verified facts, decisions,
   evidence, risks, next action, and retrieval references.
6. Add capped same-backend recovery and coherence-loss reset signals; keep
   retry, reset, rollback, fallback, and escalation distinct.
7. Fidelity-test a forced reset with a fresh worker packet.

## Acceptance checks

- Equivalent native calls produce the same canonical record.
- Context/429 failures take configured recovery or availability fallback paths.
- Failed transcripts are excluded from escalation; only goal, failed diff, and
  verification evidence travel upward.
- Repeated-action/no-progress fixtures stop or reset without looping.
- A compacted fresh worker reproduces baseline health and continues the item.

## Evidence gate

```powershell
python -m pytest tests/protocol tests/routing tests/context -q
python -m pytest -q
python -m ruff check varuna tests
python -m ruff format --check varuna tests
```

## Checkpoint and handoff

Handoff schema versions, role policy fixtures, recovery counters/circuit states,
compaction fidelity evidence, context-cost measurements, and infrastructure
outcomes separately from reasoning failures.

