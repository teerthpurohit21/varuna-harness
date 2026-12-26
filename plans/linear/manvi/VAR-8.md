# VAR-8 — Read-only tool surface v1

- Owner: Manvi Soni
- Linear: [VAR-8](https://linear.app/varuna/issue/VAR-8/w2-manvi-read-only-tool-surface-v1)
- Status: Done (local, 2026-12-26) · Milestone: Loop, tools, permissions · Estimate: 5 points
- Branch: `teerth2108/var-8-w2-manvi-read-only-tool-surface-v1`
- HTML source: §§04–05, 11, 14

## Rust result (2026-12-26)

Rust: `src/tools/{read,search,fetch,todo,ask}.rs`.

The commands under the evidence gate below are the old Python ones; use `cargo test`.

## Outcome

Implement directly executable provider-neutral read-only tools with bounded,
typed results and no dependency on the live loop.

## Work slices

1. Freeze typed requests/results for `read`, `glob`, `grep`, `todo`, and `ask`.
2. Canonicalize workspace-relative paths and reject boundary escapes.
3. Bound reads/searches and add gitignore-aware discovery where applicable.
4. Return structured causes and safe next actions for malformed or denied input.
5. Require verification evidence before `todo` can close a step.
6. Register tools in a standalone fixture registry for loop integration.

## Acceptance checks

- Valid inputs return typed, bounded results.
- Missing paths, invalid bounds, denied paths, and malformed requests return
  typed errors without escaping exceptions.
- `todo` refuses completion without evidence.
- All tests operate only on temporary repositories.

## Evidence gate

```powershell
python -m pytest tests/tools/test_read.py tests/tools/test_search.py tests/tools/test_todo.py tests/tools/test_ask.py -q
python -m pytest -q
python -m ruff check varuna tests
python -m ruff format --check varuna tests
```

## Checkpoint and handoff

Handoff request/result schemas, size-limit fixtures, path-boundary evidence,
registry usage, and the exact Sunday action for wiring tools into VAR-7's loop.

