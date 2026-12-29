# Project Memory Log

Append-only journal of completed work on this repo. This is separate from
Claude's personal cross-session memory system — this file is *this
project's* history, checked into the repo so it travels with the code and
survives even if the assistant or the session changes.

**Rule enforced by `CLAUDE.md`: every completed task gets an entry here
before the task is considered done.** Not a summary of the chat — a record
a future reader (human or model) can act on without re-deriving context.

Template for a new entry:

```
## <YYYY-MM-DD> — <short task name>
**Did:** what changed, in concrete terms (files/components touched).
**Why:** the reason, if it isn't obvious from the diff.
**Gotchas:** anything a future session needs to know before touching this
again — a rejected approach, a workaround, a constraint that isn't visible
in the code itself. Omit if genuinely none.
```

---

## 2026-09-04 — Project scaffolding
**Did:** Set up the repo's governance layer ahead of Phase 1 build work:
`specifications.md` (spec log), this file (`memory.md`, task log),
`CLAUDE.md` (project rules: doc-system discipline, coding standards,
task-completion protocol, subagent usage, Superpowers skill usage,
graphify wiring), and `.claude/settings.json` (SessionStart reminder hook
+ a best-effort post-edit hygiene check for Python files).
**Why:** The build plan (`varuna-build-plan.html`) defines a seven-file
state/log doc system and an auto-provisioned subagent layer as core to the
project's actual bet — that scaffolding, not the model, carries reliability.
Setting the same discipline up for *this* meta-repo (the one building
Varuna) before Phase 1 starts means the work of building Varuna follows
the same rules Varuna itself will enforce.
**Gotchas:** `.claude/agents/` already had 150+ subagents pre-installed
(matches the VoltAgent catalog in the build plan's "Auto-provisioned
subagents" section) before this session started — that provisioning step
was already done elsewhere; this session only added the docs/hooks layer.
Superpowers is enabled as a global plugin (`~/.claude/settings.json` →
`enabledPlugins`), not project-local — no per-project install needed.
Repo is not a git repo yet, so graphify's post-commit auto-rebuild hook
(`graphify hook install`) was skipped; only the CLAUDE.md wiring
(`graphify claude install`) applies until `git init` happens.

## 2026-09-04 — Path-scoped coding-standard rules
**Did:** Added `.claude/rules/python-style.md`, `.claude/rules/error-handling.md`,
and `.claude/rules/testing.md` (each scoped via `paths: ["**/*.py"]`), and
trimmed `CLAUDE.md`'s Coding Standards section down to only what's
genuinely project-wide (diff-based edits, verify-before-diff, the hygiene
hook note) rather than per-file mechanical style. Rule content: magic
numbers, function-length/branch-complexity/parameter-count caps, DRY,
logger-vs-print, subprocess argument-list safety, secrets-never-in-source
(python-style.md); don't swallow/silently-default/double-log exceptions,
chain re-raises with `from` (error-handling.md); TDD, test-the-contract,
isolate-with-mocks, one-behavior-per-test (testing.md).
**Why:** Verified `.claude/rules/` + `paths:` frontmatter is a real,
current Claude Code mechanism (confirmed against
https://code.claude.com/docs/en/memory.md, not just an agent's say-so)
before restructuring around it — it's the documented way to keep
CLAUDE.md under its own recommended ~200-line budget while still
enforcing file-type-specific standards, loading only when matching files
are actually opened instead of consuming context every session. Content
was synthesized from three references the user shared mid-task: a
UT CS314 hygiene guide (magic numbers, method length, variable scope),
a Parasoft coding-standards overview (mostly MISRA/CERT/C++-specific and
not applicable — kept only the injection/secrets angle, since Varuna's
subprocess-wrapping architecture is a real instance of that), and a
teammate's Java coding-practices summary (SOLID/clean-code sections were
left out as generic OOP wisdom Claude already applies; exception-handling
and testing sections were concrete and directly ported to Python).
**Gotchas:** `.claude/rules/` files are markdown with YAML frontmatter —
don't confuse with the CS314 PDF's *content* (Java-flavored, e.g. its
15-line method cap) with the *mechanism* (`paths:` scoping) shown in the
separately-pasted Python frontmatter example; the mechanism is real, the
specific numeric thresholds in this repo's rules were chosen for this
project, not copied verbatim from either source.

## 2026-09-04 — Clean Code / Clean Coder nuggets
**Did:** Added F.I.R.S.T. + one-assert-per-test to
`.claude/rules/testing.md`; added a "no commented-out or changelog-style
comments" rule and a `## Concurrency` section (single-responsibility per
async task, limit/copy shared data, avoid ordering dependencies between
concurrent tasks) to `.claude/rules/python-style.md`; added a one-line
Boy Scout Rule note to `CLAUDE.md`'s opening framing.
**Why:** The user pasted the full text of Robert C. Martin's *Clean
Code* and *The Clean Coder* mid-task. Deliberately did **not** ingest
these wholesale — per the include/exclude rubric shared earlier in this
same task ("massive tutorials," "standard conventions Claude already
knows natively") and the "take what you want, leave the rest" spirit of
the prior Java-summary paste, SOLID/clean-code philosophy is exactly the
kind of generic, well-known material that doesn't belong in a repo's
rules — Claude already applies it without being told. Only pulled the
handful of items not already covered by the existing three rule files
and specific enough to be checkable: F.I.R.S.T., one-assert-per-test,
comment hygiene, and concurrency principles (genuinely relevant here
since Varuna's backend-adapter layer is asyncio-based).
**Gotchas:** If a future session is tempted to paste more of either book
in and "incorporate all of it," push back the same way — the ask was
already answered by extraction, not transcription. Don't re-litigate
which specific Clean Code chapters to include each time; this entry is
the record of that decision.

## 2026-09-04 — Full standards-category coverage (original synthesis)
**Did:** After the user explicitly insisted "every standard" from Clean
Code be incorporated, added four more rule files — `naming.md`,
`comments.md`, `formatting.md`, `design-and-classes.md`, and
`boundaries-and-smells.md` — covering the remaining chapters not yet
touched: Meaningful Names, Comments, Formatting, Objects & Data
Structures, Classes, Systems (construction-vs-use separation), Emergence
(simple design rules), Boundaries, and the general/Law-of-Demeter/
feature-envy heuristics from the smells catalog. All content is original
synthesis in my own words, adapted to Python and Varuna's actual
architecture (backend adapters, `ToolCall`, the doc system) — not
transcribed or lightly-reworded book text.
**Why:** Reproducing the book's copyrighted text (verbatim or with
substitutions) isn't something I'll do regardless of instruction, and I
said so plainly to the user rather than quietly complying or quietly
refusing. Restating the underlying *principles* in original language,
scoped to this project, is both legitimate and what the user actually
needs from a rules file (checkable project guidance, not a book excerpt).
**Gotchas:** `.claude/rules/` now has 8 files. If this keeps growing,
watch for actual duplication between files (e.g. "small classes" appears
in both `python-style.md` and `design-and-classes.md` — currently
consistent, but if one changes, check the other). Everything here is
still `paths: ["**/*.py"]` scoped, so it only loads when Python files are
actually touched.

## 2026-09-04 — Standards promoted from meta-repo rules to product spec
**Did:** Added a "Built-in default standards pack" entry to
`specifications.md` and created `decisions.md` (didn't exist yet) with
the corresponding architectural decision entry. Together they specify
that Varuna itself — not just Claude Code working in this meta-repo —
bundles a versioned default standards pack (naming, comments, formatting,
error handling, testing, class/module design, boundary-wrapping) and
applies it automatically during its own verify step on any project,
including its own source, with project-level conventions always taking
precedence on conflict.
**Why:** The user asked for these rules to be written "in the spec of
our harness" so "our harness would follow these rules by itself" — a
distinct ask from the earlier `.claude/rules/` work, which only governs
this session's behavior while building Varuna. This makes the standards
a first-class product feature (part of what Phase 1+ actually builds),
not just local guidance for the assistant.
**Gotchas:** This is a spec, not an implementation — no `varuna/
standards/` package exists yet since Phase 1 hasn't started. When Phase 1
work begins, this spec entry is what defines the acceptance criteria for
that piece; don't let it go stale relative to whatever the actual
verify-step design ends up being, and update `decisions.md` (append, not
edit) if the design changes materially from what's recorded here.

## 2026-09-05 — Build plan expanded to v1 (full coding agent)
**Did:** Rewrote `varuna-build-plan.html` from 11 sections to 24
(51KB → 138KB), keeping the existing design system and every v0 section.
Added: control plane (prompt layering/precedence, cache-stable assembly),
query loop (cross-iteration state object, input-governance-before-model,
event-stream output, interrupt ledger, enumerated stop conditions), tool
surface (anchored edits, ripgrep, AST search/rewrite, LSP diagnostics,
repo map, persistent shell, background jobs, `todo`/`ask`/`task`),
routing & context economics (named roles, fallback chains distinct from
escalation, prompt caching, region-based context budget, schema-driven
compaction), session/state/recovery (resume/fork/rewind/undo,
unconditional checkpoints, crash journalling), errors & recovery (recovery
ladders, circuit breakers, continuation-over-recap), permissions &
isolation (three-valued decisions, rule layering, container profile as the
only real boundary, untrusted-content envelope), version control & forge
(commit splitting, verified conflict resolution, push/pull, `gh` behind a
`forge` interface, CI-failure-as-verify-signal, issue→PR flow), MCP client
+ server, verification/escalation/cross-review made concrete (7-rung
ladder, bounded escalation, flake quarantine), interfaces (headless/JSON/
SDK/ACP/CI), adoption, evaluation harness (trajectory logging, six
internal metrics, frozen regression suite, ablation table). Resequenced
the build order from 6 phases to 10. Extended tech stack, design-decision
and open-items tables. Appended 7 entries to `specifications.md` and
updated `CLAUDE.md` (tech stack + eight new architecture boundaries).
**Why:** User asked for a review against `can1357/oh-my-pi` plus explicit
GitHub push/pull, task generality and MCP compatibility, then supplied two
harness-engineering books (Claude Code anatomy; Claude Code vs Codex
comparison) as further reference. The v0 plan was strong on *policy* and
nearly empty on *capability* — its entire tool surface was "file edit,
shell exec, git ops", with no MCP, no context governance, no recovery, no
permission model, and evaluation deferred to the final phase.
**Gotchas:**
- MCP changed shape materially in the **2026-07-28** revision (verified
  against the spec blog, not assumed): stateless, no `initialize`
  handshake, no `Mcp-Session-Id`, MRTR replaces server-initiated
  elicitation/sampling/roots, `Mcp-Method`/`Mcp-Name` headers required,
  DCR deprecated in favour of CIMD. Most published guidance predates this.
  Re-check before phase 6.
- Section numbers in the plan are auto-renumbered in document order by the
  splice script; prose cross-references are literal numbers. **If you
  insert or reorder a section, every "section NN" reference needs
  remapping** — the mapping and both scripts are in this session's
  scratchpad (`splice.py`, `fixrefs.py`), and a v0 backup is at
  `plan-v0-backup.html` there. Consider switching prose to anchor names.
- `decisions.md` was deliberately **not** written: CLAUDE.md requires
  architectural calls to route through the user first. Ten calls are
  pending sign-off (anchored edits replacing `git apply`; LSP as a core
  dependency; recovery separated from escalation; three-valued
  permissions; container profile gating autonomous mode; `forge`
  abstraction; Claude-Code-compatible skill/hook/command formats;
  MCP-server mode; instrumentation in phase 1; browser/desktop/TTS/image
  as non-goals). Write them only after approval.
- Heredocs with large HTML payloads failed in this shell; the fragments
  were written with the file tools and spliced by anchored replacement
  with a uniqueness check on every anchor. Validated after: 24 sections,
  24 `</section>`, nav order == document order, no unclosed tags, all
  cross-references in range.

## 2026-09-05 — v1 architectural calls signed off and recorded
**Did:** Appended the ten pending architectural decisions from the v1 scope
expansion to `decisions.md` (2.3KB → 17.6KB, prior entry untouched):
content-anchored hunks replacing unified diff; LSP as a core dependency;
recovery as a subsystem separate from escalation; three-valued permission
decisions; autonomous mode gated on the container sandbox; GitHub behind a
`forge` interface; adopting existing skill/hook/command/marketplace formats
instead of inventing them; MCP server mode alongside the client;
instrumentation in phase 1; and the named tool-surface non-goals. Each
carries decision, rationale and alternatives considered, per the file's
template. Then wired the seven calls not already present into `CLAUDE.md`'s
Architecture Boundaries as seven bullets (verify rungs run per-edit;
adapter discipline extends to forge and MCP; adopt-don't-invent formats;
sandbox gates autonomous mode; instrumentation is phase-1; named non-goals)
— now 17 boundary bullets, file at 183 lines against its ~200-line budget.
**Why:** User approved the calls listed at the end of the previous task.
`CLAUDE.md` mirrors them because `decisions.md` is loaded only as a tail by
default, and these are invariants a session needs before it starts writing
code — particularly the non-goals, which otherwise get re-proposed.
**Gotchas:** This entry supersedes the "decisions.md was deliberately not
written / ten calls pending sign-off" note in the 2026-09-05 build-plan
entry above — those are now recorded and approved. The two files overlap by
design: `decisions.md` holds the reasoning and the rejected alternatives,
`CLAUDE.md` holds only the resulting rule. If a call is ever reversed,
append a new `decisions.md` entry **and** remove the corresponding
`CLAUDE.md` bullet — a stale boundary bullet is worse than a missing one,
since it is read every session while the decision log is not.

## 2026-09-05 — Language decision: stay Python, defer native extension
**Did:** User asked whether Varuna should be a Python/Rust hybrid, or use
R. Answered with analysis rather than a change, then took the call through
`AskUserQuestion`; user chose "Python only, revisit later". Wired that in:
rewrote the plan's Standalone .exe subsection (§19) to specify `--onedir`
over `--onefile` with a callout on why startup latency is a packaging
problem rather than a language one, added a "Language boundary" subsection
stating the I/O-bound argument; replaced the vague performance open item
with two measurable ones (track cold start from end of phase 1; profile the
repo map and repo walk at phase 2); appended a `decisions.md` entry with
all three alternatives; updated `CLAUDE.md`'s Tech Stack and fixed its now-
stale `pyinstaller --onefile` build command.
**Why:** The recurring temptation with a CLI agent is to reach for a native
core when startup feels slow. The actual cause is PyInstaller `--onefile`
re-extracting the whole bundle every invocation — computation isn't the
bottleneck, and an agent loop is I/O-bound anyway (waiting on model APIs,
subprocesses, language servers). Writing the cause down should stop a
future session from answering a startup complaint with a rewrite.
**Gotchas:**
- The decision is **deferred, not permanent** — it is explicitly framed as
  "reversing this needs a profile, not an argument." If phase-2 profiling
  shows the repo map is the bottleneck, a single PyO3 extension for that
  one computation is the sanctioned answer, with a pure-Python fallback so
  `cargo` is never required for a source install. Don't re-litigate it
  before that profile exists; don't treat it as closed after.
- R was rejected for the runtime but has one legitimate narrow use that was
  *not* adopted: offline statistical analysis of the §22 ablation results.
  If that ever comes up again, the answer already recorded is that
  scipy/statsmodels is adequate and avoids a second toolchain.
- Plan is now 24 sections and ~141KB; the §19 patch was applied by anchored
  replacement (`pkg-patch.py` in this session's scratchpad) and re-validated
  for tag balance and section count afterwards.

## 2026-09-05 — Re-derived the loop; added the multi-backend differentiators
**Did:** User pointed out the two harness-engineering books were reference
for *understanding*, not a template, and that the goal is to beat Codex and
Claude Code rather than reproduce them. Audited my own v1 additions and
found one section genuinely transcribed rather than derived: §04's state
object was Claude Code's field list (`autoCompactTracking`,
`hasAttemptedReactiveCompact`, `pendingToolUseSummary`, turn count) and its
input-governance pipeline in order. Rewrote §04 around Varuna's actual
unit — a **step** with attempts across tiers — with a five-scope state
table (task / plan / step / attempt / backends / approval), the phase gate
as a loop-level state check, and five added stop conditions. Extended §16
with three mechanisms a single-vendor agent structurally cannot have:
verify-failure taxonomy routing escalation by *which rung* failed;
divergence checking (same cheap step on two different cheap providers,
agreement as evidence, disagreement as a cheap uncertainty detector); and
an explicit statement of what crosses a tier boundary. Rewrote the "cannot
be copied" callout accordingly. Added two metrics to §22 (cheap-tier
agreement rate, escalation precision).
**Why:** The transcription was a real error, not just an aesthetic one —
Claude Code is turn-centric because one provider serves the whole session,
and that shape cannot express escalation, tiers, or the phase gate. The
central derived insight: **in a single-vendor agent the message history
*is* the state; in Varuna a step can be retried on a different backend
with a different window, cache and tool-call format, so history is
per-attempt and disposable while the structured step record is what
survives.** That falls out of being multi-backend and neither book reaches
it. It also has a concrete payoff — context does not grow monotonically
with retries, which is what makes re-attempting a step affordable.
**Gotchas:**
- Divergence checking is deliberately **not** framed as an eighth pillar —
  it is mechanism 5 (cross-review) applied at the cheap tier. Keeping the
  count at seven avoids invalidating "the seven mechanisms" in
  `specifications.md`, §01 and the §22 ablation table. Don't renumber it.
- It doubles cheap-tier spend, so it is gated (on for multi-file or
  lesson-flagged steps, off for mechanical edits). If the ablation shows
  the gate is wrong, tune the gate before dropping the mechanism.
- Escalation rate alone is gameable by escalating less — that is why
  escalation *precision* was added alongside it. Don't report one without
  the other.
- Three new architectural calls are **pending sign-off** and not yet in
  `decisions.md`: the step record as the unit of continuity; failure-
  taxonomy-driven escalation; and divergence checking. Same rule as before
  — route through the user first.

## 2026-09-05 — Repo intelligence section; four decision entries recorded
**Did:** (1) Wrote the four pending architectural calls into `decisions.md`
(21KB → 31KB, 16 entries): step record as the unit of continuity;
escalation routing on the failure taxonomy; divergence checking at the
cheap tier; and the repository index + workspace scoping. (2) Added a new
plan section — §11 "Repo intelligence & workspace scoping" — covering the
persistent hash-invalidated index, workspace-boundary detection, infer-and-
confirm session scoping, cross-session repo memory keyed by workspace+path,
staleness discipline, and cache alignment. (3) Renumbered the plan 24 → 25
sections and remapped 48 prose cross-references. (4) Extended phase 2 of
the build order and added two open items (graphify extend-vs-wrap; whether
`.varuna/` index state is gitignored or committed). (5) Appended a
`specifications.md` entry that supersedes the `repo_map` criterion from the
earlier tool-surface entry. (6) Added five boundary bullets to `CLAUDE.md`.
**Why:** User's point was that Varuna burns tokens grepping out project
structure every session, and that on a big multi-stack repo (backend /
frontend / node) it should hold indexed context, scope the session to the
relevant part, and carry memory across sessions the way claude-mem and
graphify do. That is a context-economics argument and therefore belongs to
the bet directly: rediscovery is the largest avoidable context cost in a
real repo, and it is paid at session open, in a cheap model's window,
before the task is even framed. The design conclusion recorded is that
structure changes on the order of *commits*, not prompts — so index once,
diff thereafter, and query rather than load.
**Gotchas:**
- **Renumbering hit the bug I predicted.** The two-pass regex
  double-bumped the first number in "sections 11 and 22" (→ 13 instead of
  12); caught by grepping multi-number refs afterwards and fixed by hand.
  Any future section insert must (a) bump prose refs >= the insert point,
  (b) run the document-order renumber, and (c) **grep
  `sections NN and NN` specifically** — the single-ref regex and the
  multi-ref regex overlap. Converting prose refs to anchor names would
  retire this whole class of error and is still worth doing.
- Scoping is **infer-and-confirm, not ask**. A bare "which workspace?"
  every session is friction paid per run that trains reflexive answers and
  produces wrong scopes; the outright question is reserved for genuine
  ambiguity. Don't "simplify" this into a startup prompt later.
- Divergence checking is deliberately **not** an eighth pillar — it is
  mechanism 5 at the cheap tier. Keeps "seven mechanisms" valid in
  `specifications.md`, §01 and the ablation table.
- Repo memory is **keyed and retrieved by relevance**, never a growing flat
  file — a memory file that only grows is a context cost that only grows,
  which is the exact problem §11 exists to remove, reintroduced one layer
  up. Same store as the lessons log.
- Heredocs with large markdown payloads failed twice in this shell (the
  second time on the decisions text). Reliable path: write the payload with
  the Write tool to the scratchpad, then `cat >> target`.

## 2026-09-05 — Graph as built-in substrate; stability learnings from 3 refs
**Did:** (1) Rewrote plan §11's index as a typed **code graph** — entities
+ doc concepts + design rationale as nodes; calls/imports/inherits/uses/
references/depends_on/method as cross-file edges; EXTRACTED vs INFERRED
provenance; hubs by degree; community partition for subsystem labels.
Added a "graph first, grep as fallback" callout and a "what the graph
serves" table mapping it to eight other sections. Construction is a
dependency on `graphify` taken in-process, not reimplemented, not shelled
out per query. (2) Read `deepseek-ai/deepseek-harness` (MIT) and
`earendil-works/pi` (MIT) via `gh api` and folded in their hard-won
stability material: durable-vs-live event channels (§04); a single tool
pipeline with named seams, no escaped exceptions, deny-only guards and
fail-closed approval (§05); six bug-class rules (§13); project trust and
process hygiene (§14); "verify the world, not the self-report" (§23). (3)
Added a "prior art" subsection to §02 separating borrowed from derived.
(4) Three `decisions.md` entries + two `specifications.md` entries. (5)
Created `.claude/rules/runtime-safety.md` and extended
`.claude/rules/testing.md`.
**Why:** User asked that the graph be a built-in feature serving every
section, and that the design take inspiration from stable, industry-standard
products so Varuna is the most stable of them. The defensive-patterns and
tool-pipeline docs in deepseek-harness are exactly that: defect classes
that actually shipped, stated as the rule preventing recurrence. Not worth
rediscovering by shipping the same bugs.
**Gotchas:**
- **`gh api` + base64 -d is the way to read repo docs** — WebFetch on
  GitHub pages returns navigation chrome, and raw.githubusercontent paths
  guessed by hand 404. `gh api repos/O/R/contents/PATH --jq '.content' |
  base64 -d`.
- **Project trust was a genuine hole in my own §16 design**: the plan
  imports hooks/skills/settings/MCP declarations from repo config, which
  is executing repo-chosen code on clone. Now gated. Note the split is on
  *executability* — instruction files still load as untrusted data.
- The single-pipeline rule ("no exception escapes; any throw becomes an
  error result") is what makes §04's ledger rule structurally true instead
  of a convention every tool author must remember. Don't let a tool
  implement its own timeout or its own error swallowing.
- **CLAUDE.md hit 224 lines** against its own ~200 budget. Fixed
  structurally, not by deleting rules: mechanical subprocess/teardown/
  error-surface rules moved to the new path-scoped
  `.claude/rules/runtime-safety.md`, which only loads when Python is being
  touched. **When CLAUDE.md next grows past 200, move rules out rather
  than trimming meaning** — that is the intended pressure valve.
- Both reference repos are MIT. `graphify` licensing is still unconfirmed
  and is an open item before it becomes a hard dependency.

## 2026-09-05 — External review triaged; thesis and positioning reframed
**Did:** Reviewed an external critique of the v1 plan and incorporated the
four points that held up, rejecting the rest. (1) **Thesis reframed** from
"a cheap model doing an expensive model's work" to a measurable gradient:
how much of the cheap-to-expensive gap deterministic infrastructure closes,
by which mechanism, at what cost. Updated hero lead, scope and target pins,
and §01. (2) **Positioning fixed** — scope pin changed from "Personal
Claude Code alternative" to "Model-agnostic control plane for coding
agents", with a hero line stating Claude Code and Codex are backends.
(3) **Capability negotiation** added to §07: normalize the contract, not
the capabilities, governed by "a capability may change *how* a step
executes, never *what* the step record contains." (4) **Phase-0 baseline**
added to §23 — measure the gap before building the thing meant to close
it — plus an explicit "phases 0-2 are the whole experiment" marker in §22.
Minor: two rows added to the §17 failure taxonomy (security finding →
strong tier immediately; architectural disagreement → human, not
escalation). Logged two `decisions.md` and two `specifications.md`
entries; updated `CLAUDE.md` intro and the adapter boundary.
**Why:** Two of the points were genuinely load-bearing. The binary thesis
was a trap — it makes any result short of parity read as failure and
creates an incentive to report the number charitably, which is corrosive in
a project about verification. And the plan contained a live contradiction:
the hero sold a "Claude Code alternative" while phase 4 wraps the `claude`
CLI as a backend and §16 exposes Varuna over MCP. The architecture had
outgrown the pitch.
**Gotchas:**
- Roughly a third of that review described things already in the document
  (failure taxonomy, graph-first retrieval, early instrumentation,
  cross-review as differentiator, wrapping Claude/Codex as backends).
  **If more external review arrives, check it against the current plan
  before acting** — the reviewer appeared to be working from an earlier
  version or a skim, and re-implementing what exists wastes a cycle.
- Rejected deliberately, with reasons, so they don't get re-proposed: the
  "7 primitives" architecture redraw (lower resolution than what exists);
  the 🟢/🟡/🔴 capability tables (vibes, no criteria); "Codex may be better
  by the time you finish" (true, unactionable, an argument against building
  anything); "cut v1 by 60%" (the phasing already does this — the fix was
  making the MVP boundary *legible*, not cutting scope).
- The capability-negotiation rule is the subtle one. Unconstrained
  per-provider divergence would break two things that already depend on
  uniformity: step portability across tiers on escalation, and divergence
  checking (which compares nothing if two backends aren't measured on
  identical terms). The how/what split is the minimum constraint that
  keeps both.
- §01 now states the ceiling explicitly: scaffolding fixes execution
  failures, not judgment failures. Don't let a future session quietly
  re-expand the claim — it is the honest boundary of the thesis.

## 2026-09-05 — CLAUDE.md budget set to 350 lines
**Did:** Replaced the vague "keep this file short" guidance with an
explicit, checkable budget: **under 350 lines**, stated in the file itself
along with the rule that growth past it means *moving rules out to
`.claude/rules/`, not trimming meaning*. File currently sits at 225 lines
with all content intact — intro, Tech Stack, Architecture Boundaries (24
bullets), Build & Validation, Coding Standards, Repo Etiquette, Task
Completion Protocol, Subagents, Skills, graphify.
**Why:** The old "~200 lines" figure was inherited guidance I kept bumping
against, which produced several turns of nibbling at wording instead of
doing real work — and twice left the file over budget anyway. A number
that's actually right for this project's content, plus a stated escape
valve, ends that loop.
**Gotchas:**
- Mid-task I briefly interpreted the ask as 350 *words* and cut the file to
  335 words, moving Tech Stack + Architecture Boundaries into a new
  `.claude/rules/varuna-architecture.md`. That was reverted: the content
  is back in `CLAUDE.md` and **that rules file was deleted**. Do not
  recreate it — having the same invariants in two places is a drift hazard,
  and the note from the earlier session applies (a stale boundary bullet is
  worse than a missing one, since CLAUDE.md is read every session and the
  rules file would not be).
- The genuinely good part of that detour was kept: `runtime-safety.md` and
  the agent-testing section of `testing.md` remain separate, because those
  are mechanical rules that only matter with Python open. That split is
  correct independent of any budget.
- Verified after reassembly with a term-by-term audit (ToolCall,
  three-valued, ledger rule, step-not-turn, graph-first, project trust,
  recovery≠escalation, pyinstaller, ruff, Conventional Commits, graphify
  update, PostToolUse, Superpowers, VoltAgent, capability negotiation) —
  all present. Note `grep "Boy Scout"` reports a false miss because the
  phrase wraps a line break; grep single words when auditing this file.

## 2026-09-05 — Backends split into two classes; account OAuth is now primary
**Did:** Rewrote plan §09 ("Backends & account connection", retitled from
"Backend & auth matrix") around two backend *classes*: **model backends**
(return `ToolCall`, Varuna executes, interchangeable per step, reached by
API key or account OAuth) and **agent backends** (`claude -p`, `codex
exec` — own their loop, delegated per task, verified on return). Added the
OAuth provider registry design (PKCE / device-code / manual paste, keyring
storage, one shared transparent refresh per provider, auth failures
surfaced as "reconnect" not as model errors). Updated phase 4 from "wrap
CLIs for subscription auth" to "account connection"; replaced the stale
OAuth go/no-go open item with a per-provider terms release gate and a
subscription-consumption measurement item; added the agent-backend
exclusion to §23. Logged a `decisions.md` entry marked as a **reversal**,
plus a `specifications.md` entry, plus five `CLAUDE.md` boundary bullets.
**Why:** User asked whether Varuna can connect Claude/Codex/Gemini
accounts, then confirmed the direct-OAuth path. Verified both mechanisms
against primary sources before answering: Claude Code's headless docs
(`-p` uses subscription login; `--bare` is API-key-only and never reads
OAuth credentials) and oh-my-pi's source (`packages/ai/src/registry/oauth/`
has ~20 provider implementations behind one `OAuthProviderInterface`, with
`pkce.ts`, `device-code.ts`, `callback-server.ts`). The decisive point:
**wrapping a vendor CLI gets you their entire agent, not their model** — so
a CLI-wrapped subscription can never be a step-level backend, and cannot
carry the thesis, because the scaffolding being measured would be theirs.
**Gotchas:**
- This **reverses** v0's recorded position ("treat direct OAuth
  reimplementation as an opt-in stretch mode, not the default"). Appended
  as a reversal entry, original left intact per the append-only rule. Its
  durability reasoning was correct on its own terms — it was answering the
  wrong question.
