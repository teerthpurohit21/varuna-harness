# VAR-9 — Permission gate, phase gate, checkpoints, and undo

- Owner: Teerth Purohit
- Linear: [VAR-9](https://linear.app/varuna/issue/VAR-9/w4-teerth-permission-gate-phase-gate-checkpoints-and-undo)
- Status: Backlog · Milestone: Loop, tools, permissions · Estimate: 8 points
- Branch: `teerth2108/var-9-w4-teerth-permission-gate-phase-gate-checkpoints-and-undo`
- HTML source: §§12, 14, 18

## Outcome

Make authority and reversibility runtime properties: three-valued permission,
an enforced plan gate, healthy checkpoints, and durable undo.

## Work slices

1. Implement `allow`/`deny`/`ask` evaluation with deny-or-abstain guards.
2. Add inline approval that resumes the same call and sticky denial per call.
3. Refuse source writes unless the task has an existing approved plan.
4. Implement git-shadow and non-git checkpoint backends behind one interface.
5. Require baseline health before checkpoint creation and store workspace hash,
   evidence, config version, handoff, and a revalidation command.
6. Implement undo with durable events and read-back verification.

## Acceptance checks

- Pre-approval writes are refused at the tool boundary.
- `ask` pauses and resumes in place only after explicit approval.
- A denied call cannot bypass its permission decision.
- Undo restores the selected checkpoint and journals the operation.
- Known-broken state cannot become a healthy checkpoint.

## Evidence gate

```powershell
python -m pytest tests/permissions tests/session/test_checkpoints.py tests/session/test_undo.py -q
python -m pytest -q
python -m ruff check varuna tests
python -m ruff format --check varuna tests
```

## Checkpoint and handoff

Use only temporary repositories for destructive-path tests. Handoff permission
decision traces, checkpoint manifests, restoration hashes, skipped/inconclusive
checks, and the verifier seam expected from VAR-12.

