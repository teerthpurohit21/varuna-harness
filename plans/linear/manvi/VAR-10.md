# VAR-10 — Mutation tools: anchored edit, write, bash, and diff evidence

- Owner: Manvi Soni
- Linear: [VAR-10](https://linear.app/varuna/issue/VAR-10/w3-manvi-mutation-tools-anchored-edit-write-bash-and-diff-evidence)
- Status: Done (local, 2026-12-26) · Milestone: Loop, tools, permissions · Estimate: 5 points
- Branch: `teerth2108/var-10-w3-manvi-mutation-tools-anchored-edit-write-bash-and-diff`
- HTML source: §§05, 13–15, 17

## Rust result (2026-12-26)

Rust: `src/tools/{edit,bash}.rs`.

The commands under the evidence gate below are the old Python ones; use `cargo test`.

## Outcome

Provide mutation executors that fail safely, expose exact diffs, stream process
output, and clean up all child resources. Permission enforcement remains outside
this task.

## Work slices

1. Define typed `write`, anchored `edit`, and `bash` requests/results.
2. Apply content-anchored hunks and reject missing, stale, or ambiguous anchors.
3. Produce a before/after diff or explicit no-diff reason for every mutation.
4. Stream stdout/stderr from an explicit working directory with bounded output.
5. Report timeout, signal, and exit code as independent facts.
6. Cancel process trees, await exit, and prove teardown reaches quiescence.

## Acceptance checks

- Anchored edits touch only intended text and fail safely on stale ambiguity.
- Every mutation has diff evidence or a typed no-diff reason.
- Bash streams output and reports timeout/exit facts without false success.
- No child process survives cancellation.

## Evidence gate

```powershell
python -m pytest tests/tools/test_edit.py tests/tools/test_write.py tests/tools/test_bash.py -q
python -m pytest -q
python -m ruff check varuna tests
python -m ruff format --check varuna tests
```

## Checkpoint and handoff

Use temporary files and harmless local commands only. Handoff schemas, anchor
edge-case fixtures, diff samples, cancellation evidence, and the policy seam
where VAR-9 authorizes execution.

