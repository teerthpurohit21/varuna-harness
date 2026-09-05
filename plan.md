# plan.md — Phase 0: Foundations & scaffolding  ·  **COMPLETE**

**State file.** Overwritten per task; archived on completion. This is the
current task's step-by-step plan, gated by the phase rule in `CLAUDE.md`:
no source writes until this exists and is approved.

**Task:** Scaffold the repository — package layout, build config, git,
and the phase-0 foundations from `varuna-build-plan.html` §22.

**Spec:** "Varuna v1 — full-agent scope" (`specifications.md`, 2026-09-05)
and the phase-0 line of the build order: *git init, package skeleton,
layered config, the SQLite session store, structured logging, the cost
ledger, and the keyring-backed credential store.*

---

## Success criteria

- [x] `pip install -e .` succeeds and puts `varuna` on PATH
- [x] `varuna --version` runs
- [x] `pytest` runs green (on a trivial first test)
- [x] `ruff check .` and `ruff format --check .` pass
- [x] Repo is a git repo with a working `.gitignore`
- [x] Every package directory maps to a numbered plan section, stated in
      its `__init__.py` docstring — so the architecture is navigable from
      the tree alone

## Scope of *this* task

Structure and build config only. **No subsystem logic**, because that is
exactly what the phase gate protects: the skeleton is reversible and
carries no decisions, while implementation encodes them.

Directory depth follows need, not ambition:
- **First level** — every subsystem package from the plan, with a
  docstring naming its section. Cheap, and it stops ad-hoc placement later.
- **Second level** — only where phase 0/1 will actually write:
  `auth/flows`, `backends/model`, `tools/{fs,exec,flow}`.
- Deeper structure is created by the phase that needs it.

## Steps

1. `git init`, `.gitignore` (Python, `.varuna/`, `.env`, build artifacts)
2. `pyproject.toml` — hatchling, `[project.scripts]`, deps split into
   core / dev / backend extras; ruff + pytest config
3. `varuna/` package tree with section-referencing docstrings
4. Phase-0 module stubs with real signatures and `NotImplementedError`:
   `config.py`, `session/store.py`, `auth/credential.py`, `auth/store.py`,
   `routing/budget.py` (cost ledger), `errors.py`
5. `tests/` mirroring the package; one smoke test
6. `README.md` (personal-use scope + disclaimer), `THIRD_PARTY.md`
   (MIT attributions: credential model from opencode, OAuth flow shapes
   from oh-my-pi)

## Out of scope, deliberately

The loop, tools, backends, graph, verify ladder — phases 1–2. Stubs raise
rather than half-work, so a missing piece fails loudly instead of silently
returning a wrong default.

## Open question for the user — **resolved**

**Distribution name.** The import package and CLI command are both
`varuna`. The bare `varuna` distribution name is taken on PyPI; checked
2026-09-05, `varuna-agent` is free and `pyproject.toml` now claims it. No
longer a placeholder.