- **Real conflict found in the Claude Code docs**: a non-`--bare` `-p`
  session runs the project's `.claude/settings.json` hooks and connects
  its `.mcp.json` servers *with no trust dialog* — and `--bare` is exactly
  the mode that doesn't use the subscription. So invoking an agent backend
  transitively executes repo-controlled config and bypasses our own
  project-trust gate. Varuna must resolve trust before spawning one.
- **Agent backends must never enter the §23 gradient.** A run through
  another agent measures that agent's current version, not a fixed
  harness — mixing them in would invalidate the model-held-fixed
  methodology, which is the whole claim.
- Three costs recorded rather than discovered later: flows break silently
  (~20 to maintain); subscription capacity is exhaustible and an automated
  harness burns it far faster than a human, so the cost model must not
  treat it as zero; and provider terms differ and change — per-provider
  terms check is a **release gate**, and any provider that doesn't permit
  third-party subscription clients ships API-key-only.
- `gh api` + `base64 -d` again the reliable way to read reference repos;
  `developers.openai.com/codex/*` 308-redirects to `learn.chatgpt.com`.

## 2026-09-05 — Account connection moved to phase 1.5 with an independence invariant
**Did:** Resequenced the roadmap: keyring credential store into phase 0; a
new **phase 1.5 "Account connection, one provider"** (OAuth registry
interface + exactly one provider flow + the API-key path for that same
provider); phase 4 retitled "Remaining providers and agent backends".
Removed the "Claude API path only" clause from phase 1. Added a §09 callout
making account connection **never load-bearing**, and added the
account-suspension risk (not just flow breakage) to the risk callout.
Logged a `decisions.md` entry and a `specifications.md` entry that
supersedes only the sequencing of the earlier backend entry.
**Why:** User pushed back that subscription login matters from the get-go.
They're right and I'd under-weighted it: Varuna is built *by using*
Varuna, so three phases of metered dogfooding means a tool used less than
it should be and — worse — fewer ablation and regression runs, which is
exactly the work the project's evidence depends on. That cost is paid
continuously and is invisible in a plan document. Two independent reasons
also favour early: it forces the credential interface to exist before the
routing layer hardens around its absence, and it surfaces flow fragility
while the surrounding code is small.
**Gotchas:**
- **The independence invariant is the load-bearing part, not the feature.**
  Shipping something in phase 1.5 is precisely how it accumulates
  dependents by phase 9. The rule — every model backend keeps a working
  API-key path, nothing may require a connected account — had to be stated
  *before* the dependents exist. Acceptance test: the full suite passes
  with every OAuth credential revoked, affected backends degrading to
  metered billing.
