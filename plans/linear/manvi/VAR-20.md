# VAR-20 — Distribution, SDK, ACP, CI wrapper, and evaluation runner

- Owner: Manvi Soni
- Linear: [VAR-20](https://linear.app/varuna/issue/VAR-20/w8-manvi-distribution-sdk-acp-ci-wrapper-and-evaluation-runner)
- Status: Partly done (local, 2026-12-26) · Milestone: Distribution · Estimate: 5 points
- Branch: `teerth2108/var-20-w8-manvi-distribution-sdk-acp-ci-wrapper-and-evaluation`
- HTML source: §§18, 20, 22–23

## Rust result (2026-12-26)

Rust: `src/eval.rs`, `src/acp.rs`, `cargo install --path .`, CI in `.github/workflows/ci.yml`.

Not done or changed: No Python SDK (use `--output-format json`, `varuna mcp serve` or the Rust library), no prebuilt downloads, and no real editor has been tried.

The commands under the evidence gate below are the old Python ones; use `cargo test`.

## Outcome

Ship installable interfaces and the evaluation-runner foundation that can record
reproducible trajectories without claiming unmeasured benchmark success.

## Work slices

1. Package with hatchling/pip and PyInstaller `--onedir` with required hidden imports.
2. Publish a stable Python SDK surface and ACP mode over canonical events.
3. Implement the CI wrapper and clean-machine installation/demo instructions.
4. Build a frozen-suite runner that exports valid JSONL trajectories, cost,
   latency, verify, permission, routing, recovery, and escalation data.
5. Include horizon, infrastructure/inconclusive outcome, reset/rollback, time to
   first verified increment, and critical-subtask evidence fields.
6. Preserve structured `change-review` and `narada-research` artifacts as
   optional replayable evaluation inputs, with coverage/uncertainty fields
   distinct from verification outcomes.
7. Run only fixture episodes here; leaderboard claims remain Phase-9 evidence.

## Acceptance checks

- Clean environment installs the package and runs `varuna --version`.
- The `--onedir` executable starts and completes a fixture task.
- SDK and ACP smoke examples run through the real entry paths.
- Evaluation runner emits reproducible valid JSONL without claiming benchmark results.
- Packaging contains no secret and no orphaned process/resource.
- Evaluation exports distinguish deterministic verification from review coverage,
  security-finding state, research evidence, and inconclusive/deferred work;
  none is silently promoted to a pass.

## Evidence gate

```powershell
python -m pytest tests/sdk tests/acp tests/evaluation -q
python -m build
pyinstaller --onedir --name varuna varuna/cli.py
dist/varuna/varuna --version
python -m pytest -q
python -m ruff check varuna tests
python -m ruff format --check varuna tests
```

## Checkpoint and handoff

Checkpoint after clean-machine and executable fixture evidence. Handoff artifact
hashes, install commands, SDK/ACP contracts, JSONL schema, representative trace,
infrastructure labels, and explicit Phase-9 paired-comparison/rollback criteria.

