# Constructing Reliable Harnesses for Long-Running AI Agents

## Executive view

An agent harness is the operating system around a model: the run loop, tools, workspace, persistent state, tests, recovery rules, and evaluation system that turn individual model calls into dependable work. For tasks lasting many context windows, the harness—not merely the prompt—largely determines whether an agent makes orderly progress or produces a half-finished, untraceable result.

The three source documents point to a consistent thesis:

> Reliability over hours is achieved by repeatedly reducing a large objective to a verified next unit of work, persisting only the state that the next unit needs, and restarting from clean checkpoints when coherence declines.

Anthropic's implementation guidance emphasizes a first-run initializer, a durable feature list, incremental coding, a progress log, source-control checkpoints, and end-to-end verification. Its context-engineering guidance frames context as a scarce attention budget: retrieve precise information just in time, rather than stuffing everything into the prompt. The reliability paper adds the missing operational discipline: evaluate success repeatedly over the actual task horizon, credit safe partial completion, detect behavioral meltdowns, and use a reset to preserve work rather than letting a confused trajectory continue.

This report translates those ideas into a practical harness blueprint for coding, research, operations, analysis, and document-production agents.

## 1. The real problem: durable progress, not a giant context window

Long-running work fails differently from a single question-answer turn. A task may require thousands of tool actions, external system calls, revisions, and decisions. The model has finite context; tool outputs are noisy; errors compound; and a successor context window must infer intent from an imperfect snapshot.