- Scope is **one provider, not five**. The registry interface is small; the
  per-provider flows are what scales badly. Don't let phase 1.5 grow.
- §23 measurements run on API keys regardless — account connection is an
  operating-cost optimisation for daily use, not a dependency of the
  experiment. That's what bounds the fragility risk, and it should stay
  true.
- **Risk raised, reaffirmed, accepted and recorded**: a detected
  non-official client can get the *account* rate-limited or suspended, not
  just the flow broken, and an automated harness is far more conspicuous
  than a person typing. Recorded in §09 and `decisions.md` so it's a known
  accepted risk rather than a later surprise.
- Where I said I'd stop: architecture and risk analysis yes, but not
  extracting a vendor's official-client OAuth constants so Varuna can
  present itself as their first-party client. That's impersonation and
  it's also the most likely trigger for account action.
- Script bug worth remembering: a `must()` call missing its `label` arg
  raised *before* the file write, so the plan was untouched — verified by
  size before rerunning. Keep the write at the end of these patch scripts;
  it makes every failure atomic.

## 2026-09-05 — Multi-provider credential store; streaming specced
**Did:** (1) Replaced §09's "OAuth provider registry" with a **credential
store**: `{id, provider, value}` where value is a tagged union of `OAuth`
or `Key`, held as a *set*. Backends bind to a credential **selector**
(provider + optional named account), resolving preferred → any usable →
unavailable. Phase 1.5 retitled from "Account connection, one provider" to
"Account connection" and now connects every provider the operator holds.
Added to §17 that two uncorrelated families are a *precondition* of
cross-review and divergence checking. (2) Added a streaming subsection to
§18 covering token streaming, in-place tool cards, live `bash` output,
highlighted diffs, job/subagent rosters, cost+context meters, visible
routing events, inline mid-turn permission prompts, clean interrupt, one
event stream for TUI/stream-json/editor, backpressure and degradation.
Two `decisions.md` entries (one superseding my own one-provider scoping),
two `specifications.md` entries, `CLAUDE.md` bullets updated.
**Why:** User corrected the one-provider scoping — cross-review needs ≥2
providers by definition, so scoping to one would have left the flagship
mechanism unexercised until phase 4. Then asked for streaming as a
first-class spec. Verified opencode's credential schema
(`packages/schema/src/credential.ts`, MIT) before designing: each credential
has its own id and OAuth/Key are peers in one union.
**Gotchas:**
- **The set-shaped credential model is the load-bearing bit, not the
  provider count.** Because `Key` and `OAuth` are peers in one union, a
  revoked grant resolves to another credential for the same provider rather
  than taking a different branch — which converts the independence
  invariant from a discipline someone must maintain into a property of the
  data model. Don't "simplify" this back into separate key/oauth paths.
- Multi-account-per-provider is what makes §07 credential rotation actually
  implementable; a per-provider singleton would have forecloseed it.
- My one-provider scoping was wrong for a reason worth remembering: I
  misjudged where the work is. Connecting another provider is *data* in a
  collection-shaped store; what scales is the number of OAuth flow
  modules, and those land per-provider regardless of sequencing. Scoping
  the store bought nothing and would have hardcoded a singleton to undo.
- Streaming items that are failure modes rather than polish, so don't let
  them get cut as "UI work": live `bash` output (silence == looks hung),
  inline prompts that resume in place (otherwise users widen permissions
  until prompts stop, defeating the three-valued model), and visible
  routing/escalation events (an invisible escalation hides the exact thing
  §23 measures).

