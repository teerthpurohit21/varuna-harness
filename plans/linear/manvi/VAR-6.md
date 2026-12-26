# VAR-6 — CLI application shell and deterministic output renderers

- Owner: Manvi Soni
- Linear: [VAR-6](https://linear.app/varuna/issue/VAR-6/w1-manvi-cli-application-shell-and-deterministic-output-renderers)
- Status: Done (local, 2026-12-26) · Milestone: Foundations · Estimate: 5 points
- Branch: `teerth2108/var-6-w1-manvi-cli-application-shell-and-deterministic-output`
- HTML source: §§04, 18, 20, 22

## Rust result (2026-12-26)

Rust: `src/cli/`. `varuna --version`, `init`, `config`, `--output-format json`.

Not done or changed: The separate `events render` command for fixture files is gone; `varuna sessions <id>` shows a real session.

The commands under the evidence gate below are the old Python ones; use `cargo test`.

## Outcome

Deliver a lightweight Typer shell and deterministic Rich/JSON views that can be
verified entirely from checked-in event fixtures.

## Work slices

1. Create the application entry point and command-group structure.
2. Implement `--help`, `--version`, `init`, and read-only config inspection.
3. Define renderers for session, call, result, error, routing, and cost events.
4. Render the same fixture sequence as deterministic terminal text and JSON.
5. Measure startup/import behavior and keep live database/backend imports lazy.

## Acceptance checks

- Help and version run in a clean environment.
- `init` emits valid non-secret project configuration.
- Fixture rendering needs no session database or model connection.
- Repeated fixture runs produce stable text and valid equivalent JSON.

## Evidence gate

```powershell
python -m pytest tests/cli tests/ui -q
python -m varuna --help
python -m varuna --version
python -m pytest -q
python -m ruff check varuna tests
python -m ruff format --check varuna tests
```

## Checkpoint and handoff

Checkpoint after clean-environment and determinism checks. Handoff the CLI
command contract, fixture/event schema version, representative outputs, startup
measurement, and the registry seam required by VAR-8.

