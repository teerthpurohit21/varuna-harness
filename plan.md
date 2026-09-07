# plan.md — Yama quality-specialist architecture amendment · **COMPLETE**

**State file.** This task updates Varuna's architecture before implementation.
The user approved the architectural decision on 2026-09-06. No product code is
part of this task.

## Decision

Add **Yama** as Varuna's independent quality-assurance and verification
specialist. Yama operationalises the existing mandatory-verification and
cross-review mechanisms; it is not an eighth unmeasured mechanism and not a
late, ceremonial test run.

## Scope completed

1. Add Yama's purpose, lifecycle, typed inputs/outputs, authority limits,
   test-selection rules, Varuna-specific invariants, roadmap placement, and
   evaluation metrics to `varuna-build-plan.html`, the source of truth.
2. Append an implementation-ready specification to `specifications.md`.
3. Append the user-approved architectural decision and rejected alternatives to
   `decisions.md`.
4. Add a small repository-native Yama specialist (`.claude/agents/yama.md`)
   and Codex-discoverable skill (`.agents/skills/yama/`) for the build itself.
5. Preserve all existing phase gates: Yama cannot bypass permissions, accept
   its own claims, silently repair production code, or report unavailable
   verification as a pass.

## Phase placement

- **Phase 1:** `TaskSpec` can carry a typed `QualityPlan`; deterministic verify
  events are persisted and streamed.
- **Phase 2:** implement the Yama service, risk-based test selection,
  evidence-backed `QualityReport`, regression promotion, and test-quality
  review alongside the verify ladder and repository graph.
- **Phase 7:** make Yama a routable independent subagent for high-risk QA and
  cross-provider review.
- **Phase 9:** run the Yama enabled/disabled ablation against the frozen,
  pinned-model task suite.

## Deliberate non-goals

- No universal “TDD for every task” mandate; test-first is the default for
  deterministic core behaviour and bug reproduction, while integrations and
  ambiguous requirements use the appropriate contract/acceptance approach.
- No line-coverage target as an acceptance criterion.
- No automatic production-code repair by the QA role.
- No claim that a persona's stated experience is proof of quality.
