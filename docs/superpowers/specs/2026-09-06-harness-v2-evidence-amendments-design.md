# Varuna build plan v2 — evidence-grounded amendments

**Status:** design approved 2026-09-06, not yet applied
**Applies to:** `varuna-build-plan.html` v1 (25 sections, drafted 2026-09-04, expanded 2026-09-05)
**Produces:** build plan v2, six new `decisions.md` entries, one `THIRD_PARTY.md` entry

---

## Why this exists

Eight papers were read against the v1 build plan. The dominant finding is that
**v1 already anticipates most of their conclusions** — five logged decisions are
independently corroborated, which upgrades them from reasoned to evidence-backed:

| v1 decision | Corroborating result |
|---|---|
| Step record, not transcript, crosses tiers | Structured summaries beat raw trajectories as comparison substrate (Scaling/PDR, Finding 1); the entire TACIT design |
| Escalation routes on failure taxonomy | Typed feedback (compile → test → security) drives 23% → 64% (VRpilot) |
| Divergence checking at the cheap tier | Is RTV at N=2; G=2 pairwise is the winning configuration |
| Cheap tier compresses logs before the strong tier reads them | Context compaction / state offloading (Harness survey) |
| Test the world, not the self-report | Oracle adequacy, named the central open problem (Harness survey) |

So this document is not an absorption pass. It records the **deltas**, and the
organising insight is narrower than "add findings":

> **Two of the seven mechanisms claimed in §01 have no machinery behind them.**
> Mechanism 1 (scoped declarative tasks) and mechanism 6 (the lessons log) are
> asserted in the bet, consumed elsewhere in the plan, and implemented nowhere.
> Amendments 3 and 6 build them. The rest sharpen mechanisms that already exist.

Seven mechanisms stay seven. This follows the precedent set when divergence
checking was deliberately folded into cross-review rather than added as an
eighth, in order to keep the count stable across `specifications.md`, §01 and
the ablation table.

## What this is not

- Not a re-derivation of v1. Sections not listed in the change inventory are unchanged.
- Not an adoption of test-time compute scaling. See *Deliberately rejected*, below.
- Not a correction of §01's leaderboard bars. The papers are January-2026
  snapshots (Terminal-Bench 2.0 tops at 63%, SWE-Bench Pro public at 43.6%);
  §01's figures (74.7% / ~55%) are presumed live-leaderboard readings and are
  left alone. The papers are used as evidence about **failure structure**, not
  about the bar.

---

# Amendment 1 — The deterministic failure taxonomy

**Lands in:** §14 (Errors & recovery), as a new subsection.
**Referenced by:** §04 stop conditions, §05 guard seam, §18 escalation trigger.

## The gap

§18 routes on *which verify rung failed*, which presupposes the step produced a
diff. Roughly half of real failures never do. SWE-Bench Pro splits its failure
table on exactly this line: Claude Sonnet 4 **failed to submit 55.9%** of the
time, and those failures are tool-use, context overflow and loops — not
reasoning. v1 has no policy for them, because verify never ran.

## The taxonomy

Every detector is deterministic. No model call, no judgement.

| Class | Detector | Evidence | Routes to |
|---|---|---|---|
| **Informational** | Head command of a `bash` call not on PATH (pre-execution guard) | 24.1% of all command failures — largest single class | Harness returns what *is* available from stack detection; same tier |
| | Module or import not found in an execution result | 8.3% | Install-or-report; never a model retry |
| | File or directory not found | 11.1% | Return the actual listing; same tier |
| **Mechanical** | Edit anchor ladder exhausted | Recovery falls 90.5% → 57.2% after one failed edit, and keeps falling | Own counter, separate from verify failures. Two consecutive → forced re-read of the anchor region |
| | Resource exhaustion (OOM, timeout, disk) | — | Existing §14 recovery ladder, unchanged |
| **Attentional** | Identical `(tool, args)` repeated N times within an attempt | "Step repetition" — a top execution failure | **Context rebuild, never escalation** |
| | File re-read with an unchanged freshness token | "Endless file reading" — 17.0% of Sonnet-4 failures | Same |
| | N consecutive calls with no filesystem or git mutation and no new verify result | "Unaware of termination conditions" | Same |
| | Context budget consumed against steps remaining | Context overflow — 35.6% of Sonnet-4 failures | Same |
| **Reasoning** | Test assertion; architectural disagreement | — | §18's existing table, unchanged |

