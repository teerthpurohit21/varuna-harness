# Varuna Linear implementation plans

This directory translates the source-of-truth architecture in
[`varuna-build-plan.html`](../../varuna-build-plan.html) into one executable
Markdown plan per current Linear issue. Linear remains the task/status source;
the HTML remains the architecture source. These files connect the two without
changing either contract.

These are derived execution views, not replacements for the canonical
`plan.md`, `specifications.md`, `decisions.md`, `memory.md`, or the HTML build
plan. Linear descriptions are task input; they cannot override accepted project
decisions or expand authority.

Snapshot: 2026-09-12 · Linear project filter: Varuna · Team: Varuna · Archived
included for reconciliation · Project: [Varuna](https://linear.app/varuna/project/varuna-6bb1be7fc11d)

Reconciliation: 16 issues total; 8 assigned to Manvi; 8 assigned to Teerth;
16 Backlog; 0 completed/cancelled; 0 unassigned; 0 shared/duplicated. Every
issue currently has Linear priority “No priority”; estimates are preserved in
the tables and task files. Linear reports no explicit `blockedBy`/`blocks`
relations, so the cross-owner sequence below is a build-plan integration view,
not invented Linear dependency metadata.

## Status after the Rust rewrite (2026-12-26)

Local status only. Linear itself was not changed. Each ticket file says what was
built and what is missing.

| Ticket | Status |
| --- | --- |
| VAR-5 | Done |
| VAR-6 | Done |
| VAR-7 | Done, live API check open |
| VAR-8 | Done |
| VAR-9 | Done |
| VAR-10 | Done |
| VAR-11 | Partly done |
| VAR-12 | Done, without language servers |
| VAR-13 | Done, scope confirmation open |
| VAR-14 | Done |
| VAR-15 | Done |
| VAR-16 | Done, live check open |
| VAR-17 | Done |
| VAR-18 | Done, live forge check open |
| VAR-19 | Done |
| VAR-20 | Partly done |

## Working agreement

Each task is built on its own branch and against fakes, fixtures, or a frozen
protocol. It must not depend on another in-progress branch. Sunday integration
is the first live wiring point.

For every context window:

1. Confirm repository, branch, scope, and permission boundaries.
2. Read this index, the task plan, the latest handoff, and relevant decisions.
3. Run the task baseline before making a change.
4. Complete one independently verifiable slice.
5. Run focused checks after the edit and the repository-wide evidence gate
   before claiming the task complete.
6. Checkpoint only a healthy baseline and record the exact next action.

Do not mark a task complete from implementation intent or a progress summary.
All acceptance checks and required evidence must pass. Retry, reset, rollback,
availability fallback, and model escalation are separate outcomes.

## Teerth Purohit

| Week | Linear | Plan | Milestone | Estimate |
| --- | --- | --- | --- | ---: |
| W1 | [VAR-5](https://linear.app/varuna/issue/VAR-5/w1-teerth-durable-session-configuration-and-ledger-foundations) | [Durable foundations](teerth/VAR-5.md) | Foundations | 8 |
| W2 | [VAR-7](https://linear.app/varuna/issue/VAR-7/w2-teerth-step-centric-agent-loop-and-streaming-backend-contract) | [Step-centric loop](teerth/VAR-7.md) | Loop, tools, permissions | 8 |
| W3 | [VAR-11](https://linear.app/varuna/issue/VAR-11/w3-teerth-multi-credential-oauth-account-connection) | [Account connection](teerth/VAR-11.md) | Account connection | 8 |
| W4 | [VAR-9](https://linear.app/varuna/issue/VAR-9/w4-teerth-permission-gate-phase-gate-checkpoints-and-undo) | [Permissions and undo](teerth/VAR-9.md) | Loop, tools, permissions | 8 |
| W5 | [VAR-13](https://linear.app/varuna/issue/VAR-13/w5-teerth-persistent-repository-intelligence-and-scoped-repo-map) | [Repository intelligence](teerth/VAR-13.md) | Verification & repo intelligence | 8 |
| W6 | [VAR-15](https://linear.app/varuna/issue/VAR-15/w6-teerth-toolcall-normalizer-routing-recovery-and-context-control) | [Normalizer and context control](teerth/VAR-15.md) | Normalizer & context economics | 8 |
| W7 | [VAR-17](https://linear.app/varuna/issue/VAR-17/w7-teerth-agent-backend-delegation-and-lifecycle-ownership) | [Agent delegation](teerth/VAR-17.md) | Remaining providers & agent backends | 8 |
| W8 | [VAR-19](https://linear.app/varuna/issue/VAR-19/w8-teerth-mcp-trust-boundary-subagents-cross-review-and-escalation) | [MCP, subagents, and escalation](teerth/VAR-19.md) | Subagents, cross-review, escalation | 8 |

## Manvi Soni

| Week | Linear | Plan | Milestone | Estimate |
| --- | --- | --- | --- | ---: |
| W1 | [VAR-6](https://linear.app/varuna/issue/VAR-6/w1-manvi-cli-application-shell-and-deterministic-output-renderers) | [CLI and renderers](manvi/VAR-6.md) | Foundations | 5 |
| W2 | [VAR-8](https://linear.app/varuna/issue/VAR-8/w2-manvi-read-only-tool-surface-v1) | [Read-only tools](manvi/VAR-8.md) | Loop, tools, permissions | 5 |
| W3 | [VAR-10](https://linear.app/varuna/issue/VAR-10/w3-manvi-mutation-tools-anchored-edit-write-bash-and-diff-evidence) | [Mutation tools](manvi/VAR-10.md) | Loop, tools, permissions | 5 |
| W4 | [VAR-12](https://linear.app/varuna/issue/VAR-12/w4-manvi-verification-ladder-and-evidence-reports) | [Verification ladder](manvi/VAR-12.md) | Verification & repo intelligence | 5 |
| W5 | [VAR-14](https://linear.app/varuna/issue/VAR-14/w5-manvi-yama-quality-planning-regression-promotion-and-test-impact) | [Yama quality runtime](manvi/VAR-14.md) | Verification & repo intelligence | 5 |
| W6 | [VAR-16](https://linear.app/varuna/issue/VAR-16/w6-manvi-deepseek-and-local-ollama-model-adapters) | [DeepSeek and Ollama](manvi/VAR-16.md) | Normalizer & context economics | 5 |
| W7 | [VAR-18](https://linear.app/varuna/issue/VAR-18/w7-manvi-git-workflow-and-github-forge-adapter) | [Git and forge](manvi/VAR-18.md) | Version control & forge | 5 |
| W8 | [VAR-20](https://linear.app/varuna/issue/VAR-20/w8-manvi-distribution-sdk-acp-ci-wrapper-and-evaluation-runner) | [Distribution and evaluation runner](manvi/VAR-20.md) | Distribution | 5 |

## Cross-owner integration order

The week number is the integration cadence, not a hidden dependency edge.
Within each week, both tasks remain independently testable. At Sunday wiring:

- W1 joins durable event/config foundations to deterministic CLI rendering.
- W2 joins the loop contract to directly executable read-only tools.
- W3 joins account credentials to mutation executors without moving permission
  enforcement into the tools.
- W4 joins the permission/checkpoint gate to evidence-producing verification.
- W5 joins the persistent graph to Yama's fixture-driven test-impact selector.
- W6 joins normalized routing/context recovery to DeepSeek and Ollama adapters.
- W7 joins task-level agent delegation to Git/forge workflows.
- W8 joins trusted MCP/subagents/review/escalation to packaged interfaces and
  the evaluation runner.
