# Skill Observation Log

Observations captured during task-oriented work.

**Status key:** OPEN = not yet actioned | ACTIONED (YYYY-MM-DD) = skill updated/created | DECLINED (YYYY-MM-DD) = user decided not to pursue — resolved statuses always carry their resolution date

---

## 2026-09-16

Checkpoint: no observations after three completed research tasks.

Checkpoint: no observations after six completed discovery and direction tasks.

## 2026-09-17

### Observation 1: Separate product repositories from shipped runtimes

**Status:** OPEN
**Date:** 2026-09-17
**Session context:** Surveying public coding-agent repositories to derive a control-plane architecture.
**Skill:** New skill candidate: public-product architecture research
**Type:** open-source
**Phase/Area:** Source qualification

**Issue:** Many vendor repositories expose documentation, installers, SDKs, plugins, examples, or release metadata while the shipped agent runtime remains proprietary. Treating those repositories as implementation evidence produces incorrect language and architecture conclusions.

**Suggested improvement:** Create a source-research workflow that classifies each product before analysis: source-backed runtime, source-backed adapter only, source-available but license-restricted, or source-unavailable. Require a manifest/build entrypoint and runtime source path before inferring internals.

**Principle:** Establish the evidentiary scope of an artifact before deriving technical architecture from it.

Checkpoint: source-qualification observation remains sufficient after completed evidence review.

Checkpoint: no additional reusable observations after writing the evidence record.

Checkpoint: no additional reusable observations after the plan-gap comparison.

Checkpoint: no additional reusable observations after multi-provider authentication research.

Checkpoint: no additional reusable observations after authentication architecture documentation.

### Observation 2: Synchronize source architecture and workstream plans

**Status:** OPEN
**Date:** 2026-09-17
**Session context:** Applying source-backed agent-harness learnings across the HTML architecture authority and individual Linear workstream plans.
**Skill:** New skill candidate: architecture-plan synchronization
**Type:** documentation
**Phase/Area:** Plan maintenance

**Issue:** An architecture document and its owner-specific delivery plans can silently diverge after new evidence arrives. In this case, the HTML document's wording collapsed direct model-provider account adapters and full agent CLI delegates, while later plan learnings correctly require different security, lifecycle, and measurement boundaries.

**Suggested improvement:** Create a documentation-maintenance workflow that maps each evidence-backed architectural correction to every derived plan, labels additions with an evidence date and source paths, and checks the architecture authority for contradicting claims before completion.

**Principle:** Architecture truth and executable work plans must evolve as one documented system; updating only one creates stale, unsafe implementation guidance.

Checkpoint: observations recorded after the Teerth and Manvi plan synchronization.

Checkpoint: no additional reusable observations after VAR-16 adapter-plan documentation.

Checkpoint: no additional reusable observations after measured Rust scope documentation.

Checkpoint: no additional reusable observation after VAR-5 CLI completion.

Checkpoint: no additional reusable observation after verification and documentation completion.

Checkpoint: no additional reusable observations after three completed skill-integration discovery tasks.

Checkpoint: no additional reusable observations after three completed evidence-skill implementation tasks.

Checkpoint: no additional reusable observations after six completed evidence-skill execution tasks.