## Claims this amendment makes

**1. Attentional failures route to context rebuild, never to escalation.**
When an agent is looping, the context is broken. Sending that same context to a
stronger model buys a more expensive instance of the same failure. §04 already
establishes that rebuilding an attempt from the step record is cheap, precisely
because context does not grow monotonically across attempts — this amendment
makes that property load-bearing rather than incidental.

**2. It makes recovery-versus-escalation mechanically decidable.**
The 2026-09-05 decision separates recovery from escalation but leaves the
boundary to judgement. The taxonomy draws it: informational, mechanical and
attentional are recovery; only reasoning escalates. That decision is
strengthened, not amended.

**3. The four attentional detectors are the risk accumulator** consumed by
Amendment 2 — and the two roles do not conflict. An attentional signal never
*triggers* escalation on its own; it contributes to accumulated risk, which
*modulates the threshold* for failures that are already escalation-eligible.
Concretely: a looping step is rebuilt, not escalated; but a step that accumulated
attentional risk and then failed a test assertion escalates sooner than one that
failed the same assertion cleanly. Accumulated risk can bring escalation forward,
never defer it, and never originate it.

## Diagnostic vector

The detectors emit a non-negative vector `u(t)`, recorded per step by telemetry
from phase 1 onward, regardless of whether Amendment 2's fitted model exists yet:

    u(t) = [
      repetition_count_delta,      # identical (tool, args) recurrences
      reread_count_delta,          # reads with unchanged freshness token
      no_progress_run_length,      # consecutive non-mutating calls
      context_fraction_consumed,   # budget used / budget total
      edit_apply_failures,         # anchor ladder exhaustions
      informational_failures,      # command / module / file not found
      lsp_diagnostic_delta,        # new diagnostics introduced
      verify_rung_severity,        # ordinal, per §18's taxonomy
    ]

## Concrete changes

- **§14** — new subsection carrying the table above and the `u(t)` definition.
- **§04** — two new rows in the stop-conditions table:
  - *Repetition or no-progress threshold reached* → rebuild attempt context from
    the step record; on a second occurrence, stop and ask.
  - *Edit application failed twice consecutively* → forced re-read of the anchor
    region; on a third, stop and ask.
- **§05** — the PATH guard registers at the existing `Guards` seam. Because
  guards may only deny or abstain, it can tighten but never loosen the system.

## Invented parameters

`N` for repetition and no-progress is set to **3**. The papers establish these
classes are dominant but none publishes a threshold. Marked in §24 as an
ablation parameter, the same way §18's rung thresholds already are.

---

# Amendment 2 — The escalation trigger as a fitted model

**Lands in:** §17/§18 (Verification, escalation & cross-review).
**Supersedes:** the fixed-threshold heuristic, but only from phase 6 onward.

## Where the training data comes from

§24's phase-0 experiment already runs a frozen task set against cheap-raw,
cheap-in-harness, mid, and strong. That **is** TACIT's supervision structure —
paired Cheap/Strong outcomes per task:

| Pair | Meaning | Likelihood contribution |
|---|---|---|
| Cheap fails, Strong succeeds | The rescue case | Interval-censored; needs a handoff annotation |
| Both succeed | Cheap needed no help | Right-censored |
| Strong fails (either case) | Beyond both tiers | Cure component |

The only missing input is an annotation on the first row: an offline teacher
reads the failed cheap trajectory beside the successful strong one and marks a
coarse window in which handoff would have helped and recovery was still
possible. TACIT used a frontier model offline for precisely this. The rollouts
are produced by phase 0 regardless, so this is one annotation pass rather than a
data-collection programme.

Feasibility is established: TACIT's real-agent fits used **100–1000 training
tasks** (ALFWorld 100/40/134, DABench 140/50/67, scale-up 1000/300/274), not the
8,000 of their simulation.

## The model

Evaluated at each step boundary. Hand off when `q(t) >= alpha`.

    q(t) = pi(x) * F(R(t) | x)

| Term | Is | Fed by |
|---|---|---|
| `R(t)` | Cumulative risk, monotone non-decreasing | `w . u(t)` summed over steps, `w` on the simplex, learned |
| `pi(x)` | Probability the strong tier resolves this step **at all** | Task features `x`, below |
| `F(.)` | Conditional probability the threshold has been crossed | Log-normal on the risk scale |
| `alpha` | Operating point | Selected on dev data under the cost ceiling, then frozen |

