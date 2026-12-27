# VAR-19 — MCP trust boundary, subagents, cross-review, and escalation

- Owner: Teerth Purohit
- Linear: [VAR-19](https://linear.app/varuna/issue/VAR-19/w8-teerth-mcp-trust-boundary-subagents-cross-review-and-escalation)
- Status: Done (local, 2026-12-26) · Milestone: Subagents, cross-review, escalation · Estimate: 8 points
- Branch: `teerth2108/var-19-w8-teerth-mcp-trust-boundary-subagents-cross-review-and`
- HTML source: §§08, 14, 16–17, 23

## Rust result (2026-12-26)

Rust: `src/mcp/`, `src/extend/`, `src/swarm/`, `src/engine/review.rs`, `src/agents/shani.rs`. A stopped swarm continues with `varuna swarm --resume`, and `swarm_review = true` has a different vendor review each part before it is merged.

Not done or changed: Shani is a set of pattern checks on the changed lines, not a full security audit.

The commands under the evidence gate below are the old Python ones; use `cargo test`.

## Outcome

Complete the extensibility and independent-review layer while preserving tool
authority, project trust, lifecycle ownership, and measurable escalation.

## Work slices

1. Implement current-spec MCP client lazy discovery/invocation and
   `varuna mcp serve` through the normal tool pipeline.
2. Import hooks, skills, and configs only through declared precedence and gate
   project-supplied executable configuration on trust.
3. Add cache-safe subagents in isolated worktrees with typed delegation contracts.
4. Implement different-provider-family cross-review without editor transcripts.
5. Add bounded escalation only after configured verification failure, carrying
   provider-neutral step evidence and cost delta.
6. Integrate Shani's redacted `SecurityPlan`/`SecurityReport` boundary for
   authorized high-risk review.
7. Require the `change-review` deterministic inventory, bundle coverage,
   current-anchor validation, structured findings, and evidence-only
   different-family handoff for cross-review; use Shani guidance/full-audit
   mode only within an authorised high-risk scope.
8. Prove cancellation and cleanup reach quiescence.

## Acceptance checks

- Cross-review records every in-scope bundle as checked, deferred, excluded, or
  unexamined and validates each reported anchor against current source.
- An authorised full Shani audit records coverage and independent validation; a
  zero-finding or incomplete result does not claim the surface secure.

- Trusted MCP tools are lazily listed and invoked through policy and ledger.
- Untrusted executable config is denied before launch.
- Cancelled subagents leave no child, worktree, or temporary resource.
- A different-family reviewer returns independently reproducible evidence.
- Escalation records trigger, source/target tiers, cost delta, and outcome.
- Shani cannot grant permission, silently repair code, or claim untested safety.

## Evidence gate

```powershell
python -m pytest tests/mcp tests/subagents tests/review tests/escalation tests/agents/shani -q
python -m varuna mcp serve --help
python -m pytest -q
python -m ruff check varuna tests
python -m ruff format --check varuna tests
```

## Checkpoint and handoff

Handoff MCP revision evidence, trust decisions, delegation/review schemas,
cleanup proofs, escalation trajectories, cost and intervention metrics, and
canary rollback criteria to the distribution/evaluation integration.