Anthropic identifies two characteristic failures in long-running coding agents: attempting an entire project in one pass and leaving unfinished, undocumented work; and inspecting a partially complete project in a later session and declaring victory prematurely. [Effective harnesses for long-running agents](https://www.anthropic.com/engineering/effective-harnesses-for-long-running-agents) proposes separating first-run setup from the recurring worker loop to counter both.

The reliability study argues that short-task `pass@1` is not a production reliability metric. In its 396-task, 23,392-episode study, aggregate success dropped from 76.3% on short tasks to 52.1% on very-long tasks; degradation varied substantially by domain. [Khanal, Tao & Zhou, *Beyond pass@1*](https://arxiv.org/pdf/2603.29231) The exact figures should be interpreted cautiously—the study covers ten open-source models and uses estimated human duration—but the design implication is strong: benchmark the job you will actually run, at its expected duration and with repeated attempts.

### Why naïve continuity fails

| Naïve approach | Failure mechanism | Harness replacement |
| --- | --- | --- |
| Put the whole project in the prompt | Attention is diluted; stale and irrelevant details compete with the current decision | Maintain a small, current operating brief plus retrieve-on-demand references |
| Let one agent “keep going” indefinitely | One mistaken assumption can contaminate many later steps | Checkpoint verified state and restart at natural task boundaries |
| Ask the model to remember progress | Memory is implicit, lossy, and disappears with context resets | Make progress an explicit, versioned artifact |
| Mark work done when code or prose looks plausible | Local checks miss user-visible failures and specification gaps | Require acceptance criteria and independent end-to-end verification |
| Measure a single success rate | Hides variance, partial progress, and trajectory collapse | Measure decay by horizon, repeat runs, partial completion, and meltdowns |

## 2. Core principles for the harness

### 2.1 Context is a budget, not a warehouse

Context engineering is the continuous selection of the smallest high-signal token set likely to yield the desired next action—not just the wording of a system prompt. Anthropic notes that longer contexts can suffer from relevance loss (“context rot”), so a larger window does not remove the need for curation. [Effective context engineering](https://www.anthropic.com/engineering/effective-context-engineering-for-ai-agents)

Use a three-layer model:

1. **Always-on operating context** — mission, safety/authority bounds, success definition, tool guide, current milestone, and links/identifiers for state.
2. **Milestone context** — accepted requirements, decisions, dependencies, tests, and the short handoff for the current work item.
3. **On-demand evidence** — source files, database slices, web pages, logs, prior artifacts, and tool outputs brought in only when needed.

The model should receive identifiers—paths, URLs, issue IDs, queries, commit hashes—not a permanent copy of every underlying object. This is a practical form of progressive disclosure.

### 2.2 Make the plan executable and hard to game

The project backlog is not a status document. It is a contract that defines what “complete” means. In Anthropic's example, each feature is represented as structured, end-to-end steps with a boolean pass status. Agents may change the status after verification, but should not casually edit or delete requirements. JSON is useful because it is easy to validate and less free-form than a Markdown checklist.

For any domain, define atomic work items with:

```json
{
  "id": "AUTH-017",
  "priority": 1,
  "description": "A signed-in user can revoke an active API key.",
  "acceptance_checks": [
    "Create a key and confirm it authorizes a request.",
    "Revoke it from the account UI.",
    "Confirm the same key is rejected and audit state is retained."
  ],
  "criticality": "high",
  "dependencies": ["AUTH-004"],
  "state": "not_started",
  "evidence": []
}
```

Important controls:

- Require a unique ID and immutable acceptance checks after initial approval.
- Allow status transitions only through a validator: `not_started → in_progress → verified` or `blocked`.
- Store evidence (test output reference, screenshot, artifact hash, reviewer decision) with `verified`.
- Define a policy for false completion: a failed acceptance check reopens the item and records why.
- Separate discovery work from delivery work. “Investigate API behavior” should yield an evidence artifact, not be silently treated as a product feature.

### 2.3 One session, one meaningful unit of change

The recurring worker should choose the highest-value unverified item it can complete within an allocated budget. It should not begin several cross-cutting changes simply because the model can see them.

Incrementality supplies three benefits:

- It bounds the blast radius of an incorrect decision.
- It makes the next session’s starting state intelligible.
- It creates frequent, testable checkpoints that permit recovery.

The unit does not need to be tiny. It needs to be independently testable and leave the environment cleaner than it found it. For a research harness this could be “verify and synthesize the three primary sources for claim C-12”; for an operations harness, “reconcile and safely correct the 14 records selected by the validation query.”

### 2.4 Persist facts and decisions, not transcript residue

Structured notes are valuable when they are scoped and selective. They should preserve decisions, open questions, verified facts, current state, and exact next steps—not a stream-of-consciousness replay of the agent’s thought process.

This point deserves nuance. Anthropic presents note-taking as a valuable mechanism for persistence across resets. The reliability paper found that its particular memory-augmented scaffold did not improve long-horizon performance for the ten tested open models and hurt six; it explicitly cautions against deploying naïve episodic memory without calibration. These are compatible findings: external memory is a useful capability, but indiscriminately injecting a growing scratchpad can consume context and amplify stale mistakes. Treat memory as a cache with scope, provenance, and expiration—not as an ever-growing autobiography.

### 2.5 Verification is a production feature

Agents often pass unit tests or inspect an API response and still fail in the real user journey. Anthropic found that explicit instruction and browser automation for end-to-end testing materially improved web-app outcomes. Harnesses should grant verification tools appropriate to the domain and make their use a completion gate.

Use a verification ladder:

1. Static checks: syntax, schema, lint, permissions, policy constraints.
2. Local behavioral checks: unit/component tests or deterministic calculations.
3. Integration checks: systems communicate correctly.
4. End-to-end acceptance checks: execute the specified user or operator workflow.
5. Artifact inspection: screenshots, rendered documents, sampled outputs, or human review for quality dimensions automation cannot evaluate.

Only the final relevant rung is sufficient to mark a work item verified. Lower rungs diagnose faster; they do not substitute for acceptance.

## 3. Reference architecture

```text
                   ┌────────────────────────────────┐
                   │ Orchestrator / policy controller │
                   │ budgets, authority, retry rules  │
                   └───────────────┬────────────────┘
                                   │ starts/resets
     ┌─────────────────────────────▼─────────────────────────────┐
     │ Session worker                                              │
     │ orient → health check → select one item → execute → verify │
     └───────┬──────────────────┬──────────────────┬──────────────┘
             │                  │                  │
      ┌──────▼──────┐   ┌───────▼────────┐  ┌─────▼─────────┐
      │ Tool layer  │   │ Durable state   │  │ Evaluation &  │
      │ narrow,     │   │ spec / ledger / │  │ observability │
      │ clear APIs  │   │ checkpoints     │  │ tests / traces│
      └──────┬──────┘   └───────┬────────┘  └─────┬─────────┘
             │                  │                  │
             └──────────────────┴──────────────────┘
                        workspace / external systems
```

### Components and responsibilities

| Component | Must do | Must not do |
| --- | --- | --- |
| Initializer | Create the workspace contract, execution bootstrap, backlog, baseline tests, initial checkpoint | Attempt to complete the entire mission |
| Session worker | Restore bearings, make one verified increment, write a handoff | Invent requirements or silently broaden authority |
| Orchestrator | Enforce budgets, schedule retries/resets, route escalation, track completion | Hide failures by endlessly retrying |
| Durable state | Preserve compact, attributable, machine-checkable facts | Become an unbounded dump of old chat/tool output |
| Tool layer | Offer clear, non-overlapping, token-efficient operations | Require the model to simulate opaque UI/API procedures in prose |
| Verifier | Independently test criteria and record evidence | Trust the worker’s self-report alone |
| Observer | Capture trajectories, costs, failures, and reliability metrics | Optimize only aggregate pass@1 |

## 4. The operating loop

### 4.1 Initialization: create the runway once

Use a specialized first-run agent or deterministic bootstrap. Its deliverables should include:

- `README/mission.md`: outcome, stakeholders, non-goals, authority, risk boundaries.
- `state/backlog.json`: atomic acceptance criteria, dependencies, priority, and status.
- `state/decision_log.jsonl`: material decisions with rationale, evidence, owner, and timestamp.
- `state/handoff.md`: compact current state and a literal next action.
- `scripts/healthcheck`: reproducibly starts or validates the environment.
- `scripts/verify`: runs the baseline and targeted acceptance checks.
- `state/checkpoints/`: versioned snapshots, commits, artifact hashes, and rollback data.
- `observability/`: structured event and tool trace records.

For code, this normally means an initial commit, a repeatable environment setup, and baseline tests that pass. For research, it means a source registry, claims ledger, citation convention, and a definition of what evidence counts. For operations, it means read-only health checks, dry-run support, approval thresholds, and audit records.

The initializer’s success condition is **a project another fresh worker can safely continue**, not visible feature volume.

### 4.2 Recurring worker protocol

Every new context window follows the same bounded ritual:

```text
1. Orient
   - Verify workspace/identity and permitted scope.
   - Read the current handoff, recent checkpoints, decisions, and backlog summary.

2. Establish a known-good baseline
   - Run healthcheck and smoke/acceptance test.
   - If broken, repair or escalate before starting new work.

3. Select and frame
   - Select the highest-priority unverified, unblocked item.
   - Load only the evidence and files needed for that item.
   - State the expected evidence needed to mark it verified.

4. Execute
   - Work within an action/token/time budget.
   - Write short, structured state updates only at decision points.

5. Verify
   - Run the appropriate acceptance test and inspect the resulting artifact.
   - Do not mark completion based on implementation intent.

6. Commit and hand off
   - Persist output, evidence, decisions, risks, and the next action.
   - Create a rollback checkpoint only when baseline integrity is restored.
```

The baseline check is crucial. It prevents a worker from layering a new change on top of an undocumented failure and then attributing the combined breakage to its own work.

### 4.3 Completion and escalation rules

The agent may declare the *mission* complete only when every required backlog item is `verified`, every required artifact is present, and the final end-to-end validation passes. A progress report is not proof of completion.

Escalate rather than improvise when:

- the requirement is genuinely ambiguous and alternatives have material consequences;
- an action would create external, financial, legal, security, or irreversible impact beyond granted authority;
- a dependency fails repeatedly or data integrity is uncertain;
- verification cannot establish a critical quality or safety property;
- the harness detects repeated non-progress after a reset.

## 5. Context and memory design

### 5.1 Use a compact session packet

Build a deterministic context packet at session start, constrained by a token budget:

```yaml
mission: one-sentence outcome and hard constraints
current_item: ID, acceptance checks, dependencies, risk level
status: baseline health, current checkpoint, remaining budget
decisions: last 3–10 material decisions, each with source reference
handoff: last verified result, blocker, exact next action
tool_guide: one-line purpose and selection rule for each available tool
retrieval_index: paths, URLs, query IDs, and artifact hashes
```

Avoid including raw historical tool output except when directly required for the current item. The agent can retrieve it by identifier. This aligns with Anthropic’s just-in-time retrieval approach: retain lightweight references, then load exact data when the next decision requires it.

### 5.2 Make memory typed and expiring

| Memory type | Example | Load policy | Expiration |
| --- | --- | --- | --- |
| Invariant | “Never modify production records without approval” | Always | Never without governance change |
| Decision | “Use OAuth PKCE because mobile client is public” | When relevant | Superseded by an explicit later decision |
| Working state | Current function, query, outline section | Current item only | At item verification/reset |
| Evidence | Test run, source passage, screenshot, artifact hash | On demand | Retain as required by audit policy |
| Hypothesis | “Rate limit may be causing 429s” | Current investigation | Remove after confirmation/refutation |
| Transcript residue | Full command output or abandoned exploration | Never by default | Clear aggressively |

Every retained item should answer: **what claim does this support, how trustworthy is it, and when should a worker load it?** If it cannot, it probably belongs in trace storage rather than working memory.

### 5.3 Compaction as a loss-controlled handoff

Compaction must be tested, not assumed. Anthropic recommends initially optimizing for recall—preserve decisions, unresolved bugs, and implementation details—then improving precision by removing redundant material. A robust compaction prompt should produce structured fields, not only prose:

```json
{
  "verified_facts": [],
  "unverified_hypotheses": [],
  "decisions_and_rationale": [],
  "changed_artifacts": [],
  "validation_evidence": [],
  "open_risks": [],
  "next_action": "",
  "retrieval_references": []
}
```

Run fidelity audits by taking real long traces, compacting them, and testing whether a fresh agent can answer critical state questions and continue successfully. Track omitted-decision defects separately from ordinary task failures.

## 6. Tool and environment design

Tools are the model’s action language. A vague or overlapping toolset forces needless planning and increases both token cost and error probability. Anthropic recommends self-contained, clear, error-robust tools with descriptive parameters and minimal functional overlap.

### Design rules

- Give each tool a primary job and a crisp selection rule.
- Return concise structured output first; let the agent request detail by cursor, field, or ID.
- Make destructive operations explicit (`dry_run`, `approval_id`, `expected_version`, `idempotency_key`).
- Surface preconditions, error causes, and recovery paths in structured form.
- Prefer deterministic programmatic checks to model-judged success when possible.
- Include read-only inspection and safe simulation tools; autonomy is unsafe if the only way to learn is to act.
- Instrument every call with task ID, item ID, duration, result, token cost, and error category.

### Example: bad vs. good operational tool

| Bad | Better |
| --- | --- |
| `manage_customer(action, payload)` with dozens of implicit action modes | `get_customer(customer_id)`, `validate_customer_change(customer_id, patch, expected_version)`, `apply_customer_change(approval_id, idempotency_key)` |
| Returns entire customer history | Returns a summary plus `history_cursor` for paged retrieval |
| Error: “failed” | Error: `VERSION_CONFLICT`, current version, conflicting fields, and safe next actions |

## 7. Reliability controls and recovery

### 7.1 Detect coherence loss early

The reliability paper defines a Meltdown Onset Point (MOP) using a sudden rise in sliding-window entropy of tool calls: agents begin looping, contradicting observations, or using tools in an incoherent pattern. Do not use this as a universal automated truth detector—valid exploration can be diverse—but use it alongside no-progress time, repeated errors, context utilization, and contradiction signals.

Suggested circuit breakers:

| Signal | Trigger example | Response |
| --- | --- | --- |
| Repeated action | Same failing call 3 times without new evidence | Stop, retrieve error guide, choose a different diagnostic path |
| No verified progress | No state transition within budget | Write a blocker handoff and reset or escalate |
| Tool-call entropy spike | Calibrated MOP threshold crossed | Checkpoint current state, start a clean context with a narrower task packet |
| Context pressure | Context reaches a safe compaction threshold | Compact, validate the handoff, then restart |
| Baseline regression | Smoke test fails after change | Roll back to last known-good checkpoint or repair before proceeding |
| External instability | Rate limits, provider error, quota exhaustion | Back off, fail over if authorized, record infrastructure failure separately |

The paper’s most useful operational recommendation is to reset context after a meltdown warning rather than simply abandon work. Preserve the last verified checkpoint, not the confused trajectory. This converts a failure spiral into a bounded recovery event.

### 7.2 Separate agent failure from infrastructure failure

Long jobs fail because credentials expire, quotas are exhausted, services return transient errors, and providers change availability. The reliability study reports this as a validity threat: an episode that cannot run should not be counted as a model reasoning failure. Track infrastructure completion rate separately from task success.

Practical controls include health probes, quotas and budget preflight checks, retry policies with jitter, idempotency keys, provider fallbacks where allowed, and a clearly labelled “inconclusive / infrastructure failed” outcome.

### 7.3 Use checkpoints as control boundaries

A checkpoint should contain:

- the versioned workspace or immutable artifact hash;
- backlog state and verification evidence;
- current environment/configuration version;
- decision and handoff records;
- a reproducible command or procedure to validate it.

Checkpoint only after the baseline is healthy. Otherwise, the harness may preserve corruption as its new starting point.

## 8. Evaluation: measure the reliability curve, not a demo

The paper proposes four complementary metrics. Adopt the concepts even if you use simplified implementations initially.

| Metric | Question answered | Practical use |
| --- | --- | --- |
| Reliability Decay Curve (RDC) | How does repeated success change as task horizon grows? | Compare models/harness versions across short, medium, long, and very-long work |
| Variance Amplification Factor (VAF) | Does longer work create more outcome variability? | Identify systems that sometimes find long-task strategies versus those that uniformly fail |
| Graceful Degradation Score (GDS) | How much critical work is correctly completed when full success fails? | Reward safe, useful partial delivery and prioritize recovery value |
| Meltdown Onset Point (MOP) | When does the trajectory become disorganized? | Tune checkpoint/reset triggers and diagnose failure dynamics |

### 8.1 A practical scorecard

For each representative task, run at least three independent episodes per configuration, stratified by domain and *agent-relevant* complexity. Log:

- full completion rate and repeat-success rate (`pass@k`);
- critical-subtask-weighted GDS;
- task duration, model steps, token and dollar cost;
- baseline regressions and rollback count;
- reset/recovery success rate;
- time to first verified increment;
- infrastructure completion rate;
- human escalation rate and reason;
- safety/policy violations (must be a blocking quality measure, not averaged away).

The paper warns that human-time duration is an imperfect proxy: document-processing work classified as long may require few agent actions, while apparently short work can demand difficult diagnosis. Segment results by tool calls, branching, dependency depth, irreversible-action risk, and domain—not duration alone.

### 8.2 Evaluation gates for a harness release

Do not promote a new prompt, memory system, tool, or orchestrator policy based only on a polished success trace. Require:

1. A fixed regression suite of atomic and long-horizon tasks.
2. Repeated trials with isolated workspaces.
3. Paired comparison against the existing harness.
4. Quality, cost, latency, and safety measurements.
5. Error taxonomy and trajectory review for regressions.
6. Canary deployment with rollback criteria.

This guards against a common trap: a memory feature may help a few dramatic examples while harming median reliability through context overhead or stale-state injection.

## 9. Build sequence: a 90-day pragmatic roadmap

### Phase 1 — Establish a reliable single-worker loop (weeks 1–3)

- Select 20–40 representative tasks; include high-value failures, not just easy demos.
- Define atomic acceptance criteria and a basic weighted GDS.
- Create deterministic setup, smoke test, verifier, and checkpoint scripts.
- Implement the initializer and the recurring session protocol.
- Persist backlog, decision log, and compact handoff artifacts.
- Collect full trajectories before optimizing behavior.

**Exit condition:** a fresh worker can pick up a task after a forced context reset and reproduce baseline health before making a verified increment.

### Phase 2 — Engineer context and tools (weeks 4–6)

- Introduce a token-budgeted session packet and just-in-time retrieval index.
- Remove overlapping tools; convert verbose results to paged structured outputs.
- Implement compaction with fidelity tests on historical traces.
- Add typed memory scopes and expiration, avoiding automatic injection of all past notes.
- Add external-action safeguards: dry run, approval, idempotency, and audit fields.

**Exit condition:** compared with the baseline, the agent uses less irrelevant context while maintaining or improving acceptance performance.

### Phase 3 — Add recovery and observability (weeks 7–9)

- Detect repeated failures, no-progress intervals, baseline regressions, and entropy/looping proxies.
- Add checkpoint-and-reset recovery and distinguish it from retries.
- Track infrastructure failures separately and add preflight checks.
- Build a run dashboard with task, horizon, outcome, cost, state transitions, and trace links.

**Exit condition:** a deliberately induced bad path causes a bounded recovery or a useful escalation, never an endless loop or silent false completion.

### Phase 4 — Optimize against the real reliability frontier (weeks 10–12)

- Run repeated trials by domain and horizon; calculate RDC, GDS, reset success, and costs.
- Compare model and harness variants at the target horizon, not only on short tasks.
- Tune task decomposition, checkpoint frequency, retrieval policy, and reset thresholds.
- Evaluate specialists/subagents only where parallel exploration or independent verification is genuinely beneficial.

**Exit condition:** the chosen configuration improves the agreed production scorecard with no unacceptable safety or cost regression.

## 10. When to use multi-agent designs

Subagents are useful when a coordinator can divide work into low-coupling investigations and receive compact, independently checkable summaries. Anthropic highlights complex research and analysis as a good fit: deep exploration remains isolated, while the lead agent synthesizes a 1,000–2,000 token result.

Use them for:

- parallel source discovery, codebase reconnaissance, test design, or alternative solution evaluation;
- independent verification or adversarial review;
- expensive tool work whose raw output would otherwise pollute the coordinator’s context.

Avoid them when the work requires a single tightly coupled transactional state, when handoffs are more expensive than the work, or when responsibility cannot be made explicit. More agents do not automatically create more reliability; they can propagate misunderstanding. Treat every delegation as a typed contract: objective, inputs, scope, expected artifact, verification method, budget, and stop condition.

## 11. A reusable worker prompt skeleton

```text
<mission>
Deliver the stated outcome. Do not claim full completion until all required work
items are verified by their acceptance checks.
</mission>

<operating_rules>
- Treat workspace state, backlog, checkpoints, and evidence as the source of truth.
- Work on one highest-priority unverified item at a time.
- Do not change acceptance criteria to make an item pass.
- Before new work, run the baseline health check. Repair or report a regression first.
- Use tools only for their documented purpose; retrieve detail just in time.
- Persist only verified facts, explicit decisions, unresolved risks, and exact next actions.
- When stuck or coherence declines, checkpoint verified work and reset/escalate; do not loop.
</operating_rules>

<session_protocol>
1. Read current handoff, recent decisions/checkpoint, and relevant backlog item.
2. Run healthcheck and required smoke test.
3. Select one item and state its acceptance evidence.
4. Implement/investigate within budget.
5. Run the item’s end-to-end verifier and inspect output.
6. Update status only if evidence passes; write checkpoint and handoff.
</session_protocol>
```

The skeleton intentionally encodes behavioral invariants, not brittle step-by-step logic for every edge case. Add task-specific examples only after observing a recurrent failure mode.

## 12. Decisions to make before implementation

1. **What is the smallest valuable end-to-end work item?** If this cannot be stated, the harness cannot reliably schedule or verify it.
2. **What counts as evidence?** Define the evaluator before granting autonomy.
3. **Which state is authoritative?** Assign sources of truth for requirements, workspace, decisions, and external systems.
4. **What is reversible?** Map checkpoints, approvals, and idempotency around irreversible actions.
5. **What is the context budget?** Reserve capacity for the current item and verifier; do not spend it on indiscriminate history.
6. **What starts a reset, retry, rollback, or escalation?** Make these explicit policies instead of hoping the model self-corrects.
7. **What horizon will production tasks have?** Evaluate models and harnesses there, repeatedly.

## Conclusion

The strongest long-running harness is not a monolithic super-prompt or an unlimited memory store. It is a disciplined system of short, verifiable work cycles: initialize a navigable environment; keep an immutable, testable definition of done; retrieve high-signal context only when needed; checkpoint clean progress; and reset from verified state when trajectory quality declines.

The key tension is productive: persistence makes multi-session work possible, while context curation prevents persistence from becoming pollution. Resolve it with typed, evidence-linked, scoped memory and with a reliable evaluation loop. Then improve the harness using the reliability curve of your real tasks—not a single successful demo.

## Sources

1. Justin Young, Anthropic. [“Effective harnesses for long-running agents.”](https://www.anthropic.com/engineering/effective-harnesses-for-long-running-agents) November 26, 2025.
2. Anthropic. [“Effective context engineering for AI agents.”](https://www.anthropic.com/engineering/effective-context-engineering-for-ai-agents) September 29, 2025.
3. Aaditya Khanal, Yangyang Tao, and Junxiu Zhou. [“Beyond pass@1: A Reliability Science Framework for Long-Horizon LLM Agents.”](https://arxiv.org/pdf/2603.29231) arXiv:2603.29231, version 1, March 31, 2026.

### Source limitations

The Anthropic articles are engineering guidance and examples from Anthropic’s own agent work, not controlled universal prescriptions. The reliability paper is a preprint studying a specific 396-task benchmark, two scaffolds, and ten open-source models; its numerical results should be validated against the target model, tools, tasks, and risk environment before being used for procurement or deployment decisions.