Task feature vector:

    x = [
      files_touched_count,      # degradation is sharp past 3 files
      language,                 # Go/Python and JS/TS differ measurably
      step_type,                # edit / refactor / test-write / config
      spec_completeness_score,  # from Amendment 3
      prior_lesson_flags,       # from Amendment 6
      change_size_estimate,
    ]

## What the fitted model does that the heuristic cannot

**`pi` predicts escalation precision — a metric §24 already tracks.** Defined
there as "share of escalations that actually resolved the step". A fitted `pi`
says *do not escalate at all* when the strong tier will not fix it either; that
step goes to the human immediately. v1 reaches the same conclusion only after
spending two escalations to discover it. This converts a count-based ceiling
into a predictive one.

**`alpha` makes the cost ceiling a policy input rather than only a stopping
rule.** In v1 the cost ceiling degrades roles when hit. With `alpha` selected
under budget, cost shapes *when escalation fires*, not only when it stops.

## Cold start, and why this is safe to commit to now

| Phase | Trigger in force |
|---|---|
| 1–5 | Amendment 1's taxonomy plus fixed thresholds. Telemetry records `u(t)` and `x` per step regardless |
| 6 | Paired rollouts plus teacher annotation → fit → `alpha` selected on dev → frozen |
| after | Fitted threshold supersedes the heuristic; the taxonomy underneath is unchanged |

No rework, and no risk of shipping an unfitted model. The ablation table gains a
row — *fitted trigger off (heuristic only) costs N points* — which also answers
whether the fitting was worth doing.

## TACIT's permanence result: what is taken and what is rejected

**Rejected — the permanent one-way handoff.** TACIT's result is that permanent
handoff beats *step-local deferral*, but their Step Deferral baseline is a
one-step loan that returns to cheap immediately. Varuna escalates until the step
**verifies**, which is a different and stronger boundary. The transferable
lesson is the timing model, not the permanence.

**Taken, behind a flag — a task-level accumulator.** If several steps in a task
have escalated, the cheap tier is mismatched to this task and starting each
subsequent step cheap is a tax. This opposes the cost thesis directly, so it
ships off by default as an ablation row rather than as behaviour.

## Two risks

**Label-noise asymmetry.** TACIT's robustness study: teacher-interval noise
barely moves the estimate (held-out RMSE 0.0075 → 0.0077 at 20% corruption), but
**Strong-outcome label flips hurt** (0.0075 → 0.0208). Outcome labels must
therefore be verified against real state, never self-reported, and must use
`accepted` rather than `verified` (Amendment 4) — a wrong-but-passing patch is a
corrupted label that biases the whole fit.

**Contamination split.** Fitting `alpha` on a set overlapping the benchmark and
then reporting benchmark results would invalidate the headline claim. Explicit
rule: **fit on the frozen regression set, select `alpha` on a held-out dev
split, report on benchmark test — no task appearing in two of the three.**

---

# Amendment 3 — Mechanism 1's machinery: spec elaboration

**Lands in:** §04 (planning phase output), §10 (docs system).

## The evidence, and its honest limit

SWE-Bench Pro held model *and* scaffold fixed and varied only specification
quality: GPT-5 **25.9% → 8.40%**, Claude Opus 4.1 **22.7% → 8.20%**. A threefold
swing from adding requirements and interface alone. Their augmentation had three
parts — a self-contained problem statement, verifiable requirements, and an
interface specification whose stated purpose is to prevent a specific false
negative: *a valid solution that uses different names than the hidden test
expects*.

**The limit:** their requirements were grounded in the hidden tests by humans who
could read them. Varuna cannot. So Varuna captures the share of that gain that
comes from making implicit constraints explicit, not the share from oracle
access. The *interface* half, however, is fully derivable from the repository —
existing conventions, call sites, caller expectations — and the code graph is
exactly that machinery.

## Where it sits

§04's phase machine already runs `planning → awaiting-approval → executing`.
Elaboration is a **planning-phase output alongside `plan.md`**, not a new phase.
One cheap-tier call with the code graph in context.

## What it produces

A `TaskSpec` written into the step record, so it crosses tiers and reaches
cross-review with no extra plumbing:

| Part | Contents |
|---|---|
| `goal` | Restated self-contained; no reference to the issue thread |
| `criteria[]` | Verifiable assertions, each tagged `derivable` (from repo or tests) or `assumed` (from issue text) |
| `interface[]` | For every new or changed public symbol: path, signature, and the existing convention it follows — sourced by graph query |

## Three guards against documented failure modes

| Guard | Failure prevented |
|---|---|
| Inline patches in issue text are recorded as **hypotheses**, never as criteria | Issue authors post preliminary patches that differ from the final fix; and benchmark solution leakage in issue text |
| **Sibling-case sweep** — graph query for structurally similar call sites; unmentioned siblings surface as an explicit open question | The issue names one case, the developer fixed all similar ones |
| Load-bearing `assumed` criteria route to the existing `ask` tool rather than being guessed | §01's own observation that weak models guess when under-specified |

## Two secondary benefits

**The completeness score** — the share of criteria that are `derivable` *and*
interface-bound — is the feature that feeds `pi` in Amendment 2. A low score is
precisely the under-specification the ablation shows predicts failure, so the
escalation model gains a predictive input rather than only trajectory signals.

**The human reviews criteria, not diffs.** The phase gate already blocks source
writes before approval; elaboration output becomes part of what is approved.
Reviewing success criteria before the work is cheaper and more effective than
reviewing a diff afterwards, and it is the highest-leverage human intervention
point in the loop.

## Ablation row

Elaboration off → criteria come from raw issue text only. This is the closest
available replication of SWE-Bench Pro's ablation, and it is the row that
finally tests mechanism 1.

---

# Amendment 4 — `verified` versus `accepted`

**Lands in:** §23/§24 (Evaluation harness), §18 (cross-review finding schema).

## Why one outcome is not enough

AutoCodeRover hand-verified its test-passing patches: **65.4% were correct**
(51 of 78). The ablation table is the stated deliverable, and computed on
tests-green alone it carries roughly 35% noise **in both columns**. That does
not merely add variance — it can **invert an ablation's sign**, because
verification-heavy mechanisms are exactly the ones that disproportionately
produce plausible-but-wrong patches.

| Outcome | Definition |
|---|---|
| `verified` | Verify ladder passed through rung 6 or 7 |
| `accepted` | `verified`, **and** cross-review returned no P0/P1, **and** not human-rejected where a human is present |

**§24 reports both, always.** The gap `verified − accepted` is the
plausible-but-unaccepted rate, which **upper-bounds** the overfitting rate —
cross-review may also reject for reasons other than incorrectness. It remains a
number nobody else publishes, obtained from machinery already in the plan.

## Deriving `accepted` without a human

Cross-review already exists and already receives the right inputs: the diff, the
success criteria and the verify output, but **not** the editor's reasoning
transcript. What it gains here is a **typed finding schema**, replacing free
prose:

- `no_or_incorrect_verification` — completion claimed without a substantive check
- `weak_verification` — checks that do not cover task-critical properties, including data fabricated rather than derived from the specified source
- `premature_termination` — declared complete before explicit objectives were met
- `disobey_specification` — contradicts an explicit directive in the `TaskSpec`
- `reasoning_action_mismatch` — stated claims contradicted by the artifacts

Typed findings are comparable across runs and ablations. Prose findings are not.

On benchmarks with hidden tests, `accepted` is reported as cross-review-clean,
and the board's own number is reported separately and never conflated.

## Closing the loop with Amendment 2

`accepted`, not `verified`, is the label used to fit the escalation model,
because outcome-label flips are the corruption that measurably hurts the fit.

## One nuance to preserve

All but two of AutoCodeRover's incorrect patches still **modified the correct
methods**. A wrong patch is still a correct localisation, which matters for what
the lessons log (Amendment 6) records: localisation and correction are separate
fields, and a failed correction should not discard a good localisation.

---

# Amendment 5 — Tool surface constraints

**Lands in:** §05 (Tool surface).

