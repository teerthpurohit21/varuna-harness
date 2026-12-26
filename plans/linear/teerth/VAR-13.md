# VAR-13 — Persistent repository intelligence and scoped repo map

- Owner: Teerth Purohit
- Linear: [VAR-13](https://linear.app/varuna/issue/VAR-13/w5-teerth-persistent-repository-intelligence-and-scoped-repo-map)
- Status: Done, scope confirmation open (local, 2026-12-26) · Milestone: Verification & repo intelligence · Estimate: 8 points
- Branch: `teerth2108/var-13-w5-teerth-persistent-repository-intelligence-and-scoped-repo`
- HTML source: §§07, 10–11, 23

## Rust result (2026-12-26)

Rust: `src/graph/`, `varuna graph` (also `repo-map`). Index kept per workspace and refreshed by content hash.

Not done or changed: The task's scope is inferred, but the user is not asked to confirm it.

The commands under the evidence gate below are the old Python ones; use `cargo test`.

## Outcome

Provide a persistent, workspace-bound code graph that supplies bounded scoped
context and invalidates stale facts by content hash.

## Work slices

1. Detect and canonicalize the workspace root; reject boundary escapes.
2. Add gitignore-aware discovery and graph construction/import contracts.
3. Persist derived metadata with hash-based incremental invalidation.
4. Infer a proposed task scope, make widening visible, and serve bounded ranked
   repo-map/subgraph queries instead of whole-repository prompt loading.
5. Expose fixture-based query results for Yama without requiring a live index.
6. Record graph deltas and query cost for evaluation.

## Acceptance checks

- Initial indexing succeeds on a fixture repository.
- Unchanged files reuse entries; changed files invalidate affected entries.
- Outside-workspace requests fail closed.
- Query results respect scope and token/size budgets.
- A remembered fact that conflicts with current code is corrected or dropped.

## Evidence gate

```powershell
python -m pytest tests/repo_intelligence -q
python -m varuna repo-map --help
python -m pytest -q
python -m ruff check varuna tests
python -m ruff format --check varuna tests
```

## Checkpoint and handoff

Handoff graph schema/version, invalidation fixtures, scope decisions, result
budgets, performance evidence, and the exact fixture contract consumed by
VAR-14 and context assembly.

