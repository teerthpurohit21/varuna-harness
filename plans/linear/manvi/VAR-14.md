# VAR-14 — Yama quality planning, regression promotion, and test impact

- Owner: Manvi Soni
- Linear: [VAR-14](https://linear.app/varuna/issue/VAR-14/w5-manvi-yama-quality-planning-regression-promotion-and-test-impact)
- Status: Backlog · Milestone: Verification & repo intelligence · Estimate: 5 points
- Branch: `teerth2108/var-14-w5-manvi-yama-quality-planning-regression-promotion-and-test`
- HTML source: §§11, 17, 23 and approved Yama decision/specification

## Outcome

Implement Yama's independent, evidence-backed quality planning/reporting and
promote only confirmed regressions into durable lessons.

## Work slices

1. Implement provider-neutral `QualityPlan` and `QualityReport` models.
2. Derive a risk-based verification portfolio from TaskSpec and changed paths.
3. Represent findings with reproducible evidence and visible unknown/skipped state.
4. Consume a repository-map fixture through a small deterministic impact selector.
5. Promote a confirmed regression once; reject flaky or unverified promotion.
6. Enforce Yama's authority boundary: recommend/report only, never grant,
   accept, or silently modify production code.

## Acceptance checks

- Identical inputs select an identical test portfolio.
- Confirmed regression evidence is promoted exactly once.
- Flaky/unverified findings stay out of durable lessons.
- Unknown and skipped checks remain visible.
- Yama cannot convert missing evidence into a pass.

## Evidence gate

```powershell
python -m pytest tests/agents/yama tests/quality -q
python -m pytest -q
python -m ruff check varuna tests
python -m ruff format --check varuna tests
```

## Checkpoint and handoff

Handoff typed models, portfolio fixtures, promotion evidence, false-positive and
flake cases, authority-boundary tests, and the repo-map fixture contract shared
with VAR-13.