| Constraint | Evidence | Mechanism |
|---|---|---|
| **Search never paginates** | Iterative search 12.0% — *worse than no search at all* (15.7%); summarised search 18.0% | Cap at 50 results; return a structural summary (file, symbol, count). Over cap → no results plus a directive to narrow the query. Applies to `grep`, `glob`, `ast_grep` and graph queries |
| **Read window defaults to 100 lines** | 30 lines → 14.3%, 100 → **18.0%**, whole file → 12.7% | Explicit "(N lines above / N below)" framing so the model knows what it has not seen |
| **Signature before body** | $0.43 per task against $2.51, at comparable resolve rate | Search returns class and symbol signatures; bodies are fetched on request. Extends `repo_map`'s existing signature-level discipline to the search tools |
| **PATH guard** | 24.1% of all command failures | Registers at the existing deny-or-abstain guard seam (Amendment 1) |

The pagination result is counterintuitive enough to state explicitly in the plan:
a paginated interface is **worse than no search** because agents exhaustively
walk it, which is the endless-file-reading failure arriving by another route.

**Telemetry addition.** Command-failure rate varies 9.2%–26.7% across models, so
it is a backend-discriminating signal. Logged per backend rather than in
aggregate, and available to routing.

---

# Amendment 6 — Mechanism 6's machinery: structural memory

**Lands in:** §05 (`lessons` tool), §08 (compaction), §11 (cross-session memory),
§12 (session store), §22 (packaging).

## Design source

MemPalace (MIT, `github.com/mempalace/mempalace`) is the design source. Its
schema ideas are adopted; its embedding stack is not.

## Why the embeddings are dropped

Semantic retrieval answers prose-similarity queries — "why did we switch to
GraphQL" — which is the workload its 96.6% R@5 is measured on. The lessons log's
query is not that. It is: *"I am about to edit file X, doing operation Y — what
applies?"* That key is structural, and Varuna already computes every component
of it:

| Key component | Already available from |
|---|---|
| File and symbol identity | The code graph (§11), built in and always on |
| Failure class | Amendment 1's taxonomy |
| Verify rung | §18's existing routing table |
| Step type | Amendment 3's `TaskSpec` |

So retrieval is an indexed SQLite lookup on keys the harness already holds. That
is not merely cheaper — it is **better** for this use case: deterministic, exact,
and free of false-positive lessons leaking into context. Semantic matching would
introduce probabilistic retrieval into the one subsystem whose value depends on
being trustworthy.

**Dropped:** the embedding model (~300 MB), ChromaDB, and the vector-backend
layer — against a §22 that tracks cold-start as a metric.

## What is adopted — all schema, all free

| Idea | Why it earns its place |
|---|---|
| **Scoped containers** (Wing/Room/Drawer → workspace / class / evidence) | Scoped lookup beats flat-corpus search; matches existing per-workspace `.varuna/` scoping |
| **Validity windows with `invalidate` and `timeline`** | Pure SQL, and it directly implements the project's own rule: when a stored fact disagrees with the current code, the code wins |
| **Verbatim evidence, separately indexed** | Store the rejected diff and verify output as-is; index the keys. Auditable without paraphrase drift |
| **Idempotent, resume-safe writes** | Matches §12's durable-log discipline |
| **Pre-compaction hook** | Turns §08's compaction from lossy to recoverable |

## Storage

Rides on the SQLite store that already exists (§12, stdlib, one file per
project). Structural lookup on indexed keys; **FTS5** for text search where a
lesson's prose matters.

FTS5 is a compile-time SQLite option — present in official CPython builds for
Windows and macOS, but not guaranteed on every distribution-built Python. It
degrades to a `LIKE` scan when absent: detected at init, reported, never a silent
false path. This is the same shape as degrading LSP to a tree-sitter symbol index.

**Net new dependencies in the default install: zero. Net new disk: zero.** The
optional `[memory]` extra described below is the only path that adds either.

## Lesson record

    lesson = {
      workspace_id,        # Wing
      class,               # Room: failure class from Amendment 1
      trigger,             # keyed: (file, symbol, failure_class, verify_rung, step_type)
      localisation,        # which methods were correct to touch (see Amendment 4)
      correction,          # what resolved it
      evidence,            # verbatim: rejected diff, verify output
      valid_from,
      valid_until,         # NULL while live; set by invalidate
    }

## The compaction win

§08's compaction currently **discards**. A pre-compaction write turns that into
**offload** — evicted context becomes retrievable rather than lost. This is the
context-compaction-plus-state-offloading pattern from the harness survey.

## The invariant

Load-bearing, and it applies to whichever implementation sits behind the protocol:

> **Memory is a retrieval surface, never a context source.** Nothing enters a
> model call by virtue of being stored. It enters only through §04's input
> assembly, as a retrieved item carrying provenance and a validity window — the
> same path a lessons entry already takes. Verbatim evidence is archived for
> recall, never replayed into context.

Without this line, someone implements transcript-stuffing and breaks the
step-record decision. With it, both hold: transcripts are disposable as **loop
context** and durable as **archive**. The evidence supports the boundary — a
last-5-observations context window scores 18.0% against 15.0% for full history,
and structured summaries beat raw trajectories as comparison substrate.

## The protocol

Varuna depends on its own `MemoryStore` protocol — the same precedent as GitHub
behind a `forge` interface. The default implementation is the SQLite one above.

    class MemoryStore(Protocol):
        def put(self, lesson: Lesson) -> LessonId: ...
        def query(self, *, workspace, keys, limit) -> list[Lesson]: ...
        def invalidate(self, lesson_id: LessonId, at: datetime) -> None: ...
        def timeline(self, *, workspace, since, until) -> list[Lesson]: ...
        def offload(self, items: list[ContextItem]) -> None: ...

MemPalace then becomes an **optional extra** (`varuna-agent[memory]`) for anyone
wanting semantic episodic recall on top: off by default, never on the loop's
critical path, plugging in behind the protocol rather than through it. Same shape
as Context7 — an extra that proved itself and was promoted — so if the ablation
later shows semantic recall earns its 300 MB, promotion is a config change rather
than a rewrite.

## Boundary against the code graph

The code graph answers **structural** questions: what calls this, where is it
defined. Memory answers **episodic** ones: what was tried before, why was this
decided. Graph query still comes first, per the existing §11 rule.

## Ablation row

Memory off → the lessons log falls back to flat append with no keyed retrieval.
This is the row that finally tests mechanism 6.

---

# Amendment 7 — Methodology and evidence

**Lands in:** §01 (the bet), §23/§24 (Evaluation harness).

| Item | Rationale |
|---|---|
| **Harness change contracts** | Every harness change names: component modified, failure mode targeted, predicted delta, invariant preserved, falsifying evaluation, rollback path. Without this, ablation deltas are not attributable — and attribution is the deliverable |
| **Canary string** in the frozen task set | Standard decontamination practice; cheap |
| **Leakage audit** before freezing | Benchmark issue text has been found to contain the fix. §24 already argues the task set must be fixed before there is incentive to tune it; leakage is the same argument applied to the tasks themselves |
| **Adversarial exploit pass** | An agent explicitly attempting to cheat the tests has been shown to find real exploits. Run one against Varuna's own frozen set and verifier — "test the world, not the self-report", turned on the eval harness |
| **Outcome-split step distribution** | Successful runs: median $1.21 and 12 steps. Unsuccessful: $2.52 and 21 steps. "Succeed quickly, fail slowly" is cheap to measure and diagnostic |
| **Attribution honesty** | Best published step-level failure attribution is 14–53%. The lessons log and escalation precision both depend on attribution, so prefer deterministic attribution (which rung, which file, which command) over model-judged |
| **Metrics that do not work** | Turn count against success: r = −0.084 (p = 0.733). Output tokens: r = −0.170. Neither predicts success. Recorded so that step budget is treated as a safety rail, not a quality dial |
| **Rename fix** | §01 contains "Varunaes", a botched find-replace from "Harnesses" |

## Confronting the counter-evidence in §01

Terminal-Bench concludes that **model selection is usually more important than
agent scaffold**. This is the sharpest challenge to the thesis in the entire
evidence base, and a reader will find it.

The same paper reports Gemini-2.5-Pro gaining 17% from one scaffold over another,
and §01 already claims 15–20+ point harness swings — the same order of magnitude.
So the honest framing, to be written into §01: that finding supplies a **prior
that model tier dominates**, and Varuna's ablation table is the instrument built
to measure how much scaffolding recovers against it. Stating it makes the thesis
falsifiable in the way §01 already says it wants to be.

---

# Deliberately rejected

**Full RTV / PDR test-time compute scaling.** Recursive Tournament Voting with
N=16 rollouts across two Parallel-Distill-Refine iterations yields +6.7 to
+12.3 points. Real, but it is **compute** scaling rather than scaffolding, and
folding it into the default loop would contaminate the model-held-fixed gradient
exactly as agent backends would. It is retained as an explicitly separate
benchmark mode, reported apart, never mixed into the gradient.