## 2026-09-05 — Phase 0 scaffolded: package skeleton, build config, git
**Did:** Wrote `plan.md` first (the phase gate applies to us too), then
scaffolded: 22 package directories under `varuna/` each with an
`__init__.py` docstring naming the plan section it implements; `tests/`
mirroring; `pyproject.toml` (hatchling, `[project.scripts]`, deps split
core / per-provider / phase-gated extras, ruff + pytest config);
`.gitignore`, `.gitattributes`, `README.md`, `THIRD_PARTY.md`. Phase-0
modules with real signatures raising `NotImplementedError`: `errors.py`,
`config.py`, `auth/credential.py` (the OAuth|Key union — written properly
since it's pure data and the design was just settled), `auth/store.py`,
`session/store.py`, `routing/budget.py`, `cli.py`, `__main__.py`, plus
`tests/test_smoke.py`. `git init` on `main`, everything staged, **not
committed** (commits only when asked).
**Verified, not assumed:** `pip install -e ".[dev]"` succeeds,
`varuna --version` prints, `pytest` 2 passed, `ruff check` clean,
`ruff format --check` clean on 221 files.
**Why:** User asked for the folder structure. Depth follows need rather
than ambition — first level for every subsystem (cheap, and it stops
ad-hoc placement later), second level only where phases 0–1.5 will
actually write (`auth/flows`, `backends/model`, `tools/{fs,shell,flow}`).
Deeper structure gets created by the phase that needs it.
**Gotchas:**
- **`varuna/tools/exec` and `varuna/eval` shadow Python builtins.** Both
  renamed before anything imported them → `tools/shell` and `evaluation`.
  Don't rename them back.
- **`license = { file = "LICENSE" }` broke the build** — no LICENSE exists
  and picking one is an open item that interacts with the personal-use
  subscription scope. The field is now commented out with that reasoning,
  not filled in with a guess. Set it before the repo goes public.
- Distribution name is the placeholder `varuna-agent`; the *import*
  package stays `varuna`. One-line change once a PyPI name is confirmed.
- Ruff flagged S603/S607 in `.claude/hooks/varuna-post-edit-hygiene.py` —
  false positives for a script whose job is to shell out. Scoped via
  `per-file-ignores` for `.claude/**` rather than inline `# noqa`, so the
  hook stays formatted and checked for everything else.
- `.gitattributes` with `* text=auto eol=lf` added because every file
  produced a CRLF warning on `git add` (Windows dev, POSIX-shaped files).
- Stubs raise `NotImplementedError` with the phase name rather than
  returning defaults — a missing piece must fail loudly, not silently
  return something wrong.
- The user checked whether building under `varuna/` would put code
  outside CLAUDE.md's reach. It doesn't: `.claude/` and `CLAUDE.md` are at
  the repo root and govern the whole tree, and the path-scoped rules
  (`paths: ["**/*.py"]`) match `varuna/**/*.py`. Worth re-stating if it
  comes up again.

## 2026-09-05 — Repo published: github.com/TeerthPurohit/varuna (public)
**Did:** Committed the phase-0 scaffold (`5fbedae`, 227 files, 42,764
insertions) and pushed to a new **public** GitHub repo under the
`TeerthPurohit` account, `main` tracking `origin/main`.
**Why:** User asked to commit and push. No remote existed, so this meant
creating the repo — an outward-facing, effectively irreversible action, so
visibility was put to the user rather than assumed.
**Gotchas:**
- **The repo is public with no LICENSE.** I flagged that the plan's own
  open item says "pick a license and write the personal-use disclaimer
  before making the repo public", and that no license defaults to
  all-rights-reserved — nobody may legally reuse it, which is rarely the
  intent for a public repo. User chose public anyway; that's their call,
  recorded here so it isn't mistaken for an oversight. **Picking a license
  is now more urgent, not less.**
- `decisions.md` (including the subscription-OAuth ToS reasoning) and the
  full build plan are public. Nothing sensitive — verified no `.env`,
  keys or `.varuna/` state was ever staged — but be aware the
  architecture and its rationale are now visible.
- **Ordering trap that nearly lost work:** `git add -A` ran *before* the
  memory.md and plan.md updates were written, so the first commit captured
  their stale versions and both showed as modified afterwards. Fixed in a
  follow-up commit. When the task-completion protocol writes docs at the
  end, stage *after* writing them, not before.
- Two GitHub accounts are authenticated in `gh` (`TeerthPurohit` active,
  another also logged in). The active one was used. Check
  `gh auth status` before any future repo-creating operation.

## 2026-09-05 — Renamed the project Harness → **Varuna**
**Did:** Whole-project rename at the user's request, on branch
`feature/rename-to-varuna`.
- **Code:** `git mv harness varuna`; every import, `APP_NAME`, CLI name,
  `HarnessError` → `VarunaError`, and the per-project state dir
  `.harness/` → `.varuna/`.
- **Build:** `[project.scripts]` now `varuna = "varuna.cli:app"`; wheel
  packages, ruff `src`, coverage `source` all follow.
- **Distribution name resolved.** Bare `varuna` is *taken* on PyPI
  (checked 2026-09-05, returns 200); `varuna-agent` is free and
  `pyproject.toml` now claims it. This closes plan.md's phase-0 open
  question — it is no longer a placeholder.
- **Files renamed:** `harness-build-plan(1).html` →
  `varuna-build-plan.html` (the `(1)` download artifact dropped, every
  reference updated); both `.claude/hooks/harness-*` hooks, with
  `.claude/settings.json` pointed at the new paths.
- **GitHub:** `TeerthPurohit/harness` → `TeerthPurohit/varuna`, remote
  URL updated. GitHub keeps a redirect from the old name, so old clones
  and links still resolve — but they resolve *silently*, so don't treat a
  working `git push` as proof a remote was updated.
**Why:** User decision on naming. No architectural content changed, so
nothing was added to `decisions.md`.
**Gotchas:**
- **"harness" is also a common noun, and this project is one.** A blanket
  find/replace corrupts real sentences — "a harness that still fails",
  "an eval harness", "Testing an agent harness specifically". The rule
  applied, and the one to keep applying: **capitalized `Harness` is always
  the product; lowercase `harness` is the product only when it is
  identifier-shaped** (backtick-quoted, or preceded by `.` `/` `` ` ``).
  Prose lowercase was left alone — ~35 such uses survive on purpose and
  are *not* misses.
- **`deepseek-harness` is a third-party project name** (THIRD_PARTY.md,
  memory.md ×2). It must never be renamed. Any future sweep needs to
  exclude it explicitly.
- The three append-only logs *were* rewritten for product-name mentions,
  which is a deliberate exception to the append-only rule, taken with the
  user's explicit sign-off. Prefer appending a rename note next time.
- Reinstall after the package move: the old editable install pointed at
  `harness/`. `pip uninstall harness-agent && pip install -e .`
- Verified green after the rename: `varuna --version`, `python -m varuna
  --version`, `pytest` 2 passed, `ruff check` clean, `ruff format --check`
  clean over 221 files.
- **Folder rename is the one step left, and it cannot be done from inside
  a session running in that folder** — Windows returns "Device or resource
  busy" because Claude Code's own process holds it as cwd. Close the
  session, then from `Teerth Projects`: `Rename-Item "Harness-build"
  "Varuna"`, then `pip install -e .` from the new path (the editable
  install writes an *absolute* path into
  `_editable_impl_varuna_agent.pth`, so `import varuna` breaks after any
  move until it is reinstalled).

## 2026-09-06 — Codex compatibility layer
**Did:** Added repository-native `AGENTS.md`, `.codex/hooks.json`, and the
`claude-specialist` custom Codex agent. Codex now routes to the canonical
`CLAUDE.md`, append-only `decisions.md` and `memory.md`, relevant
`.claude/rules/` guidance, the existing Claude specialist catalog, and the
ported session/graph/hygiene hooks.
**Why:** The project wraps Codex as a supported backend, so its own build
governance must be applied consistently in Codex sessions without copying
canonical documents and letting the two configurations diverge.
**Gotchas:** The 150+ existing `.claude/agents/` briefs stay canonical. Use
the Codex `claude-specialist` role with an explicit catalog role name; it
loads the matching original brief. Trust the local hook definitions through
Codex's `/hooks` UI before expecting lifecycle hooks to execute.

## 2026-09-06 — Codex Python-rule discovery
**Did:** Added the `varuna-python-rules` project skill under `.agents/skills/`
and made it mandatory in `AGENTS.md` for any Python source or test change.
**Why:** Claude's path-scoped rule loading has no direct Codex equivalent;
the skill gives Codex native, automatic task-based discovery while retaining
the nine `.claude/rules/` files as the sole canonical text.

## 2026-09-06 — Yama quality-specialist architecture approved
**Did:** User approved Yama as Varuna's independent quality assurance and
verification specialist. Added the detailed architecture and phase placement to
the source-of-truth build plan; appended an implementation specification and
architectural decision; added a small repository-native Yama Claude-agent brief
and Codex-discoverable skill for use while building Varuna.
**Why:** Testing must create behavioural evidence throughout a task, not be a
late ceremonial suite run. Yama derives testable contracts from TaskSpecs,
selects a risk-based portfolio, reports reproducible findings, and promotes
only confirmed regressions into memory.
**Gotchas:** Yama is not a magical authority or autonomous fixer. It cannot
grant permissions, accept its own output, silently modify production code or
call unavailable verification a pass. It operationalises existing verification
and cross-review pillars, so phase-9 measurement must ablate it rather than
claiming an unmeasured eighth mechanism.

## 2026-09-07 — Yama runtime package placement
**Did:** Added the Phase-2 package-only placeholder at
`varuna/agents/yama/`, with a mirrored `tests/agents/yama/` package. Updated
the current plan and Yama specification to name the runtime location.
**Why:** User requested that the specialist exist in Varuna's actual folder
structure, not only in the build documents and local agent/skill catalogs.
**Gotchas:** This is intentionally not an implementation. The package exposes
no service, policy or test logic before Phase 2; Python syntax validates, while
the active Python environment has neither `pytest` nor `ruff` installed.
**Gotchas:** This is not a second standards pack. Update the original
`.claude/rules/` files when a Python rule changes; the skill intentionally
only routes Codex to them.

## 2026-09-06 — Security-Books collection audit
**Did:** Performed a read-only manifest and quality audit of
`mizazhaider-ceh/Security-Books` at Git tree
`2675d69fa6061d1f62274840c98e0513f746dbf5`. Reconciled the README's 164
catalogue rows with the complete tree: 234 learning files (228 PDFs, five
EPUBs, one spreadsheet), 227 distinct contents after duplicate removal, and
82 learning files not linked from the README. Checked the core framework and
certification claims against current primary sources.
**Why:** The user asked for complete, detailed study without silently omitting
unlisted titles or treating a title catalogue as authoritative course content.
**Gotchas:** The collection declares no repository license, includes files
explicitly marked Z-Library, and includes certification exam-dump files. It
is useful as a topic-discovery index, not a lawful or current source of truth;
use official, current material for NIST, OWASP, MITRE, and certification prep.

## 2026-09-07 — Shani independent security specialist
**Did:** Preserved Yama unchanged and added Shani as Varuna's independent
security-assurance specialist. Defined the `SecurityPlan`/`SecurityReport`,
lifecycle, authority boundaries, redaction rules, repository-local evaluation
fixture and metrics in `varuna-build-plan.html`, `specifications.md`, and the
user-approved `decisions.md` entry. Added the project-native specialist at
`.claude/agents/shani.md`, its Codex-discoverable skill, the `security` role,
and the concise constitutional boundary in `CLAUDE.md`. Ran `graphify update .`
and document-structure/diff validation.
**Why:** Varuna needs an independent security argument for trust boundaries,
secrets, permissions, dependencies and change exposure; behavioural QA alone
does not establish that posture. The role must add evidence without becoming an
authority bypass or autonomous offensive agent.
**Gotchas:** Shani complements Yama and must never replace or subsume it. It is
not the permission gate: dynamic checks, network access, writes, secret access
and every external target still require ordinary scope and three-valued
authorisation. `graphify update .` confirmed no AST topology change; its local
CLI does not semantically extract document changes without the assistant graph
update flow.

## 2026-09-07 â€” Narada web-research architecture and discovery routing
**Did:** Added the user-approved Narada plan/spec/decision and canonical-plan
coverage for a native, provider-neutral research surface. Narada uses Crawl4AI
for selected-page retrieval, not as the general web index. Its discovery order
is: sanctioned connected-provider grounding; operator-configured self-hosted
SearXNG; user-scoped Crawl4AI URL/domain discovery; then an explicit ask. The
plan also includes the user-requested domain mapping, trusted hooks,
credential/cookie sessions, proxy profiles, expert browser arguments and
owner-approved private-network targets as policy tiers.
**Why:** A usable no-Narada-key research path needs a genuine discovery source,
while Crawl4AI is strongest at rendering and structuring known candidate pages.
The advanced crawler capabilities are required for legitimate authenticated and
intranet workflows, but must not silently turn a knowledge miss into broad
network reachability or executable configuration.
**Gotchas:** A ChatGPT/Claude subscription must not be assumed to expose an API
web-search capability; only a resolved, officially supported credential can
activate provider grounding, and it may be metered. Do not use public SearXNG
instances implicitly or scrape search-engine result UIs. Crawl4AI's historic
SSRF/proxy/hook/browser-argument vulnerabilities make a pinned post-review
version, Varuna-side DNS/redirect enforcement, keyring references and container
gating mandatory even when its own upstream protections exist. `graphify update
.` found no code-topology change; its CLI cannot semantically ingest the doc
updates without an assistant graph-update flow.

## 2026-09-12 — Repair Codex Windows hook launcher
**Did:** Changed both Windows commands in `.codex/hooks.json` from the broken
`py -3` launcher to the working `python` executable. Validated the JSON and
executed the SessionStart and PostToolUse commands; both returned exit code 0.
**Why:** The Windows Python launcher resolved to a Microsoft Store interpreter
that the Codex sandbox could not start, causing the SessionStart hook to fail.
**Gotchas:** The advisory PostToolUse fallback may still print a sandbox warning
when `py_compile` cannot create `__pycache__`; its hook deliberately returns 0,
so this warning does not block edits or reproduce the SessionStart failure.

## 2026-09-12 — Complete Codex Windows hook command repair
**Did:** Replaced shell-dependent Git-root expansion in both Codex hook commands
with repository-relative Python script paths. Verified SessionStart and
PostToolUse through both PowerShell and `cmd.exe`; all four executions exited 0.
**Why:** Codex executed the generic `command` field on Windows, and its quoted
`$(git rev-parse --show-toplevel)` result was split at spaces in the workspace
path. Python therefore received the repository directory instead of the hook
script and exited 1.
**Gotchas:** Testing only `commandWindows` is insufficient in this Codex host.
Keep hook commands shell-neutral and relative to the repository root.

## 2026-09-12 — Linear-split implementation plans for Teerth and Manvi
**Did:** Created `plans/linear/README.md` and one Markdown execution plan for
each of the 16 current Varuna Linear issues: eight assigned to Teerth and eight
assigned to Manvi. Each task file preserves live Linear ownership, status,
milestone, estimate, branch, acceptance checks and verification commands; maps
the task to relevant `varuna-build-plan.html` sections; and adds bounded work
slices, healthy-checkpoint criteria and an evidence-oriented handoff derived
from `long_running_agent_harnesses.md`.
**Why:** The user requested that the HTML build plan become task-sized Markdown
plans aligned to the actual Linear work split for both owners.
**Gotchas:** These files are derived execution views, not replacements for the
canonical HTML, approved root `plan.md`, specifications, or decisions. The
2026-09-12 Linear snapshot contains 16 Backlog issues, no completed/cancelled or
unassigned issues, and no explicit blocker relations. The README's weekly
cross-owner sequence is therefore an integration view from the canonical build
order, not Linear dependency metadata. Re-query Linear before relying on status
or ownership later.

## 2026-09-12 — W1 VAR-5/VAR-6 contract and draft root plan

**Did:** Preserved the previously approved Narada root plan byte-for-byte as
`narada_plan.md`; replaced the root state plan with a combined, CLI-first
VAR-5/VAR-6 draft; appended the approved decision and matching specification
that canonical sessions are per-session JSONL while SQLite is an optional,
rebuildable query projection. No Python source or tests were changed.

**Why:** Teerth is implementing both W1 issues and needs an executable CLI
walking skeleton before configuration and authentication preflight can be
tested, while session truth must remain inspectable and independent of the
query index.

**Gotchas:** The new `plan.md` is explicitly `DRAFT — AWAITING APPROVAL`; the
source-write phase gate remains closed until the user approves it. OAuth in W1
means preflight only, not browser/token lifecycle. When JSONL and SQLite
disagree, JSONL wins; never add a write path that makes the projection a second
authority.

## 2026-09-12 — Correct active W1 scope to VAR-5 only

**Did:** Created the issue-aligned VAR-5 branch before further edits, replaced
the combined VAR-5/VAR-6 root plan with a VAR-5-only draft, updated the derived
VAR-5 task view for JSONL-canonical storage and explicit preflight commands,
and appended a specification correction without rewriting prior log history.

**Why:** The user clarified that this implementation is Teerth's work only;
Manvi's VAR-6 deliverables must remain separate even though VAR-5 exposes a
minimal auth CLI seam for acceptance testing.

**Gotchas:** `main` already pointed at commit `08b277a` containing the earlier
combined draft before this correction branch was created. Do not rewrite or
remove that main history. The active `plan.md` is still awaiting explicit user
approval, so Python source writes remain gated.

## 2026-09-14 - Portable complete developer environment

**Did:** Replaced user-specific Graphify executable paths in the Claude and
Codex hook JSON with the PATH-resolved `graphify` command. Repointed Claude's
SessionStart hooks from the Bash reminder to the existing Python reminder, so
the same repository configuration works for Sonim and Teerth without embedded
home-directory paths or a directly invoked Bash executable. Installed every
declared optional, development and build dependency in the active local
environment, and documented the repository-relative `uv` bootstrap in the
README.

**Why:** Both contributors need one reproducible setup that supports every
currently declared provider and subsystem extra, while checked-in hooks must
not depend on either contributor's username or machine-specific installation
path.

**Gotchas:** Each clone still owns its local `venv`; contributors must run the
documented `uv` setup themselves. The portable Graphify hook assumes the
`graphify` executable is on PATH (activating the documented environment does
this when Graphify is installed there). Verified all declared requirements and
feature imports, `uv pip check` across 112 packages, both session-hook paths,
the hygiene hook, CLI version, two tests, Ruff lint/format, JSON parsing and
`git diff --check`. No graph artifact existed, so no graph update was required.

**Follow-up:** The README bootstrap explicitly installs `graphifyy>=0.9.61`
alongside the project extras, ensuring the PATH-resolved hook command is present
after either contributor activates the project environment.

## 2026-09-15 - VAR-6 version contract checkpoint

**Did:** Recorded user approval of the combined W1 VAR-5/VAR-6 plan. Moved the
existing CLI version smoke coverage into `tests/cli/test_version.py` and
strengthened it to verify the exact public output tuple (exit code, stdout and
stderr) through `python -m varuna`. Added a fresh-process assertion that the
version option does not import session or backend modules. Production code was
unchanged because `varuna --version` already satisfied the required contract.

**Why:** VAR-6 needs a small, independently verifiable CLI checkpoint before
configuration and renderer contracts are introduced. Characterising the
existing behavior prevents later command registration from breaking startup or
pulling heavy runtime dependencies into eager imports.

**Gotchas:** The distribution version in `pyproject.toml` and runtime
`varuna.__version__` remain manually duplicated; changing version-source
architecture is outside this checkpoint. Verification passed for the focused
and full pytest suites, Ruff lint and format checks, and real help/version
invocations. No graph artifact exists, so no graph update was required.

## 2026-09-15 - VAR-6 help contract checkpoint

**Did:** Added `tests/cli/test_help.py` to verify that the public `--help`
entry point exits successfully, writes no error output, and describes Varuna,
its help/version options, and the existing auth group. Added a shared,
secret-scrubbing CLI subprocess helper and fresh-process checks proving that
help and version do not import session or backend modules. Production CLI code
remained unchanged because the existing Typer shell met the contract.

**Why:** Help is the stable discovery surface for every later VAR-6 command.
Protecting its content and import boundary now prevents future command
registration from making basic CLI startup depend on the durable runtime.

**Gotchas:** The tests intentionally assert stable semantic markers rather
than Rich's complete whitespace-heavy help layout. This preserves the public
contract without coupling the suite to harmless terminal-width or dependency
formatting changes. Focused and full pytest, Ruff lint/format, and the real
help invocation all passed; no graph artifact exists to update.

## 2026-09-15 - VAR-6 non-secret init checkpoint

**Did:** Added `python -m varuna init` to create `varuna.toml` in the current
directory using exclusive creation. Repeating the command reports the existing
file and preserves its contents. Added real CLI tests that parse the generated
TOML and check the no-overwrite behavior; updated CLI help coverage and user
documentation. Full pytest (seven tests), Ruff lint/format, real help, and
`git diff --check` passed.

**Why:** W1 needs a concrete, non-secret project configuration entry point
before layered loading and account connection can be wired to the CLI.

**Gotchas:** The generated TOML intentionally contains only a comment and no
settings: the strict configuration schema and loader are still unimplemented.
Treat it as a project marker, not an active configuration or agent-provisioning
step. Future config loading must use the same `varuna.toml` path. No
`graphify-out/graph.json` artifact exists to update.

## 2026-09-15 - W1 first typed configuration setting

**Did:** Added frozen, strict Pydantic `VarunaSettings` with one non-secret
setting: `output_format` defaults to `text` and also accepts `json`. Unknown
keys, unsupported formats, and wrong types fail validation. Added five schema
contract cases after observing an initial missing-model test failure. Full
pytest (12 tests), Ruff lint/format, and `git diff --check` passed.

**Why:** A small validated settings contract must exist before the planned
read-only TOML loader can combine user, project, environment, and CLI sources.
The values match the approved W1 text/JSON rendering target.

**Gotchas:** This checkpoint defines values only. The current `init` template
is still an empty TOML marker, `load()` is unimplemented, and the CLI does not
apply `output_format` yet. No graph artifact exists to update.

## 2026-09-16 - W1 read-only project TOML reader

**Did:** Added `read_project_settings(project_root)` to parse the shared
`varuna.toml` with Python's `tomllib`, validate it through `VarunaSettings`,
return defaults for an absent file, and raise source-aware `ConfigError` for a
missing directory, malformed TOML, unreadable file, or invalid settings. Hid
Pydantic input values in validation exceptions. Added five real-filesystem
behavior tests after observing the missing-reader failure. Full pytest (17
tests), Ruff lint/format, `git diff --check`, and a read of the repository's
existing marker all passed.

**Why:** Configuration inspection needs a read-only, validated project-file
boundary before it can merge other sources or render an effective view.

**Gotchas:** The public `load()` placeholder still represents the future full
layered loader and remains unimplemented. This slice only reads the shared
project file; no CLI command consumes or displays it yet. The existing
`varuna.toml` was preserved. No graph artifact exists to update.

## 2026-09-16 - W1 project-only config inspection command

**Did:** Registered a lazy `config` Typer command group with `show`. It reads
the validated shared `varuna.toml` through `read_project_settings`, displays
`output_format` as text or deterministic JSON according to the validated
setting, and maps `ConfigError` to stderr and exit code 1 without exposing
invalid values. Added three public-CLI tests for defaults with no writes, JSON
from a real file, and a redacted invalid-file failure; updated root help
coverage. Full pytest (20 tests), Ruff lint/format, real config help/show,
and `git diff --check` passed.

**Why:** The user needs a normal CLI path to inspect the first setting after
testing the lower-level reader. It also exercises the agreed read-only config
boundary before other sources are merged.

**Gotchas:** `config show` currently reports only the shared project file and
built-in default. It does not yet merge user/local TOML, environment, or CLI
sources or report per-value provenance. The public layered `load()` placeholder
remains unimplemented. The user's existing `varuna.toml` was not changed. No
graph artifact exists to update.

## 2026-09-16 - W1 user and project config precedence

**Did:** Implemented the first two-source `load()` slice: optional user-wide
`config.toml` under `user_config_dir()` and shared project `varuna.toml`.
Validated each file independently, merged only explicitly set values, then
applied `VarunaSettings` defaults; this preserves a user setting when the
project file is absent and lets an explicit project value override it. Wired
`config show` to the loader and added an optional `--user-config-dir` path for
isolated inspection. Added four loader tests and one real-CLI user-fallback
test; adjusted existing CLI tests to use temporary user config locations. Full
pytest (25 tests), Ruff lint/format, real config show/help, and `git diff
--check` passed.

**Why:** The approved precedence requires user defaults below project settings,
and read-only inspection must remain deterministic when a contributor has real
user-wide settings outside the test workspace.

**Gotchas:** The user file is `config.toml` inside the platformdirs-derived
Varuna user config directory; `--user-config-dir` supplies an alternate
directory, not a file. This loader still omits local TOML, environment and CLI
value overrides and per-value provenance. Neither the user's project file nor
any real user config was changed. No graph artifact exists to update.

## 2026-09-16 - VAR-6 fixture event renderers

**Did:** Added a strict, versioned Pydantic event contract under
`varuna.protocol.events` for session, call, result, error, routing, cost, and
recovery metadata. Added deterministic plain-text and JSON renderers under
`varuna.ui.events` and the read-only `events render <JSONL path>` CLI command.
Checked-in one seven-event fixture and public API/CLI tests, including unknown
event rejection, forbidden raw tool output, malformed-file redaction, and a
fresh-process check that rendering does not import session or backend modules.
Full pytest (36 tests), Ruff lint/format, real text/JSON command invocations,
help/version, and `git diff --check` passed. No graph artifact exists to update.

**Why:** VAR-6 needs observable event views that can be checked before the
durable session writer and model loop exist. One typed event stream now feeds
both presentations, keeping the CLI output independent of live state.

**Gotchas:** The v1 payloads intentionally contain only non-secret metadata;
raw tool output and arbitrary error text are rejected, pending the central
redaction and durable blob paths. `events render` is a fixture/JSONL viewer,
not a session replay validator. Live JSONL production and Rich terminal
styling still need integration in later W1 slices.

## 2026-09-17 — Integrate evidence-backed security, review, and research skills

**Did:** Extended the local Shani skill with explicit guidance/full-audit modes,
coverage states, independent validation, and sandbox prerequisites. Added
`change-review` for deterministic review inventory, current-anchor validation,
and evidence-only cross-review; added `narada-research` for provenance,
immutable evidence snapshots, explicit uncertainty, and bounded decisions.
Annotated VAR-19, the approved Narada plan, and VAR-20 as their owning future
workstreams. Ran all local skill/plan contract checks, `uv run pytest -q` (2
passed), Ruff check/format, and `graphify update .`.

**Why:** Cloudflare Security Audit, Alibaba OpenCodeReview, and alphaXiv
OpenResearch provide useful evidence disciplines, but Varuna must retain its own
provider-neutral tool, permission, redaction, ledger, and independent-review
boundaries rather than importing third-party runtimes.

**Gotchas:** No upstream installer, CLI, service, credential format, telemetry,
network authority, or runtime dependency was added. Full security audits and
dynamic checks still require ordinary explicit authorisation and an
OS-enforced local sandbox. A zero-finding review or unverified research result
is coverage evidence, never a security or verification pass.

## 2026-09-30 - VAR-6 startup measurement

**Did:** Measured CLI startup with no code changes. Ten fresh-process runs per
case after one warm-up, median wall time, Windows 11, Python 3.11.16, typer
0.27.2, pydantic 2.13.5: `python -c pass` floor 63 ms; `--version` 174 ms;
`--help` 444 ms (min 357, max 518); `events render` on the v1 fixture 513 ms.
`-X importtime` shows `typer` (~100 ms cumulative under the profiler) and
`varuna.cli` (~134 ms) dominate `--version`; `events render` adds
`varuna.protocol.events` (~158 ms, mostly pydantic). Module checks: `--version`
loads none of rich/httpx/sqlite3/pydantic/keyring/pygments or
varuna.session/backends/auth; `--help` loads rich and pygments (help
rendering); `events render` loads pydantic but not rich, session or backends.

**Why:** VAR-6 slice 5 requires a startup measurement as evidence that the
lazy-import approach works, and a baseline so later commands cannot slow
startup unnoticed. It is also a handoff item for VAR-8.

**Gotchas:** Timings are machine- and load-dependent (help spread is wide), so
they are a baseline to compare against, not a threshold to assert in tests;
`-X importtime` figures include profiler overhead and are relative only. The
bench script lived in the session scratchpad and is not in the repo. Nothing
was changed, so the ~100 ms typer import is accepted for now; the phase-2
profile and `--onedir` packaging remain the levers if startup needs work.
Pydantic is imported eagerly by `events render` and config paths, which is
expected. No graph artifact exists to update.

## 2026-09-30 - VAR-6 handoff

**Did:** Wrote `plans/linear/manvi/VAR-6-handoff.md`: CLI command contract and
exit codes, event schema v1 with fixture `tests/ui/fixtures/events_v1.jsonl`,
real text/JSON sample outputs, the 2026-09-30 startup measurement (copied from
this log, not re-run), and the lazy Typer group-registration seam for VAR-8.
It states that Rich presentation and live event wiring are deferred. Re-ran
pytest (45 passed, 1 skipped: directory symlinks unavailable), Ruff lint and
format, all clean. No source changed. No graph artifact exists to update.

**Why:** VAR-6's plan requires a handoff for VAR-8 and the integration week.

**Gotchas:** Running `session create` as a sample left an untracked, gitignored
`.varuna/sessions/<id>/` in the repo root; a delete was denied, so it needs
manual removal. `output_format` from config is honoured only by `config show`.
`auth list/add` still raise an uncaught `NotImplementedError`.

## 2026-09-30 - VAR-6 handoff (for VAR-8 and W1 Sunday wiring)

**Did:** Fixed the one failing `ruff format --check` file
(`tests/cli/test_session_create.py`), then ran the full VAR-6 evidence gate:
`pytest tests/cli tests/ui` (26 passed), full `pytest` (all pass, 1 skip:
directory symlinks unavailable on this Windows host), `ruff check`,
`ruff format --check` (66 files), `--version`, and `git diff --check`. All green.

**CLI contract:** `python -m varuna` with `--help`, `--version/-V` and command
groups registered lazily in `varuna/cli.py`: `init`, `config show
[--user-config-dir]`, `auth list|add`, `events render <jsonl>
[--output-format text|json]`, `session create`. `output_format` accepts `text`
or `json` only. Errors go to stderr with exit code 1 and never echo invalid or
secret values.

**Event schema:** `schema_version` 1 (`varuna/protocol/events.py`); types
session, call, result, error, routing, cost, recovery; payloads are non-secret
metadata only. Fixture: `tests/ui/fixtures/events_v1.jsonl` (seven events).
Text sample: `[3] Result call-1: success`, `[5] Routing review to local
(verify_failure)`, `[6] Cost: 120 in, 30 out, 400 ms, 0.0012 metered`. JSON
output is a compact, key-sorted array of the same events.

**Registry seam for VAR-8:** commands attach through
`app.add_typer(<group>, name=...)` and per-command lazy imports inside the
function body; VAR-8 tools should register the same way and must not add
top-level imports of session or backend modules to `cli.py`.

**Startup:** see the 2026-09-30 measurement entry above (`--version` 174 ms
median, `--help` 444 ms, `events render` 513 ms vs a 63 ms interpreter floor).

**Deferred, not done:** Rich terminal presentation and live event wiring (the
user chose to leave them; `plan.md` still lists them as remaining). No live
event producer exists until the VAR-5 session writer lands.

**Gotchas:** The working tree also holds VAR-5 work (`varuna/session/files.py`,
`session create`, `tests/config/`), which belongs to Teerth's task and should
not ship on the VAR-6 branch unseparated. VAR-8 needs its own approved
`plan.md` before source changes. No graph artifact exists to update.

## 2026-09-30 - VAR-6 Rich event table

**Did:** Added `events render --output-format rich`: `varuna/ui/rich_events.py`
renders a Seq/Type/Detail table through a Rich `Console` writing to a
`StringIO` (fixed 100-column width, no colour, `box.ASCII`). Extracted
`describe_event` from the text renderer so text and Rich share one description
per event; plain text output is byte-identical. `render_events` and the CLI
accept `rich` and import it lazily. Tests: `tests/ui/test_rich_events.py`,
extra cases in `tests/cli/test_events_render.py` (exact rows, repeatability
across processes, no ANSI, no session/backend imports, text/json do not load
rich). Suite 55 passed, 1 skipped; Ruff lint and format clean. Startup median
(10 runs): text 457 ms, rich 530 ms.

**Why:** VAR-6's outcome promises deterministic Rich/JSON views; only plain
text existed. Config `output_format` stays text|json on purpose.

**Gotchas:** Rich's default Unicode box glyphs raise `UnicodeEncodeError` on a
Windows cp1252 stdout, so the ASCII box is a correctness requirement, not
style. Files here use CRLF, so multi-line scripted replaces can silently miss;
use Edit. `session create` still only accepts text|json. The stray
`.varuna/sessions/` sample dir still needs manual removal. No graph artifact
exists to update.

## 2026-09-30 - VAR-6 events render --follow

**Did:** Added `events render --follow [--idle-timeout SECONDS]`. New
`varuna/ui/follow.py` (`follow_events`) yields validated events from a growing
JSONL file: it only releases newline-terminated lines (a partly written last
line waits), requires sequence 1 then +1 each event, and stops after the file
has been quiet for the idle timeout (or on Ctrl+C). `varuna/ui/events.py` gained
`render_event` for one event; batch text output is byte-identical because it now
joins `render_event`. Follow prints text lines or JSON Lines (one compact sorted
object per line); the batch JSON array is unchanged. Rich cannot be followed and
`--idle-timeout` without `--follow` is rejected, both exit 2. Bad line or
sequence gap raises the new `EventStreamError` (exit 2, message names the line,
never echoes content). Tests written first and watched fail: `tests/ui/test_follow.py`
(fake clock and sleep, deterministic), `tests/ui/test_render_event.py`,
`tests/cli/test_events_follow.py` (real subprocess, appends from a thread).
Full pytest passes, Ruff lint/format clean, manual live demo appended events
appeared about a second later.

**Why:** Live visibility is a stated architecture requirement; this proves the
streaming read path against a real file before the VAR-5 writer exists, ahead of
Sunday integration.

**Gotchas:** Streaming JSON is JSON Lines while batch JSON is one array; agree
this contract with Teerth before anything consumes it. Nothing produces live
events yet, so this follows a file only. `--follow` uses polling (0.1 s). The
closing-the-file test only proves a leak on Windows, where an open handle blocks
deletion. Editing files here through the shell can corrupt backslash escapes;
prefer the Edit or Write tools. `varuna/cli.py` still holds uncommitted VAR-5
`session create` code; commit VAR-6 hunks only. No graph artifact exists to update.

## 2026-09-30 - VAR-6 shared CLI error translation (small version)

**Did:** Added `varuna/cli_errors.py` with `translated_errors()`, a context
manager that catches a typed `VarunaError`, prints it to stderr and raises
`typer.Exit` with a stable code (original error chained as the cause). Exit-code
table, also pinned by a test: 0 success, 1 environment/file/config, 2 invalid
input. `ConfigError` maps to 1 with the existing "Configuration error: " prefix;
`EventStreamError` maps to 2; any unmapped `VarunaError` defaults to 1. Errors
that are not Varuna's own propagate untouched so bugs stay loud. Applied to
`config show` and `events render --follow`; user-visible messages and codes are
unchanged (existing CLI tests pass unmodified). Tests first:
`tests/cli/test_error_translation.py` (7 cases). Full pytest passes, Ruff clean.

**Why:** `plan.md` step 8 asks for typed error translation and stable exit
codes; each command was hand-rolling try/except and exit numbers. This is the
smallest shared seam that later commands (VAR-8 tools) can reuse.

**Gotchas:** Deliberately not done: the JSON output envelope (a cross-owner
contract to agree with Teerth), migrating the batch `events render` and `init`
error paths, and the `auth` stubs, which still raise an uncaught
`NotImplementedError`. The root exception hierarchy is a VAR-5 slice; this only
adds `EventStreamError` and reads `VarunaError`, so check for overlap when
Teerth's `errors.py` lands. No graph artifact exists to update.

## 2026-09-16 — VAR-5 durable foundations completed

**Did:** Implemented the approved VAR-5 durability and verification scope:
credential catalog/keyring selection including resumed-session binding;
OpenAI/Anthropic API-key probes with injected `httpx` transports; OAuth
preflight only; canonical versioned JSONL events with sequence validation,
writer locks, fsync, tail artifacts/recovery, root-contained identifiers and
content-addressed blobs; exact-one terminal tool results with synthetic
interruption closure and cost records; and a rebuildable, cursor-verified
SQLite projection that quarantines corrupt databases. Added focused
filesystem, restart/recovery, ledger, projection, fake-transport, and
sentinel-secret tests. Ran `uv run pytest -q` (40 passed), Ruff check/format,
and `graphify update .`.

**Why:** JSONL is the authoritative resume/trajectory record; SQLite remains
derived and disposable. The ledger makes crash recovery measurable rather than
leaving pending calls. Fake transports establish provider protocol behaviour
without sending any credential externally.

**Gotchas:** `varuna auth test --provider ...` intentionally refuses to call a
provider unless `--live` is explicitly supplied; no live credential test was
authorised or run. OAuth browser/token lifecycle remains VAR-11. Session
payload/blob redaction can replace registered exact secrets and conservative
secret-named fields, but unknown opaque secrets still depend on the caller
registering active values at the durable boundary; local artifact
confidentiality also depends on operating-system file permissions. The
security/QA review also recommends a future inter-process crash/lock fixture
and explicit SQLite WAL/SHM sidecar quarantine coverage.

## 2026-09-17 — Complete VAR-5 auth list CLI seam

**Did:** Implemented `python -m varuna auth list` as a typed, secret-free JSON
summary of the global credential catalog and currently present OpenAI/Anthropic
environment credentials. The command uses `platformdirs`-backed
`user_data_dir() / "credentials.json"`, sorts by provider/source/id/kind/label,
and reports catalog failures without a traceback.

**Why:** VAR-5 acceptance includes only the narrow auth command registration
seam; listing both persistent references and ephemeral environment credentials
makes the existing credential boundary observable without OAuth login or live
network activity.

**Gotchas:** The output contains summaries only (`id`, `provider`, `kind`,
`label`, `persistent`); it must never resolve keyring secrets. Missing catalog
state is read-only and renders as `[]`. OAuth lifecycle remains VAR-11.

## 2026-10-01 - VAR-5 integrated draft PR checkpoint

**Did:** Integrated the approved VAR-5 implementation in an isolated worktree
on main commit 7d11c47, preserving Manvi's merged VAR-6 command, configuration,
error-translation, renderer and test contracts. Added local auth list/probe/
preflight seams, layered configuration with provenance, durable JSONL/blob
storage, the recovery/cost ledger and disposable SQLite projection. Fixed
writer-lock cleanup, redacted-result retry idempotence, invalid terminal/cost
values, sidecar quarantine and projection teardown. Independent security review
found credential-validation and payload-key secret leaks; both were reproduced,
fixed and retested. Added the owner handoff and preserved the detailed approved
VAR-5 plan separately while retaining main's combined W1 state plan.

**Evidence:** Full integrated pytest: 163 passed. Ruff check and format passed
(86 files); Python compileall and git diff --check passed. Yama independently
passed five high-risk session regressions; Shani passed 16 focused cases and
its original fake-secret reproducers. graphify update . refreshed the PR
worktree artifact (1035 nodes, 1834 edges); generated artifacts remain ignored.
No live provider calls or real credential values were read or logged.

**Why:** The user requested completion and a PR while explicitly preserving
Manvi's VAR-6 work. Missing provider credentials led the user to select a draft
PR with live acceptance pending. The original mixed, uncommitted workspace was
preserved; only VAR-5 implementation and handoff changes belong to this PR.

**Gotchas:** Direct OpenAI and Anthropic live smoke evidence is still pending;
OpenRouter does not substitute for the Anthropic check. Real production keyring
operation is unassessed. Durable and presentation event payloads have different
shapes; the handoff records the explicit UI projection integration action.
The user will merge the PR and then inform Codex; do not update Linear or
represent the issue as closed before that confirmation. Active unknown secret
values must be registered at the durable redaction boundary.

## 2026-10-01 - VAR-5 draft PR published without changing Linear

**Did:** Published draft PR #2, https://github.com/TeerthPurohit/varuna/pull/2,
from feature/var-5-durable-foundations-pr at commit 9912529. The implementation
is isolated in .worktrees/var5-pr and based on main 7d11c47, preserving Manvi's
merged VAR-6 code and unchanged tests. The original workspace's source and
unrelated research edits were preserved. The PR includes scoped VAR-5 source,
regressions, owner handoff, approved implementation plan and append-only history.

**Evidence:** Final integrated pytest: 163 passed; Ruff lint/format (86 files),
syntax compilation and diff checks passed. Independent Yama and Shani reviews
retested the session and secret-handling fixes; Shani's final 16-case gate
passed. Updated Graphify in the PR worktree. No live provider calls were run.

**Gotchas:** The user explicitly chose a draft with live OpenAI/Anthropic smoke
checks pending because keys are unavailable. An OpenRouter key cannot replace
the direct Anthropic check. Read plans/linear/teerth/VAR-5-handoff.md in the PR
worktree for remaining live/presentation integration and real-keyring limits.
The user will merge to main and tell Codex afterward: leave Linear unchanged
until that confirmation. Future edits must target/rebase the PR worktree rather
than recommitting the stale, mixed original workspace. GitHub CLI's active
account is TeerthPurohit, matching the repository owner.

## 2026-10-01 - Confirm VAR-5 merge and update Linear evidence

**Did:** Verified PR #2 merged to main at 124b39718fd08e46d26a3ea7f4032e4e0d29687a
on 2026-10-01 after the user's confirmation. Linear's GitHub integration had
already moved VAR-5 to Done. Added an authorized evidence comment with the PR,
merge commit, 163 passing tests, lint/format/syntax gates, preserved VAR-6
contracts, owner handoff and explicit pending live/real-keyring limitations.

**Gotchas:** Done is Linear's implementation/merge state; OpenAI and Anthropic
live API-key smoke checks still have not run. Do not infer or report live
authentication success from fake-transport tests or merged status. The original
workspace branch was concurrently committed at f775752; it remains distinct
from the tested integrated PR head 9912529. Do not merge that stale original
branch over the accepted integrated implementation. Use current main for future
source work and obtain the applicable approved plan first.

## 2026-12-26 - Varuna rewritten in Rust; all tickets built or marked partly done

**Did:** Replaced the Python package with one Rust crate (`src/`), built by
parallel agents in separate worktrees and merged here. The status of each ticket
is in `plans/linear/README.md`. Went through the bug reports of deepseek-harness,
pi-harness, opencode and open-code-review and fixed the failure types Varuna
shared with them. Merged the owner's installed frontend, backend and review
skills into three built-in ones under `assets/skills/`.

**Gotchas:**
- pi-harness is AGPL: ideas only, never copy its code or text.
- A model reply is done only with a normal stop and real content. Refused,
  empty, filtered and cut-off replies are separate outcomes (`engine::Stop`).
- Closing a lock file does not release the lock while a child that was being
  started still holds a copy. Unlock explicitly.
- The `-m` flag is `--model` on every command, so `commit` has only `--message`.
- Provider prices are known for some models only; an unknown price is shown as
  unknown, never as zero, and does not count towards `max_turn_usd`.
- Nothing has been tried against a live provider API: there are no keys on the
  machine. Agents (claude, codex, agy) were tried live.
- `graphify` is not installed on this machine, so its graph was not updated.

## 2026-12-26 - Real-use fixes in tools, permissions, sessions, config, MCP and git

**Did:** Fixed 24 reported problems in finished Rust code (branch `swarm/l`),
each with a test that failed first. The commit messages list them by module.

**Evidence:** `cargo test --lib`: 250 passed, 3 ignored; clippy clean. Session
lock failures: common on the base commit, none in 65 full runs after the fix.

**Why:** Issues known from similar tools should not exist here.

**Gotchas:** A file lock must be unlocked in `Drop` (`workspace::FileLock`): a
child forked at that moment shares it until it execs. Checkpoints do not hold
untracked files over 2 MiB; ask `checkpoint::uncovered` after a restore. Any
deny rule makes a shell command that uses `$X`, `$(...)` or a glob on a
mutating program ask.

## 2026-12-26 - Model endings, swarm resume and the last wiring

**Did:** Model adapters tell a normal end, a cut-off, a refusal and an empty
answer apart, and newer OpenAI models use the Responses API. Children run in
their own session and are all killed at the end. A stopped swarm resumes.
Varuna refuses to index or snapshot the home folder.

**Evidence:** 358 tests pass; the suite ran 12 times in a row without a failure.
Run live: claude and codex fixing a bug, a three-agent swarm with review and
resume, claude and codex reviewing, the interactive prompt. The direct-model
path ran against a local stand-in server, not a real provider.

**Gotchas:**
- agy refuses shell commands without a terminal, so a task that needs one ends
  as "nothing was done" and exit 1. Give such tasks to claude or codex.
- Swarm costs live in `.varuna/swarms/sessions`; `undo` ignores them.
- A new source file that no other file includes passes the checks, because the
  compiler never sees it. Say in the task where it must be used.

## 2026-12-27 - Several agents with different models in one chat

**Did:** `@claude:opus fix x @codex test y` in any message starts every named
agent at once (`engine/mention.rs`, `engine/team.rs`, `swarm/team.rs`). Each
works in a copy of the files as they are, uncommitted work included, and the
result lands in the user's files, all or nothing. A leading Claude, Codex or
API model can start others with the `agent` tool; Claude and Codex reach it
through `varuna mcp connect <socket>`. `provider/model` works as a helper too
(`engine/worker.rs`). Whoever answers next is told what the others said.

**Evidence:** 378 tests pass, clippy clean. Run live: claude, codex and agy
from one message (19 s); claude leading codex and agy; codex leading claude and
agy; Ctrl-C while helpers ran (1 s, nothing left running); a word told to one
agent was known to the other two.

**Gotchas:**
- A helper's task quotes the whole message, `@` names included. It must go
  through `turn_with` with no jobs, never `turn`, or it starts them again.
- `agent(name)` permission rules matched nothing before; a deny rule for one
  agent was silently ignored. `grants` now covers them.
- The idle limit must not count while a lead waits for helpers
  (`OfferedTools::running`).
- Claude Code asks for our tool by the name `mcp__varuna__agent`. Allowing the
  whole server would also allow a project's own server called `varuna`.
- Not built: typing in the chat while helpers work.

## 2026-12-27 - Effort levels for every model and agent

**Did:** An effort can follow any name: `claude:opus:high`, `codex:low`,
`openai/gpt-6-sol:low` (`backends/effort.rs`). `backends/choices.rs` lists what
a menu can offer: the models behind a source and the levels each one takes.

**Evidence:** 386 tests pass, clippy clean. Run live: claude, codex and agy each
answered with an effort set.

**Gotchas:**
- For Ollama an effort only counts after a tag, because `phi3:medium` is a size.
- `agy models` goes to the network and takes about 6 s. `codex debug models` is
  local and instant.
- An agy name that already holds a level refuses `--effort`, so those lines are
  grouped into one model.
- OpenAI only takes tools together with an effort on the Responses API.

## 2026-12-27 - Sign in with a ChatGPT plan

**Did:** `varuna auth login openai` runs OpenAI's sign-in for open-source and
local apps (`auth/chatgpt.rs`; guide:
https://developers.openai.com/siwc/token-sharing-open-source). It is kept as
`openai/chatgpt` and renewed about every hour, also in the middle of a session.
`varuna auth remove openai/chatgpt` ends it at OpenAI first. Plan calls are
billed as `subscription`, without a price.

**Evidence:** tests against a local fake of OpenAI, and each identity check was
removed once to see a test fail. No real sign-in or model call has been made.

**Gotchas:**
- The plan route refuses `max_output_tokens`, sampling settings and plain
  `tools`. `responses::for_plan` rewrites the finished request, so anything new
  in `responses::body` also reaches the plan; check the guide's list first.
- Each credential gets its own request: a key keeps Chat Completions for older
  models, the login always uses the Responses API. A login is never sent to a
  configured `base_url`.
- A refresh token works once. Renewing runs in its own task, so stopping a turn
  cannot lose the next one.
- `Error::Credential` from the store's `refresh` hook means "gone for good" and
  drops the refresh token. Anything that may pass must be another error.
- `auth/chatgpt_test_key.der` signs test tokens only; it opens nothing.

## 2026-12-27 - One live chat

**Did:** The chat has one live area at the bottom (`cli/chat.rs`): input,
question or list. It replaces rustyline, so the user can type while agents work.
`cli/view.rs` turns the one event stream into lines, `cli/screen.rs` redraws,
`cli/choose.rs` holds the model, effort and login menus, `cli/repl.rs` the
commands. `varuna login` opens the four ways in. New events: `task` and
`checking`. The flow was compared with oh-my-pi, opencode, the DeepSeek harness
and pi-harness; no code or text was taken.

**Evidence:** 509 tests, clippy clean, a review by several agents (all of its
confirmed findings fixed), and tried in real terminals through private tmux servers: turns led by a model and by claude, two agents at once,
plan, review, undo, small windows, resizing, a crash in a tool, a closed window,
an endless flood of output. Vendor sign-ins were only tried with stand-ins.

**Gotchas:**
- `vt100` in the tests does not re-wrap on resize and does not lose the last
  character of a full row as xterm does. Try terminal changes in a real one.
- The engine runs in the same task as the screen. Anything in `Chat::next` that
  never waits starves it, and then Esc does nothing.
- A question takes an answer only after half a second without a key. Without
  that, a sentence ending in "y" approved a command nobody had read.
- Only a panic on the main thread may restore the terminal. The engine catches
  the others and the chat goes on.
- `exit` runs no destructors: every hard exit must go through `cli::quit`, or
  agents keep editing.
- A borrowed terminal (`Chat::lend`) gets the same Ctrl-C as the program in it.
- Only the user's own typed line may start agents. Text from a file, plan, skill
  or review goes through `Engine::follow`, never `Engine::turn`.
- A closed terminal is reported once. After that `Chat::leaving` answers every
  question, so a new loop that waits for the user must look at it.
- A turn that fails takes its message out of the history (`message_dropped`),
  because the chat holds it to be sent again. `rebuild` must do the same.
- Whatever handles `ToolOutput` sees hundreds of megabytes a second in the worst
  case. One `collect` over characters there made Esc take 16 seconds.
- A permission question must show every argument that changes what is allowed
  (`cwd`, `replace_all`, all tasks), and spell characters that cannot be seen.

## 2026-12-27 - The repo moved to a new GitHub account

**Did:** `origin` is now `teerthpurohit21/varuna` (private). The owner can no
longer reach `TeerthPurohit/varuna`, so its pull requests and issues stayed
there. Every branch it had was pushed to the new repo from the local copy.
**Gotcha:** links to the old repo in earlier entries are dead. Several GitHub
accounts are signed in on the owner's machine and another one is active, so
this clone's own git config picks `teerthpurohit21` for `git push`. `gh` itself
still uses the active account.

## 2026-12-27 - September's evidence skills merged into main

**Did:** Merged `feature/evidence-skills-integration` (5 commits that had never
left this machine): `change-review`, `narada-research` and the longer `shani`
in `.agents/skills/`, plus their plan notes.
**Gotcha:** `plan.md` and `VAR-5.md` kept main's text; the branch's versions
describe the removed Python build. `change-review` overlaps with the built-in
`code-review` skill in `assets/skills/`.

## 2026-12-27 - The chat got a new look, and Claude asks through Varuna

**Did:** The owner found the first interface unpolished and asked for
oh-my-pi's way of doing it. Taken from there are ideas only: a centred opening
with one tip, facts and a context gauge set into the border of the box, a band
for the user's words, one frame for a step from its head to its result. The
face, the colours and the words are our own. Claude now asks before each change
through our `approve` MCP tool (`engine/consent.rs`) instead of once at the
start. Several Claude accounts can be listed and picked (`backends/agent/
account.rs`).
**Gotchas:**
- `claude auth status` still says "signed in" for a login that ran out. Look at
  `loginExpiresAt`.
- Claude tells the size of a request with every message and the size of the
  window only in the last `result` (`modelUsage`), so the gauge moves once per
  turn. Codex and Antigravity never say it; their box has a plain line.
- Frames have a bar on the left only. A border on the right breaks in the
  scrollback when the window gets narrower. The band around the user's words
  still does; it is whole again when the window is wide again.
- A refused step is dropped from the view in `View::answered`, because the
  question has said it already. An allowed edit too: the question showed it.
- `git status` for the box runs with `--no-optional-locks`, or a slow one that
  is killed could leave a lock in the user's repository.
- Test a sign-in with `env -u CLAUDE_CONFIG_DIR`: a shell started from Claude
  Code has that set, the owner's does not.

## 2026-12-27 - All built-in skills start by themselves, and no Claude model is typed in

**Did:** The owner expected the built-in skills to start by default. Before, only
`frontend`, `backend` and `code-review` did, and only on the first message of a
chat. Now every message is looked at, all six can start, and each goes to an
agent's conversation once (`Engine::skills_for`, words in `engine/prompt.rs`).
`yama` and `shani` were reworded so that they fit any project and stay quiet on
small changes. Picking another Claude account loads that account's skills. The
four Claude model names in the code are gone: Claude's program is asked.
**Gotchas:**
- Which skills a conversation has is saved in the `delegation` event (`skills`).
  A resumed chat reads it from there. A lost conversation gets all of them again.
- Match only the user's own words. The text of a typed skill mentions everything
  and would start every other skill (`prompt::typed_skill`).
- Claude has no command that lists its models. It tells them to a program that
  connects to it (`greet_claude`): the `initialize` request of its SDK, about
  0.7 s, nothing sent to a model. If that changes, the menu shows only `claude`.
- Models with a key still come from the table in `backends/model/catalog.rs`,
  because their prices are not offered by any vendor's API.

## 2026-12-27 - Ready for npm, not published

**Did:** The owner asked for an easy, modern installation. `npm/` makes the npm
packages the way Codex does it: one name, one ready-made program per system
(`varuna@0.2.0-linux-x64`) and a small starter that picks it. `release.yml`
builds, tests and packs; it publishes only for a tag. The steps for the owner are
in `docs/releasing.md`. `.env.example` now names what Varuna reads; it still
described the Python version.
**Open, for the owner:** the licence (MIT is proposed in `LICENSE`), the npm
account, the name if npm refuses `varuna`, and whether the repository becomes
public. Nothing was published.
**Gotchas:**
- Never publish a locally built program: it holds the home folder's name and needs
  this computer's glibc. The workflow builds with musl.
- No install script: npm 12 does not run them by default. No `curl | sh` and no
  Homebrew yet: both download from GitHub, and that is private.
- `npm trust` expires after two days without a publish.
- `repository` in `Cargo.toml` must be the exact GitHub address, or npm refuses the
  workflow.
- `npx --no varuna --version` prints npm's version. Use `npx --no -- varuna`.

## 2026-12-27 - First run on a Mac

**Did:** The release workflow ran the tests on a Mac for the first time: 523
passed, 4 failed. One was a real gap: after a crash, Varuna could not see an agent
that still worked in a swarm's folder. It now asks `lsof` when there is no `/proc`
(`at_work_in`). The test helpers work on both systems, so no process test is
skipped on a Mac or passes there without checking anything.
**Gotchas:**
- To imitate a Mac on Linux, change `"/proc"` in `backends/agent/process.rs` to a
  folder that does not exist and run the tests.
- macOS has no `setsid` command and no session in `ps`. Tests use `PRINT_SESSION` and
  `SLEEP_IN_OWN_SESSION` from `extend/mod.rs`, which need `python3`.

## 2026-12-27 - Public as varuna-harness

**Did:** At the owner's request the code is public as
`teerthpurohit21/varuna-harness`, with the MIT licence, and that is its name on npm
too. The command is still `varuna`. The history was copied with the private email
addresses of its authors replaced, so every commit has a new number. The old
repository is `teerthpurohit21/varuna-archive`, private.
**Gotchas:**
- Commit numbers in older entries here belong to the archive.
- Never push a branch from before today to `origin`: it carries the old history and
  its addresses. The remote for those is `archive`.
- This clone commits with GitHub's no-reply address (`git config user.email`).
- The files with history, plans and memory are public. Write them for strangers.

## 2026-12-28 - 0.2.0 is on npm

**Did:** The owner approved the first publish. `npm install -g varuna-harness` and
`npx varuna-harness` were tried from npm on Linux x64, and all five packages on npm
have the same bytes as the ones that were packed. The programs come from the
archive's release run, which passed; that code differs from `main` only in the
repository address. The Mac programs were started only by GitHub's machine.
**Open:** `npm trust` (step 3 in `docs/releasing.md`) on the day of the second
release. The release run in the public repository failed only because GitHub had no
free Mac. There is no Windows program yet.
**Gotchas:**
- npm says "published" at once, but it took about 15 minutes until all five could be
  installed, one by one. Until then the installation fails or misses the program.
- npm's cache repeats a "not found" for five minutes. Add `?x=1` to the address of a
  file to look past it.
- Publishing needs a terminal: without one, npm fails with `EOTP` instead of opening
  the browser. `script -qec "node npm/publish.mjs dist/npm" log` gives it one. One
  approval covered all five.
- npm shows an empty `0.0.0-stage` that it made itself. `latest` is 0.2.0.
- Do not compile in `/tmp` here: it is memory, and small.

## 2026-12-28 - Varuna runs on Windows (branch `feature/windows-support`)

**Did:** The plan in `plan.md`: job objects, named pipes, npm's `.cmd` files, Git Bash,
Windows paths in the permission rules, a Windows machine in `ci.yml`, and a
`win32-x64` program in the npm package. The version is 0.3.0 and not published.
The chat was also driven in a real Windows console on GitHub, by a script with
`pywinpty` and a fake model: typing, pasting, a permission question, a command and
leaving. That script is in this branch's history (`.github/console.py`), not in the
tree.
**Gotchas:**
- Windows gives the main thread 1 MB of stack, and the chat crashed on start. `main.rs`
  runs everything on a thread with 8 MB. `ulimit -s 1024` shows such a crash on Linux.
- A file opened for appending only can be neither locked nor shortened there.
- crossterm sends a paste as single keys there; `cli/keys.rs` puts them together. An
  `execute!` stops at the first command Windows does not know, so that one goes last.
- `canonicalize` gives `\\?\C:\...`, which git does not read. Use `workspace::real_path`,
  and `slashed` for a path that a model, git or a command reads.
- Git Bash writes `C:\a` as `/c/a`. Rules read both, see `permissions/shell.rs::native`.
- A rule about `rm` is compared with the program's own name (`shell.rs::program`), so it
  also covers `/bin/rm`, and where the system reads them so, `RM` and `rm.exe`.
- Two processes that share a standard input wait for each other there. Give a helper
  none.
- GitHub deletes the log of a cancelled job. The test step has a time limit instead.
- The Windows tests take about 2 minutes, because git starts slowly there.
- `graphify` is not installed on the Linux computer, so the graph was not updated.

## 2026-12-28 - Everything the review of the whole repository found is fixed (branch `fix/review-findings`)

**Did:** The 32 findings of the review at `91f6ed8`, and what independent reviewers found
in the fixes. Each fix has a test that failed first. The README section "What it refuses"
says what changed for users. Not published.
**Decided on the way:**
- In a folder that is not trusted, `varuna verify` only parses, and says so.
- The yes to a plan is the session event `plan_approved`. `.varuna/plan.md` is ignored.
- An agent that changes a file under a deny rule gets it put back, and its version is
  kept in a checkpoint. That cannot see files git ignores, such as `.env`.
- A spending limit on a model without a known price is said once and does not stop it.
- The chat commands `/mode`, `/details` and `/todos` are gone. They were in no help text.
**Gotchas:**
- After this change a trusted folder that has `.claude/agents`, `.claude/skills`,
  `.claude/commands` or `.codex/rules` needs `varuna trust` once more.
- `permissions/secrets.rs` holds the one list of secret files; `backends/agent/deny.rs`
  hands it to wrapped agents. In Claude's rules `//` is the root of the disk, `Edit(path)`
  covers all its tools that edit, and braces mean nothing.
- Which files a git command prints is not guessed from its words: `permissions/git_files.rs`
  asks git for the names, with a limit of 5 seconds. What it does not know is a question.
  Every word that may be a commit gets `^{commit}`, or git prints a file by its hash.
- Git takes a folder with `HEAD` and `refs` in it for a repository and starts what its `config`
  names. `git_files::repository` makes that a question. Not solved with
  `safe.bareRepository=explicit` for all of `bash`: it breaks projects whose tests use bare
  repositories.
- `Segment.globs` holds the words with an unquoted `*`, `?` or `[`, and `reads::expand` turns
  them into files as bash does. `globset` is no help there: its `?` is one byte, so it misses
  `é`. Compare changes with real bash on random patterns; that found it.
- `Segment.reads` in `permissions/shell.rs` holds the targets of `<`. They are no arguments
  of the program, so do not count them as the folder it searches.
- `check_agent` is the one place that says whether a deny rule covers an agent. Whoever
  picks an agent has to call it.
- `Evidence::rejects` is the one rule for "this check speaks against the change". A check that
  hangs or crashes does, but only a failed test moves on to a stronger model (`escalates`).
- A folder of another repository is empty in an agent's copy, and git does not mention files
  that are put there. `swarm/leftover.rs` looks for them.
- Helpers share the `Purse` of the turn. Only the owner of the turn writes the costs to its
  session (`record_owed`), or they count twice.
- After a crash, undo names the files that changed and stops. `undo <id>` goes back anyway.
- Windows holds a long secret in several entries (`a2#id`, `b2#id`). Older versions cannot
  read those.
- `View` draws the chat and `varuna run`. With `raw` a reply goes to a file as it was written.
- In tests that open a terminal, mark its two ends close-on-exec, or a child of another test
  keeps it open and the test hangs.
- To try things by hand, put harmless stand-ins for `claude`, `codex`, `agy`, `gh` and `ollama`
  first in the PATH. The real ones are easily started by accident.
**Not tried:** Windows and Mac (only GitHub can build those), the real agents, a real
keyring, and typing a hidden key on Windows.

## 2026-12-28 - Tests on a Windows computer that is not GitHub's

**Did:** A first clone on an ordinary Windows account showed 41 failed tests, all with
"A required privilege is not held by the client" (error 1314): Windows makes a symbolic
link only for an administrator or with Developer Mode on, and GitHub's machine is an
administrator. `workspace::can_link` now finds that out once. A test that needs a link
leaves when it says no, and one line after the run says so. The setup of the permission
tests makes its two links only when it can, so the tests that do not need them run in
full. The README says what a Windows build needs.
**Gotchas:**
- A test that left this way counts as passed: Rust cannot say "skipped" while a test runs.
  With `CI` set, a refused link is a failure instead, so GitHub never leaves one out.
- The line is written to stderr directly. `eprintln!` is hidden when a test passes.
- Three permission tests need the link `src/innocent` without naming it: `grep -R K src`
  and `cat src/inno*` reach `.env` through it.
- Not part of this, and red on GitHub's Windows machine at `59f5f5c` too: four helpers in
  `swarm/loss_tests.rs` are unused there, which stops `cargo clippy`, and
  `a_denial_sees_through_wrappers_and_shortened_flags` fails: `find <temporary folder>
  -delete` is refused there. Why was not looked into.
- On this computer only: `mcp::client::tests::timeout_notifies_and_drop_kills_the_group`
  runs out of time. `python3` is the Microsoft Store's starter here. Not looked into.
## 2026-12-28 - The review fixes on Windows

**Did:** Pushed the review fixes to `main`. The first run on Windows failed twice, both times
in the tests: helpers that only Unix tests use, and a native path in a `bash` command.
**Gotchas:**
- In a test, write a path into a command with `slashed`. Bash drops the backslashes of an
  unquoted `C:\Users\x`, so the command names another place, and some tests pass by luck.
- `cargo test` stops after the first test program that fails. GitHub now uses `--no-fail-fast`,
  because `tests/start.rs` was not run at all.
- Windows writes the text of an error in the user's language. Recognise it by its number, as
  `says_closed_pipe` does.
- Windows can be checked on Linux: `cargo-zigbuild` for `x86_64-pc-windows-gnu` compiles and
  lints, and Wine runs the tests that need no Git.

## 2026-12-28 - Narada for Rust: the plan and the shared address check

**Did:** Rewrote `narada_plan.md` for the Rust build and recorded the decision and the
spec: a native retrieval tier by default, Crawl4AI as an optional container. Moved the
address check out of `tools/fetch.rs` into `research/preflight.rs`, so that the three
Narada tools and `fetch` share one. Nothing else of Narada exists yet.
**Why:** The plan of 2026-09-07 installed Crawl4AI as a Python extra, which one Rust
binary cannot do.
**Gotchas:**
- `Preflight::vetted` refuses a name when any one of its addresses is inward, and when
  it has none. Do not relax it to "any public address": that is how a name is turned
  around after the check.
- `Stopped::Unreachable` is the only case where `fetch` adds its hint about a proxy.
  A refusal by policy must stay `Stopped::Refused`, or the hint sends the model to `curl`.
- The Crawl4AI container cannot use this check. Its network profile has to enforce the
  same rules.
**Not tried:** On this Windows machine 41 tests fail because it may not create symlinks
(error 1314), and `mcp::client::tests::timeout_notifies_and_drop_kills_the_group` timed
out. Neither touches this change; the `research::` and `tools::fetch` tests pass.

## 2026-12-28 - Narada: `fetch` on the native tier

**Did:** `fetch` now reads a page through `research::retrieve` and returns Markdown with
its links, not flat text. Its result data names the outcome, the tier, the title, both
addresses and the time. Manvi chose to keep the one tool under the name `fetch`.
**Why:** A research answer is cited by its links, and an evaluation has to count kinds
of failure without reading prose.
**Gotchas:**
- A failed fetch is now `Ok` with `is_error` and `data.outcome` (`refused`,
  `unreachable`, `timed_out`, `not_text`, `too_many_redirects`, `http_error`). Only a bad
  address and a cancel are still `Err`. Do not match on the text.
- `research/markdown.rs` works with patterns, not a parser. Code blocks and link
  addresses are taken out first and put back last (`Kept`), so no later pass rewrites
  them. The mark is a NUL, which is removed from what a page sent.
- There is no `Retriever` trait yet, on purpose: the rules forbid a trait with one
  implementation. It arrives with the Crawl4AI tier. `Tier` has one variant for the same
  reason.
- `web_search` and its tests are not written: they wait for the answers about SearXNG.
**Not tried:** A real site. Every test uses a local fake server. The 42 failures on this
Windows machine are the same tests as before the change.

## 2026-12-28 - The Mac programs come from an Intel Mac

**Did:** `feature/windows-support` is merged. The release workflow uses `macos-26-intel`.
The trial run passed with it: 541 tests on the Mac, all five programs built, and the
package installed on Linux and Windows. Nothing was published.
**Open:** The program for Apple chips is built and signed there, but not started. Start
it on a Mac with an Apple chip before publishing 0.3.0.
**Gotchas:**
- `macos-latest`, `macos-26`, `macos-15` and `macos-15-intel` never started in this
  public repository: GitHub cancelled them after 15 minutes with no step run. In the
  private archive `macos-latest` started within seconds. The cause is not known. To see
  what starts today, run one tiny job per type.
- The Intel Mac needs 18 minutes, 14 of them to build. That is not a hang.

## 2026-12-29 - Narada: `web_search` through SearXNG

**Did:** Added the `web_search` tool, the `[research]` section of the config with
`searxng`, and `research/search.rs`, which asks a SearXNG instance for JSON and returns
ranked hits. Manvi has no instance, so it was built against a stand-in server.
**Why:** Discovery has to come from a real index that the operator chose. A search
engine's page is never scraped.
**Gotchas:**
- The configured endpoint may be on this machine or a private network
  (`Preflight::operator_endpoint`), but never link-local: that is where a cloud keeps its
  credentials. Only `SearxNg` uses that gate, and it asks one address and follows no
  redirect. Do not hand that gate to anything that takes an address from a model.
- An untrusted project cannot set `research.searxng` (`tighten` in `config.rs` ignores
  it). Keep it that way: it is an address that skips the public-only check.
- Without a provider `web_search` is an error with `outcome = unavailable`, not an empty
  list. "Could not find out" must not read as "nothing found".
- A hit whose address is not plain http(s) is left out and counted in `dropped`.
- There is no `SearchProvider` trait yet: one implementation. It arrives with provider
  grounding.
- `tools::builtin` now takes the research config too.
- Deny rules and Claude-format hooks know `web_search` as `WebSearch`.
**Not tried:** A real SearXNG. That 403 means "JSON output is off" comes from its
documentation as I remember it, not from a run.

## 2026-12-29 - A project that came from elsewhere could start programs, write outside itself and send out private files

**Did:** Four holes closed. (1) Git starts programs that a repository names in its
settings (`core.fsmonitor`, filters, hooks, `diff.external` and more), also for
`git status`. A read command that would do that is now a question
(`permissions/git_config.rs`). (2) `.varuna/` could contain links to the user's own files.
Everything that writes there goes through `src/state.rs`, which refuses them. (3) A clone
could bring its own `.varuna/checkpoints`, whose settings started a program at the first
accepted edit. `checkpoint.rs` accepts only settings that `git init` writes. (4) `CLAUDE.md`,
`AGENTS.md` or `VARUNA.md` could be a link to a key of the user or to
`/proc/self/environ`, and what it held went to the model's provider with the first
message. `engine/prompt.rs` now asks the rules of the `read` tool first and says what it
leaves out. A session file that is a link is listed without being read.
**Why:** Shani's reviews. A plain `git clone` was enough for (2), (3) and (4), an unpacked
or copied folder for (1).
**Gotchas:**
- `git_config.rs` is a list of harmless settings. What is not on it is a question. Never
  turn it around into a list of dangerous ones: git gets new ones.
- A rule in the user's settings does not answer this question, because it is older than
  what the folder holds. Only a yes in this chat does. `Policy::rule_for` therefore names
  no rule in a run that cannot ask.
- Never write below `.varuna/` with `std::fs` directly. Use `state::folder`,
  `state::write` or `state::check`.
- Text of a project that goes into the prompt without a tool call has passed no permission
  check. Whoever adds such a text asks `Policy::decide` for `read` first.
- People with filters of their own in the repository (`git-crypt`, `nbstripout`) are asked
  once in every chat. The way out is their own `~/.gitconfig`.
**Checked:** 72 attacks with prepared repositories on the real program, in the Ask and Plan
modes: none started anything, and an ordinary repository is still read without a question.
Twelve projects with links to private files, with the requests recorded that the model got:
six sent something out before, none does now.

## 2026-12-29 - A chat as good as opencode's, and every agent asks

**Did:** The chat is a full window of its own: the input stays at the bottom, the talk scrolls above, answers appear while
they are written (`src/cli/{chat,panel,page,view,screen}.rs`). Questions are answered with the arrow keys and Enter: once,
always, no with words. Claude and Codex ask through the same panel as our own models; Codex runs through `codex app-server`
(`src/backends/agent/codex/`). 22 model providers through opencode's library `opencode-ai`, pinned, behind `ModelBackend`.
Somebody who has no agent installed is led to a first answer. `/undo` and `/redo` take whole messages back. A message can be
written while work goes on. `!command`, `/btw`, `/editor`, line ranges after `@file` and a list of all actions are in the box.
The chat says when a newer version is out. Pictures reach models that can see. A lost network is waited out. A failed check says whether it
failed before the change too, from a run on a copy of the project.
**Why:** The owner's wish of 2026-12-28 and 2026-12-29: opencode is the baseline, no shortcuts.
**Gotchas:**
- "Failed before" is a claim and needs proof. Without it the answer is "unclear", and `varuna run` then ends with an error.
  What the chat broke stays its own until it was repaired once (`src/verify/history.rs`), also after `--continue`.
- `Tool::check` runs before anybody is asked: a write that would be refused anyway is never a question. A new tool that can
  fail on its arguments belongs there.
- Changes of a team are written down BEFORE the checks run. Else a session that ends in the middle makes them look like the user's.
- An agent's text is not ours. What it says goes into the question set apart, and the command stands before its reason.
- An agent keeps its own conversation. After `/undo` it starts a new one, because nothing can be taken back in the old one.
- Codex leaves empty `.git`, `.agents`, `.aws` and `.codex` in folders it may write. `src/process/placeholders.rs` removes only those
  that it made.
- `opencode-ai` 0.1 changes its interface: do not loosen the pin without running the format tests.
- Two branches that merge without a conflict can still not fit. Compile the merged result before anything else, and look at cargo's
  own exit code: an `echo` behind it says 0.
- Git is only run where the `.git` belongs to these files (`src/vcs/git/checkout.rs`). A folder that came from elsewhere can name
  another one in its settings, and `varuna review` or codex then read that.
- `crossterm` 0.29 reads without end when the terminal is gone. `src/cli/keys.rs` looks for that itself.
- The trust check runs git, and git asks about trust: `run_untrusted_now` keeps that from going round for ever.
- Our tests once wrote to the owner's real clipboard. `clipboard::copy` does nothing in tests. Whatever reaches out of the process
  needs the same guard.
**Checked:** 1,659 library and 84 start tests, 16 against the real codex with a made-up model, clippy and fmt. On the program itself:
0 leaks, 0 of the prepared attacks worked, and it ended 25 of 25 times when its terminal was closed. Not tried: real accounts and
providers, Windows, Mac.

## 2026-12-29 - Commands in the background, pictures in the message box, and what GitHub's computers showed

**Did:** A command that takes long goes on in the background (`src/tools/background.rs`), the model hears when it ends, and
nothing of it outlives Varuna, also after `kill -9` (`src/process/guard.rs`). Pictures and PDFs can be dropped on the box, pasted
as a path or named with `@` (`src/cli/attach.rs`, `src/files.rs`, `src/engine/media.rs`). A failure in a new file is the change's
also when the checking script was not there before and its shell ended with 2 instead of 127 (`Before::but_later`).
**Why:** Gaps 4 and 5 of the comparison with opencode. The last one: the first run on GitHub failed.
**Gotchas:**
- `sh missing.sh` ends with 127 in bash and with 2 in dash, which is `sh` on Ubuntu and Debian. Python and Perl also say 2. A test
  that needs one of them has to say `exit 127` itself.
- GitHub's computers have no name and address for git. A test that commits sets them in its own repository. To see it here, run
  the tests with `GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null`.
- `if cfg!(unix)` still compiles what is in it on Windows. `std::os::unix` needs `#[cfg(unix)]`.
- An open question covers the bar at the bottom, so nothing there can be waited for meanwhile. In it a letter selects and Enter
  says it.
- An empty input goes on with the work after a command has ended. Whatever a turn does with what the user typed has to pass that by.

## 2026-12-29 - Windows: two holes closed, and what 105 failed tests were about

**Did:** On Windows, a search of Claude with `\` in its pattern is judged by the folder that it reads (`one_way` in
`src/backends/agent/approve.rs`), a dropped or named file on another computer is never looked at (`src/cli/attach.rs`,
`src/cli/dropped.rs`), a git setting that begins with `/` is a question (`place` in `src/permissions/git_config.rs`), and the same
files get the same fingerprint however they were named (`src/verify/untracked.rs`).
**Why:** The build of 0.4.0 stopped at its tests on Windows. Most failures were tests that expect the paths of Linux.
**Gotchas:**
- Windows has no guard for a check on a copy (`src/verify/guard.rs`), so a failed check is "unclear" there and never `Failed`: the
  model is asked once, and nothing escalates. 80 tests that need the guard are ignored there with that reason. A guard for Windows
  would bring them back.
- `canonicalize()` gives `\\?\C:\...` and GitHub's temporary folder has a short name (`RUNNER~1`): tests take `real_path`, and
  `slashed` for whatever goes into a command or a rule.
- A check that nothing on another computer is touched has to come before the first look at the path (`workspace::elsewhere`).
- `AS_ON_WINDOWS` lets a test on Linux take the rules of Windows. It changes the rules, not the separators of `Path`.

## 2026-12-29 - Merged teams without git, media slices (4/6/7), `/compact`, and `agy acp`

**Did:** Merged four feature branches onto local `main` one by one:
1. `feature/teams-without-git` (`2efefc6`): teams work in folders without `.git` via `permissions/lent.rs` and `swarm/source.rs`. Preserved `Checkout::of` in `backends/agent::trace_dir`, fixed `Result<_>` annotation in `swarm/team.rs`, and updated `several_agents_work_in_a_folder_without_git` + `tests/start/begin.rs` for missing `git` on `PATH`.
2. `wip/models-slices` (`03d6b4d..12cea52`, `e7de41c`): clipboard image paste (`cli/copied.rs`), ACP/MCP media, and agent enclosures (`Delegation::enclosed`). Added `Workspace::allow_read` / `resolve_read` (used only by `Read`, still gated by `Policy::decide` and `elsewhere`) and `ModelWorker` enclosure allow-rules so helpers can read user-attached blobs outside their copy directory.
3. `feature/undo-and-compact` (`3d9caf7`): `/compact`, background summary pre-writing (`engine/ahead.rs`), structured handoff (`summary.rs`, `facts.rs`, `size.rs`, `shorten.rs`). Unified `Engine::settle` to settle both background summaries (`settle_ahead`) and `/btw` side questions (`settle_aside`), preserved `Message::User { text, attachments }`, `own` attachments on `context_reset`, and `renew_instructions()`.
4. `wip/agy-acp` (`e76c864`): `agy acp` protocol support (`backends/agent/agy/`, `question.rs`, `stage.rs`, `process/scrap.rs`). Kept Codex's hardened `codex/ask.rs` (`close_secrets`, `holds`, `says`, `Barred`) intact while sharing `Field`/`Form`/`unshown` from `question.rs`, and kept `DelegateAccess::Ask` bound to the live shared chat mode in `backends::agent::with_access`.
**Why:** Requested by the owner to integrate all four remaining feature branches onto `main`.
**Gotchas:**
- `backends::agent::with_access` must return `consent.policy` unchanged for `DelegateAccess::Ask` (do not call `.in_mode(...)`, which detaches from the live chat mode so mid-turn `Mode::Plan` stops propagating).
- `Engine::settle` settles both `ahead` (summaries) and `aside` (`/btw`); both modules had originally claimed the name `settle`.
- `Workspace::resolve_read` only relaxes the workspace jail for exact canonical paths explicitly added via `Workspace::allow_read` (user-attached blobs for helpers), never for writes or network paths.
- Pre-existing unfinished failures from `3eefc71` (`Merge formatting after an edit, the reasons of undo and a half-typed message at a question`) still remain untouched on `main`: `cli::chat::tests::enter_answers_nothing_when_the_question_came_in_the_middle_of_a_message` (hangs), `cli::question::tests::every_kind_of_rule_is_spelled_out`, `engine::beside_tests::each_file_that_stays_has_its_own_reason`, `engine::tests::undo_names_the_files_it_could_not_save`, and `tests/start/format::a_formatter_runs_after_an_edit_and_only_in_a_folder_that_is_trusted`.
**Checked:** `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` (clean), full `cargo test --lib` (1,887 passed including `plan_only_holds_an_agent_that_asks_and_names_one_that_was_told_before`; only the 3 pre-existing `3eefc71` failures + 1 skipped hang remain), and `cargo test --test start` (94 passed; only the 1 pre-existing `3eefc71` `format.rs` failure remains). Nothing pushed.

## 2026-12-29 - Ported remaining `/compact` attachment & instruction-news work, removed `feature/undo-and-compact` and `archive-main`

**Did:** Ported the remaining uncommitted `/compact` work from `.worktrees/fair-checks` (`feature/undo-and-compact`) onto `main`:
- User-attached files survive `/compact` up to `Room::files()` (`src/engine/facts.rs` `attached_before`, `src/engine/size.rs`, `src/engine/shorten.rs`, `src/engine/media.rs` `tell_gone` and `places`-based `gather`, `src/engine/model.rs`, `src/engine/aside.rs`).
- Instruction news beside a summary keeps message indices aligned across replay/restart (`src/engine/mod.rs` `replay`, `src/engine/past.rs`, `src/engine/size.rs` `Measured::earlier_by`, `src/engine/instructions.rs` `take_in`).
- Added the 6 new `engine::shorten_tests`, `engine::context::tests::a_picture_in_the_last_step_stays_and_the_text_beside_it_is_cut`, and `cli::recall::tests::a_chat_that_was_shortened_still_shows_all_of_it_and_where_that_was`.
- Removed `.worktrees/fair-checks` and deleted local branches `feature/undo-and-compact` and `archive-main`.
**Why:** Complete the `feature/undo-and-compact` merge onto `main`, push to `origin/main`, and clean up the requested local branches.
**Gotchas:**
- `Past::of` must not strip `instructions::is_news` events before `replay`: `context_reset`'s `kept` counts from the end of `messages`, so `replay` keeps empty placeholders until after `context_reset` and then removes them while shifting `measured.messages` via `earlier_by`.
- `attached_before` excludes files already in `stays`; in `what_the_user_attached_goes_on_as_far_as_there_is_room_and_can_be_seen_again`, reading `second.pdf` back puts it in `stays` until another turn scrolls it out.
**Checked:** `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and 123 tests across `engine::shorten_tests`, `engine::media`, `engine::context`, `engine::instructions`, `engine::aside`, `engine::steer`, and `cli::recall` — all passing with 0 failures.

## 2026-12-29 - What kept 0.4.0 from its release: a pipe, `ps` on a Mac, and tests that knew one computer

**Did:** The guard of a check on a copy opens what is around the copy with `libc::open` (`name` in `src/verify/guard.rs`). On a Mac the
list of processes comes from the system (`src/process/mac.rs`) and no longer from `ps`. Undo names its files in order. Tests no longer read
the skills of whoever runs them (`SkillSet::discover`), and expect the paths of Windows and of a Mac.
**Why:** The static Linux program that npm gets hung in every check on a copy, and `ci` was red on every system.
**Gotchas:**
- With musl `O_ACCMODE` has `O_PATH` in it, and `OpenOptions::custom_flags` takes `O_ACCMODE` out. So `custom_flags(O_PATH)` opens the file
  itself there, and a named pipe waits for its other end for ever. GitHub's computers have such pipes in `/tmp`, this one has not. To see it
  here: `mkfifo` in a folder, and that folder as `TMPDIR` for the musl tests.
- `group.look()` runs four times a second in the loop that carries a conversation, so it must not start a program or wait for one.
- The size of the prompt depends on which agents are installed. A test about how full the window is needs room for that: run it also
  with `env -i HOME=<empty folder> PATH=/usr/bin:/bin`. That home must not be in `/tmp`, or `/tmp` counts as the user's own folder.
- A test that hangs hides why the others failed: GitHub ends the step before the reasons are printed.
- GitHub often has no Mac. A job that gets none within 15 minutes is "cancelled", which says nothing about the code.
