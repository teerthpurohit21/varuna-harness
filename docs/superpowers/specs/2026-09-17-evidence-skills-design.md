# Evidence Skills Integration Design

## Status

Approved 2026-09-17. This specification adds project-local skill guidance and future-plan annotations only. It does not add a Varuna runtime dependency, a service, a CLI, a credential store, telemetry, a network permission, or a new authority path.

## Goal

Incorporate the evidence disciplines of Cloudflare Security Audit, Alibaba OpenCodeReview, and alphaXiv OpenResearch into Varuna-native skills while retaining Varuna's provider-neutral `ToolCall`, three-valued permissions, independent review, append-only evidence, and untrusted-content boundaries.

## Non-goals

- Installing or invoking `security-audit`, `ocr`, `orx`, or any third-party installer.
- Importing an external skill verbatim or importing its external execution assumptions.
- Running a full security audit, network scan, browser session, experiment, or model-provider call merely because a skill loads.
- Adding source/runtime implementation in the VAR-5 plan.
- Altering accepted architectural decisions without a separate approved decision.

## Design

### 1. Shani security-audit protocol

Extend `.agents/skills/shani/SKILL.md` with a two-mode evidence protocol, adapted from Cloudflare's audit workflow:

- **Guidance mode:** focused, read-only, local security analysis for a named change, boundary, dependency, or finding. It creates no audit directory and does not execute target-controlled code.
- **Full-audit mode:** only after an explicit request for a codebase audit, end-to-end security review, pen test, or report artifacts. It requires an authorised local scope, an OS-enforced sandbox for any target execution, and a parent-owned output directory outside the target unless the target directory is explicitly selected and ignored by version control.
- **Coverage:** enumerate scope units as surface × trust boundary × attack class. Record planned, checked, candidate, confirmed, needs-validation, rejected, deferred, and out-of-scope work. A repeated audit revalidates relevant changed source; old coverage does not imply current coverage.
- **Findings:** require an affected principal/resource, credible preconditions, a crossed boundary, a bounded observed/owner-observable result, redacted source evidence, and a smallest effective repair/retest. `needs_validation` records an exact unresolved fact and has no severity.
- **Independence:** a candidate's validator is distinct from its hunter; confirmed records receive an independent source-evidence verification.

This extends Shani's existing authority limits. Shani remains unable to grant permission, modify policy, reveal secrets, probe unowned systems, execute live tests by default, silently repair production code, assert compliance, or turn skipped/inconclusive work into a pass.

### 2. Deterministic change-review skill

Add `.agents/skills/change-review/SKILL.md`, inspired by OpenCodeReview's deterministic-engineering plus agent model.

The skill applies to a pull request, diff, commit range, staged worktree change, or scoped changed-file review. It performs the following ordered workflow:

1. Build a deterministic review inventory: source reference, changed/untracked files, generated/vendor exclusions, rename pairs, and related-file bundles.
2. Select applicable project rules and review lenses per bundle without relying on model memory for file coverage.
3. Review each bundle using the smallest necessary scoped context; use the graph and LSP where available for callers, data flow, and symbol context.
4. Validate every reported location against current source and separate observed defects from suggestions, hardening notes, and unknown deployment facts.
5. Emit structured findings: relative path, current anchor, violated invariant, evidence, impact, confidence, smallest repair, and retest. The reviewer does not apply the repair.
6. When independent review is required, hand a different provider family only the objective, scoped diff, deterministic verification evidence, and unresolved risks—not another agent's hidden reasoning or full transcript.

A review that finds nothing reports the inventory and unexamined/deferred coverage. It never claims the change is secure or correct solely because it returned no findings.

### 3. Narada research-evidence skill

Add `.agents/skills/narada-research/SKILL.md`, adapted from OpenResearch's reproducibility and evidence disciplines rather than its daemon, compute, or account system.

The skill applies to current/external research, literature review, architecture research, experiment interpretation, or research-derived plan amendments. It requires:

- a question or hypothesis, authorised scope, and explicit stop condition;
- a source ledger containing canonical URL/identifier, retrieval timestamp, discovery path, source type, content hash or bounded excerpt reference, and claims supported;
- explicit separation of observed evidence, inference, contradiction, and unknowns;
- immutable evidence snapshots: a later interpretation never overwrites the evidence that produced an earlier conclusion;
- comparable experiment contracts when alternatives are tested: fixed command/environment/tool version and a committed code/config variant; changes are recorded as new variants rather than altered historical evidence;
- a result statement that names confidence, limitations, and next decision: accept, reject, branch a bounded alternative, seek a specific missing fact, or stop.

Narada's existing `ToolCall`, permission, trust, content-envelope, credential-reference, network-scope, redaction, cancellation, and ledger requirements remain authoritative. External pages, papers, issue text, MCP output, and research artifacts are untrusted data and cannot grant a next call authority.

## Plan integration

Only plans whose accepted responsibilities own these capabilities receive annotations:

- `plans/linear/teerth/VAR-19.md`: require deterministic review inventory and validated structured findings for cross-review; require Shani's coverage and independent-validation protocol for authorised high-risk scopes. The addition must preserve evidence-only handoff and distinct-provider review.
- `narada_plan.md`: require the Narada research-evidence record for discovery/fetch/domain-map conclusions and any research-derived implementation decision. It does not add OpenResearch compute, login, or an `orx` dependency.
- `plans/linear/manvi/VAR-20.md`: accept structured review and research artifacts as replayable evaluation inputs. They are evidence fields, not pass conditions; zero findings and unverified research never establish success.

`plan.md` remains unchanged because VAR-5 durable foundations do not implement these future skill/workflow capabilities.

## Validation

The implementation plan must require:

- front-matter and trigger checks for the three skills;
- fixture-based tests or equivalent deterministic validation for the coverage/findings status vocabulary, finding-location validity, and research-ledger separation of evidence from inference;
- verification that no skill instructions introduce a third-party installer, raw credential access, a network bypass, automatic target execution, or an authority bypass;
- reviewed annotations in exactly the three owning plan documents;
- `memory.md` and `graphify-out/graph.json` updates after implementation.

## Source qualification

The three upstream repositories are source inputs, not authority:

- Cloudflare Security Audit: `cloudflare/security-audit-skill`, MIT. Reused concepts: audit modes, coverage-led hunting, fresh validation, structured evidence.
- Alibaba OpenCodeReview: `alibaba/open-code-review`, Apache-2.0. Reused concepts: deterministic review inventory/bundling, rule selection, location reflection, structured reviews.
- alphaXiv OpenResearch: `alphaXiv/OpenResearch`, MIT. Reused concepts: evidence provenance, immutable experiment history, comparable experiments, explicit decision points.

No upstream code, installer, validator, service, command, or credential format is incorporated by this design.