One cheap component is taken: refined rollouts used roughly **50% fewer steps**,
which argues for feeding the step record into same-tier retries and not only into
escalations. §04 already does this, so it is recorded as corroboration rather
than as a change.

---

# Change inventory

## `varuna-build-plan.html` v1 → v2

| Section | Change | Amendment |
|---|---|---|
| §01 The bet | Ground the seven mechanisms in evidence; confront the model-versus-scaffold prior; fix "Varunaes" | 7 |
| §04 The query loop | Two stop-condition rows; elaboration as a planning-phase output | 1, 3 |
| §05 Tool surface | Search cap, read window, signature-first; PATH guard at the guard seam; `lessons` re-specified against `MemoryStore` | 1, 5, 6 |
| §08 Routing & context economics | Compaction offloads rather than discards | 6 |
| §10 Context & docs system | `TaskSpec` in the docs system; memory's boundary against the docs system | 3, 6 |
| §11 Repo intelligence | Cross-session repository memory gains machinery; graph-versus-episodic boundary rule | 6 |
| §12 Session, state & recovery | Memory tables in the existing per-project SQLite; FTS5 with `LIKE` degradation | 6 |
| §14 Errors & recovery | **New subsection** — the deterministic failure taxonomy | 1 |
| §17/§18 Verification & escalation | Risk score as fitted input; `pi`-based pre-escalation abort; typed cross-review findings | 2, 4 |
| §22 Packaging | `[memory]` extra documented as optional, off by default | 6 |
| §23/§24 Evaluation harness | `verified`/`accepted` split; new metrics; change contracts, canary, leakage audit, adversarial pass; contamination split rule | 2, 4, 7 |
| Footer | v1 → v2 | — |

## `decisions.md` — six new entries

1. The deterministic failure taxonomy; attentional failures route to context rebuild, never escalation
2. The escalation trigger becomes a fitted model at phase 6; the heuristic is its cold start
3. Spec elaboration is mechanism 1's machinery, and a planning-phase output
4. `verified` and `accepted` are separate outcomes; the ablation table uses `accepted`
5. Tool-surface constraints are set from measured ablations, not from taste
6. Memory is keyed structurally, not semantically; it is a retrieval surface, never a context source

## `THIRD_PARTY.md`

MemPalace (MIT) credited as design source for the memory schema, noted as an
optional extra rather than a bundled dependency.

---

# Ablation rows added

The ablation table is the stated deliverable. This design adds five rows, two of
which test mechanisms that previously had nothing to ablate:

| Row | Tests |
|---|---|
| Spec elaboration off | **Mechanism 1** — previously untestable |
| Memory off (flat append) | **Mechanism 6** — previously untestable |
| Fitted escalation trigger off (heuristic only) | Whether Amendment 2's fitting was worth doing |
| Failure taxonomy off (count-based escalation) | Amendment 1 |
| Task-level accumulator on | Whether TACIT's permanence result transfers at all |

---

# Parameters that are invented, not measured

Listed so they are tuned against data rather than defended by argument:

| Parameter | Initial value | Source |
|---|---|---|
| Repetition threshold `N` | 3 | Invented; failure class is evidenced, threshold is not |
| No-progress run length | 3 | Invented |
| Edit-failure cap before forced re-read | 2 | Derived from the 90.5% → 57.2% recovery decay |
| Search result cap | 50 | Taken from AutoCodeRover |
| Read window | 100 lines | Measured optimum among {30, 100, whole file} |
| `alpha` | Unset until phase 6 | Selected on dev data under the cost ceiling |

---

# Open questions

- **Teacher model for the annotation pass.** Amendment 2 needs an offline
  annotator for the cheap-fails/strong-succeeds cases. Which backend, and whether
  its cost belongs in the eval budget or the build budget, is unresolved.
- **`accepted` on hidden-test benchmarks.** Cross-review-clean is the proxy.
  Whether that proxy is good enough to publish alongside a board number, or
  whether it should only be reported internally, needs a decision before phase 6.
- **FTS5 availability in the packaged `.exe`.** PyInstaller bundles the CPython
  SQLite build, so this should hold, but it is unverified and the degradation path
  must be tested rather than assumed.
