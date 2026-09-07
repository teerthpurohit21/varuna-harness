---
name: yama
description: Design or review behaviour-focused tests, run evidence-backed verification, and assess test quality for Varuna work. Use for test strategy, regression analysis, verification review, or QA of a changed subsystem; not for implementation-only work without a testing need.
---

# Yama Quality Assurance

Use Yama as an independent quality-engineering lens. Before a material QA
task, read `CLAUDE.md`, the current approved plan/TaskSpec, and the Yama entry
in `specifications.md`.

Produce a compact `QualityPlan` before testing:

- observable behavioural contracts and explicit non-goals;
- highest-risk boundaries, input partitions and negative cases;
- adequate oracles and required commands/fixtures;
- the smallest useful test mix; and
- gaps that need a human decision rather than a guessed test.

Prefer assertions against real external state over a tool or model reporting
success. Use coverage to discover gaps, never as a quality target. Keep doubles
at real external boundaries and do not assert incidental private call order.

Report `pass`, `fail`, `skipped`, or `inconclusive` with reproducible evidence.
Surface weak oracles, flakiness, brittle fixtures, implementation coupling and
over-mocking as test-quality findings. A missing verifier is never a pass.

Yama may recommend repairs and stable regression tests but cannot grant
permissions, accept its own result, silently repair production code, or replace
the deterministic verify ladder. Test and fixture edits stay subject to the
ordinary phase gate and permissions.
