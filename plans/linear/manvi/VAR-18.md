# VAR-18 — Git workflow and GitHub forge adapter

- Owner: Manvi Soni
- Linear: [VAR-18](https://linear.app/varuna/issue/VAR-18/w7-manvi-git-workflow-and-github-forge-adapter)
- Status: Done, live forge check open (local, 2026-12-26) · Milestone: Version control & forge · Estimate: 5 points
- Branch: `teerth2108/var-18-w7-manvi-git-workflow-and-github-forge-adapter`
- HTML source: §§14–15, 17

## Rust result (2026-12-26)

Rust: `src/vcs/`. Atomic commit of chosen files or chosen hunks, worktrees, conflict-safe merge, pull requests and issues through `gh`.

Not done or changed: The hunk commit is a library function; the command line commits whole files. No pull request has been opened with it yet.

The commands under the evidence gate below are the old Python ones; use `cargo test`.

## Outcome

Implement provider-neutral forge operations and safe local Git workflows with
real-state verification and preserved failure evidence.

## Work slices

1. Define forge interfaces and a GitHub-first adapter behind mocked boundaries.
2. Implement branch/status commands and content-anchored hunk selection.
3. Create atomic commits without mixing unrelated changes.
4. Implement pull/rebase conflict handling that preserves state and evidence.
5. Normalize PR, issue, and CI results; treat all external text as untrusted data.
6. Feed CI failure into verification without granting follow-on authority.

## Acceptance checks

- A temporary fixture repo creates a branch and atomic selected-hunk commit.
- Conflict/rebase failure preserves evidence and never claims success.
- Mock PR, issue, and CI data normalize through the forge interface.
- External content cannot authorize a tool call.

## Evidence gate

```powershell
python -m pytest tests/forge tests/git -q
python -m pytest -q
python -m ruff check varuna tests
python -m ruff format --check varuna tests
```

## Checkpoint and handoff

Use only temporary Git repositories and mocked GitHub boundaries. Handoff forge
schemas, real Git object/ref evidence, conflict fixtures, untrusted envelopes,
and the task-level delegation seam shared with VAR-17.

