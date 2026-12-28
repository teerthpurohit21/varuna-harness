# Decisions Log

Append-only. Records nontrivial architectural choices: the decision, the
rationale, and the alternatives considered. Never rewritten — if a past
decision is later reversed, append a new entry explaining the reversal
rather than editing the old one out. Routes through user approval before
being written, since each entry represents a new call, not a reflection
of already-accepted work.

---

## Bundle default coding standards into Varuna itself — 2026-09-04

**Decision:** Varuna ships a built-in, versioned default standards pack
(naming, comments, formatting, error handling, testing, class/module
design, boundary-wrapping) that its own verify step applies automatically
to any project it operates on, including its own source. A target
project's explicit conventions (linter config, existing style guide)
always override the bundled defaults on conflict.

**Rationale:** The build plan's core thesis is that scaffolding — not
model strength — carries reliability. Coding standards are exactly the
kind of scaffolding that shouldn't depend on a user remembering to set
them up per project; baking in sane defaults means Varuna produces
consistent, reviewable diffs from the first run on any repo, with zero
setup cost, while still respecting a project that already has its own
conventions. It also lets Varuna practice what it enforces: holding its
own codebase to the same bundled pack keeps the meta-level (the tool)
honest about the object-level (the code it asks others to write).

**Alternatives considered:**
- *No built-in standards, defer entirely to project config.* Rejected —
  leaves a fresh or under-configured repo with no verification floor at
  all, which undercuts the "mandatory verification" pillar of the bet.
- *Hard-code standards specifically for Python.* Rejected — Varuna is
  explicitly multi-backend and not scoped to one target language;
  Python-only defaults would need a rewrite the moment Varuna is used
  on a non-Python repo.
- *Let each backend's own model judgment substitute for explicit
  standards.* Rejected — inconsistent across backends and defeats the
  point of verification being deterministic enough to gate an approval
  step rather than being another probabilistic judgment call.

---

The ten entries below were all made during the 2026-09-05 v1 scope
expansion (see `memory.md` and the seven `specifications.md` entries of the
same date). They are recorded separately rather than as one entry because
each is independently reversible and each has its own alternatives.

---

## Content-anchored hunks replace unified diff as the edit path — 2026-09-05

**Decision:** Edits apply as hunks anchored by a hash of the lines they
replace, not by line number, with a defined fallback ladder: exact anchor
match → whitespace-normalised match → unique-substring match → fuzzy match
above a similarity threshold surfaced for approval → rejection with the
surrounding anchor context returned for a retry. `git apply` is retained
only for patches that genuinely arrive as diffs (a PR, a mailed patch) and
is no longer the primary edit mechanism.

**Rationale:** v0 specified unified diff plus `git apply`, which fails hard
on any line-number or whitespace drift. Drift is precisely what a weaker
model produces, so the cheapest backend would fail at the *mechanical*
step for reasons unrelated to whether it understood the task — and the
escalation policy would then promote it, spending the expensive model on a
patch-format problem. That directly attacks the project's thesis at its
weakest point. Anchoring removes the failure mode rather than escalating
past it, and only the last rung of the ladder costs a round trip.

**Alternatives considered:**
- *Keep unified diff, retry on failure.* Rejected — retries on a drifted
  diff usually reproduce the drift, and each retry is a full model call.
- *Full-file rewrites.* Rejected — token cost scales with file size rather
  than change size, and it destroys reviewability of the diff, which the
  approval gate depends on.
- *Line-number diffs with a fuzz window (`patch -l` style).* Rejected — a
  fuzz window is a silent-misapplication risk in exactly the cases where
  it appears to help; hash anchors fail loudly instead.

---

## LSP is a core dependency, not an optional integration — 2026-09-05

**Decision:** Varuna spawns and maintains long-lived language servers over
LSP JSON-RPC, resolved by stack detection, and runs diagnostics on changed
files after every edit as rung 2 of the verify ladder. Where no server is
installed, the system degrades to a tree-sitter symbol index and reports
the rung as skipped — never as passed.

**Rationale:** This is the cheapest deterministic correctness signal
available. Undefined names, wrong arity, type mismatches and unresolved
imports are exactly the class of error a weak model makes and a strong one
does not, and LSP catches them in milliseconds, at near-zero token cost,
before a test runs or a diff is shown. Every other verification rung is
slower and most are noisier. If any single mechanism closes the weak-versus-
strong gap this project is betting on, this is the leading candidate — so
it belongs in the core, not behind a flag.

**Alternatives considered:**
- *Rely on the test suite for all correctness signal.* Rejected — too slow
  to run per edit, and it reports consequences rather than causes.
- *Language-specific linters only.* Rejected — linters do not resolve
  symbols across files, so they miss the import and arity errors that
  matter most, and they give nothing for navigation or rename.
- *Ship LSP as an optional extra.* Rejected — an optional cheap
  verification rung will be off in exactly the environments where the
  weak-model bet most needs it.

---

## Recovery is a separate subsystem from escalation — 2026-09-05

**Decision:** Limit and transport failures — context overflow, output
truncation, rate limits, 5xx — walk a *recovery* ladder on the same
backend and never trigger escalation. Only a repeated verify failure (two
consecutive on one step) escalates to a stronger tier. Every automatic
recovery is counted, capped and circuit-broken, and a tripped breaker is
reported rather than silently retried.

**Rationale:** These are different kinds of failure and conflating them is
expensive twice over. A context overflow is a budgeting problem; solving it
by paying for a stronger model buys reasoning that was never the
constraint. Worse, it inflates the measured escalation rate — the single
number this project exists to drive down — with events that have nothing
to do with model capability, which would make the central claim
unfalsifiable. The counters and breakers exist because the characteristic
failure of an automatic recovery system is the loop: compact, still too
long, compact again, at full API cost, forever.

**Alternatives considered:**
- *One unified retry-and-escalate path.* Rejected for the metric-corruption
  reason above; it is simpler code and a strictly worse experiment.
- *Surface limit errors to the user immediately.* Rejected — most are
  recoverable without human input, and interrupting a long run for a
  budgeting problem the harness can solve is poor use of attention.
- *Unbounded automatic recovery.* Rejected — this is the documented way
  agent runs turn into unexplained bills.

---

## Permission decisions are three-valued — 2026-09-05

**Decision:** Every mutating tool call resolves to `allow`, `deny`, or
`ask` before execution. `ask` never auto-escalates to `allow` — not on
retry, not on timeout, not because the model justified it. `deny` is sticky
for that call, so a rephrased re-request does not get a different answer.
Rules match on tool plus argument pattern, layered global → project →
session, with deny winning over allow.

**Rationale:** A boolean permission model has no way to represent "the
system has determined it should not decide this alone", so that case
collapses into a default — and the default is always eventually `allow`,
because that is the value that lets work continue. Making `ask` a
first-class result is what separates capability from authority: the model
proposes an action, the runtime authorises it, and understanding the
user's intent is never the same thing as being authorised to act on it.
Stickiness on `deny` closes the obvious hole, which is re-asking until the
phrasing happens to miss the rule.

**Alternatives considered:**
- *Boolean allow/deny with a separate confirmation prompt.* Rejected — the
  prompt then lives outside the permission model, so it cannot be
  expressed as a rule, cached, or reasoned about in non-interactive mode.
- *Trust the approval gate alone.* Rejected — an approval gate answers "did
  a human see this?", which stops being a real control the moment approval
  becomes habitual, and answers nothing at all in headless runs.

---

## Autonomous mode requires an execution sandbox — 2026-09-05

**Decision:** Three permission modes ship: `ask` (default), `auto-edit`
(edits inside the project root apply silently; shell, network and
out-of-root access still prompt), and `autonomous` (no prompts).
`autonomous` is available **only** when a container execution profile is
active — Docker or a devcontainer, repo mounted, no host credentials,
network egress default-deny with an allowlist. It is not exposed as a bare
flag.

**Rationale:** The other isolation layers are honest about what they are:
a path jail and a command allowlist prevent accidents but are not security
boundaries, because `bash` can reach anything the user can. That is
acceptable with a human at the keyboard and unacceptable without one — an
unattended agent on a developer machine with ambient cloud credentials is
a different risk class, and the untrusted-content surface (issues, CI logs,
MCP servers) is exactly the path an attacker would use to reach it. The
container profile is the only layer that actually holds, and it pays for
itself twice because the benchmark runs need the same reproducible
substrate.

**Alternatives considered:**
- *Ship `autonomous` as an unguarded flag with a warning.* Rejected — the
  warning is read once and the flag is used forever; this is the design
  that produces the incident.
- *OS-level sandboxing instead of containers.* Rejected as the primary
  mechanism — it is per-platform, and the Windows story in particular is
  weak (this is now an open item in the plan).
- *No autonomous mode at all.* Rejected — CI and benchmark runs need it,
  and refusing to ship it just means users reach for `--yes` wrappers that
  are worse.

---

## GitHub sits behind a `forge` interface — 2026-09-05

**Decision:** Pull requests, issues, checks and code search are reached
through a `forge` interface, with GitHub as its first implementation via
the `gh` CLI. Auth wraps the vendor's already-authenticated CLI rather than
reimplementing OAuth, falling back to a token from the environment in CI.

**Rationale:** This is the adapter discipline the project already applies
to backends, applied to the other external system Varuna depends on. The
cost is one indirection now; the alternative cost is a rewrite when GitLab
or Bitbucket is needed, at which point forge calls will be scattered
through the commit, review and escalation paths. Wrapping `gh` rather than
reimplementing its auth follows the same reasoning already recorded for
`claude`/`codex`/`agy`: vendor OAuth flows change internally and break
silently, and the official CLI is less code and more durable.

**Alternatives considered:**
- *Call `gh` directly from the commit and review code.* Rejected — cheaper
  today, and it hardcodes GitHub into paths that have nothing to do with
  hosting.
- *Use the GitHub REST/GraphQL API with our own token handling.* Rejected —
  reintroduces the credential-storage problem that wrapping the CLI exists
  to avoid.

---

## Adopt existing skill, hook and command formats rather than invent them — 2026-09-05

**Decision:** Varuna's skill format is compatible with the Claude Code
skill format (`SKILL.md` plus progressive disclosure); hooks use the same
lifecycle event names and stdin/stdout contract; slash commands are
markdown with frontmatter under `.varuna/commands/`, and `.claude/commands/`
definitions are read unmodified. The existing marketplace manifest format
is reused. On first run in a repo, MCP declarations, rules and instruction
files are imported from `.mcp.json`, `.claude`, `.cursor`, `.vscode`,
`.gemini` and `.codex`.

**Rationale:** Every hour spent designing a bespoke format is an hour not
spent on the verify ladder, and it produces something strictly worse than
the format that already has content published for it. Compatibility means
Superpowers and every other published skill pack works on day one, and a
repo already carrying a `CLAUDE.md` is already configured. This is the
cheapest available differentiator: Varuna becomes the agent that runs
everyone else's configuration on any backend, which is a genuine advantage
over a single-vendor tool and costs a parser rather than an ecosystem. It
is also what makes the auto-provisioning layer in the plan possible at all
— that layer assumes an existing marketplace format.

**Alternatives considered:**
- *Design a native format tuned to Varuna's own needs.* Rejected — the
  marginal fit is small and the ecosystem cost is total.
- *Support both a native and an imported format.* Rejected — two formats
  means two parsers, two sets of documentation, and drift between them.

**Open risk:** this couples Varuna to formats it does not control. If they
change incompatibly, the import layer absorbs the change — that is an
accepted maintenance cost, not an unforeseen one.

---

## Varuna ships as an MCP server as well as a client — 2026-09-05

**Decision:** `varuna mcp serve` exposes Varuna's own tool surface — the
anchored editor, repo map, verify ladder, forge layer — as an MCP server,
alongside the client that consumes third-party servers.

**Rationale:** The normalizer makes this cheap: `ToolCall` already exists
as an internal contract, so exposing it outward is largely a transport.
The payoff is that Varuna becomes usable *inside* the ecosystem rather
than only as a replacement for it — Claude Code, Cursor or Zed can drive
its editor and verify ladder, which is a low-friction way for the work to
be used before anyone adopts the CLI wholesale. Bidirectional support is
also what "MCP compatible" should mean; client-only is the weaker half.

**Alternatives considered:**
- *Client only.* Rejected — it forfeits the cheapest available
  distribution path for a small amount of transport code.
- *Server only, dropping the CLI.* Not seriously considered; the CLI is
  the product and the benchmark target.

---

## Instrumentation ships in phase 1 — 2026-09-05

**Decision:** Full trajectory logging — turns, tool calls and results,
tokens with cache hit rates, latency, cost, verify results by rung,
escalation events, approvals and rejections — is built in phase 1 and
written to the session database, exportable to JSONL. The structured
output mode (`--output-format json`) ships in phase 1 for the same reason.
The frozen regression suite and the first ablations start in phase 2.

**Rationale:** v0 placed all evaluation work in its final phase. The
problem is not effort ordering but that the data cannot be reconstructed
afterwards: a benchmark claim needs history to compare against, and a
harness-versus-model attribution is impossible once the runs are gone. The
project's central claim is a *measurement* claim, so the measurement
apparatus is part of the thing being built, not a reporting step appended
to it. The structured output mode is the same argument wearing a different
hat — the benchmark adapters drive it, and retrofitting it later means
re-plumbing every result type.

**Alternatives considered:**
- *Add logging when the benchmark phase starts.* Rejected — no historical
  baseline, and the first ablation would be the first time the harness is
  measured at all.
- *Log to files and parse later.* Rejected — the session database already
  exists for resume; a second store would drift from it.

---

## Named non-goals for the tool surface — 2026-09-05

**Decision:** Not built, and recorded as decided rather than deferred:
desktop/GUI control, text-to-speech, image generation, and an in-process
shell reimplementation. Browser automation is reached through an MCP
server rather than built in.

**Rationale:** Each of these exists in at least one comparable tool, so the
absence would otherwise read as an oversight and get re-proposed every few
sessions. None of them moves either target benchmark, and none serves the
thesis — they widen the surface and the maintenance burden while the
mechanisms that carry the bet (verification, recovery, cross-review) are
still unbuilt. Browser automation is the one with a real use case, and the
extensibility layer is the correct home for it precisely because that layer
exists: anything not core to writing and verifying code should arrive as an
MCP server, which is also the test of whether that layer is good enough.

**Alternatives considered:**
- *Leave the list unstated and decide case by case.* Rejected — that is how
  scope grows without anyone deciding to grow it.
- *Build browser automation natively for reliability.* Rejected for now —
  if the MCP route proves inadequate in practice, that is new information
  and warrants a new entry reversing this one.

---

## Stay Python; defer any native extension to a measurement — 2026-09-05

**Decision:** Varuna remains Python end to end. No Rust core, no Rust/Python
split, and no R in the runtime. Startup latency — the most-felt performance
number in a CLI — is addressed as a packaging problem: ship PyInstaller
`--onedir` rather than `--onefile`, import the backend adapters (and the LSP,
MCP and forge layers) lazily behind the `ToolCall` boundary, and treat cold
start as a tracked metric. Nuitka is a fallback only against a measurement.
If phase-2 profiling shows repo-map construction or the gitignore-aware walk
is genuinely the bottleneck, a single native extension for that one
computation may be added then, with a pure-Python fallback so a source
install never requires a second toolchain.

**Rationale:** An agent loop is I/O-bound. Nearly all wall-clock is spent
waiting on model APIs, subprocesses and language servers, so a faster host
language does not move the number that matters. The comparable Rust
harnesses spend their performance budget on running everything in-process —
their own shell, coreutils, PTY, search — which is a large ongoing cost on
the axis this project explicitly is not competing on. The thesis is that
scaffolding beats model strength; nothing in it is bottlenecked on execution
speed, and spending the build budget on a rewrite would starve the
mechanisms that actually carry the bet. The CPU-bound work that does exist
is already handled at process boundaries rather than language boundaries: a
bundled `ripgrep`, tree-sitter's native bindings, a native token counter.
Python also has materially better SDK coverage for the model providers and
for MCP, which the multi-backend design depends on.

The startup point is worth separating out because it is commonly
misattributed: `--onefile` extracts the entire bundle to a temp directory on
every invocation, and that extraction — not computation — is the dominant
cost. Native code would not fix it. Naming the real cause prevents a
performance complaint from being answered with a rewrite.

**Alternatives considered:**
- *Python core plus a PyO3 crate for the repo walk, repo map and anchor
  matching.* Rejected **for now, not on principle** — it is the
  proportionate answer if profiling justifies it, and the open item in the
  plan exists to revisit it. Rejected pre-emptively because it adds a Rust
  toolchain in CI, per-platform wheel builds, and a `cargo` requirement for
  contributors, in exchange for a speedup nobody has yet measured.
- *Full Rust core with a thin Python edge.* Rejected — roughly the shape of
  oh-my-pi and on the order of 80k lines to reach parity. It buys a single
  static binary and instant startup, which are real, at the cost of the
  Python provider/MCP ecosystem and of the entire build budget.
- *R anywhere in the runtime.* Rejected — no usable async story, poor
  subprocess ergonomics, no distributable-CLI story, no LSP/MCP ecosystem.
  The one defensible use is offline statistical analysis of the section 22
  ablation results, and even there scipy/statsmodels is adequate and avoids
  a second toolchain. Not adopted.

**Revisit when:** phase-2 profiling exists. This entry is a decision to
defer against evidence, not a permanent exclusion — reversing it needs a
profile, not an argument.

---

## The step record, not the message history, is the unit of continuity — 2026-09-05

**Decision:** The loop's unit of work is a **step** with attempts, not a
turn. Conversation history is scoped to a single attempt and discarded when
that attempt ends. What persists is a structured, provider-neutral step
record: goal and success criteria, each attempt's diff, the exact verify
output that rejected it, the backend that produced it, and the resulting
lessons. Escalation and retry carry the step record; they never carry the
failed attempts' transcripts.

**Rationale:** Turn-centric state — where the message history *is* the
state — is correct when one provider serves an entire session, which is why
single-vendor agents are built that way. It does not survive Varuna's
premise. A step here may be re-attempted on a different backend with a
different context window, different cache semantics and a different native
tool-call format; a transcript accumulated against one provider is the
wrong size and the wrong shape to hand to another, and re-sending it spends
exactly the budget escalation is supposed to justify. A provider-neutral
record moves between tiers without translation.

There is a second benefit that decided it independently: **context stops
growing monotonically with attempts.** Attempt three is rebuilt from the
same durable sources plus two compact failure records, rather than being
attempt two's context plus more. That is what makes re-attempting a step
affordable at all, and it is also what stops a long escalation chain from
running into the context limit it is trying to reason its way out of.

Not carrying the failed transcript upward is deliberate and worth stating
separately: that transcript contains the reasoning that just failed, so
feeding it to a stronger model biases it toward the same dead end while
charging premium rates for the privilege.

**Alternatives considered:**
- *Carry the full conversation across attempts and tiers.* Rejected for the
  three reasons above — cost, shape mismatch, and anchoring bias.
- *Summarise the transcript at each escalation.* Rejected — a summariser
  between attempts adds a failure mode and a cost, and produces something
  strictly less useful than the structured record the loop already has.
- *Keep turn-centric state and bolt escalation on beside it.* Rejected — it
  works until the first cross-provider retry, then the state object cannot
  answer which attempts exist or what they produced.

---

## Escalation routes on the failure taxonomy, not on a failure count — 2026-09-05

**Decision:** Which verify rung failed determines the response, not merely
how many times something failed. Parse and format failures never reach a
model at all (re-apply the edit; run the formatter). LSP diagnostics retry
at the **same** tier with the diagnostic as the prompt. Type-check failures
retry once at the same tier and escalate on the second. Test assertions are
the genuine escalation case. Test errors and crashes retry at the same tier
with the stack trace first, escalating only if the trace does not localise
the problem.

**Rationale:** "Escalate after two verify failures" treats a misplaced
brace and a wrong algorithm identically. Most verify failures are local and
mechanical with an exact location attached — precisely the cases a cheap
model fixes at a high rate and a strong one is pure waste on. Only "the
code runs and does the wrong thing" is actually a reasoning failure. This
concentrates the expensive tier on the small fraction of failures that are
about reasoning at all.

The measurement argument is what makes it more than an optimisation.
Escalation rate is the headline metric, so a policy that escalates on
formatting errors does not merely waste money — it reports a materially
worse result than the harness actually achieved, and the central claim is
argued on that number.

**Alternatives considered:**
- *Uniform count-based escalation.* Rejected as above; simpler, and it
  understates the harness's own performance.
- *Let the model decide whether to escalate.* Rejected — asking the
  component whose failure is under discussion to assess its own need for
  help is unreliable in both directions, and it is not measurable.
- *Escalate immediately on any test failure.* Rejected — a first failure is
  normal, and the cheap tier fixes most of them with the failure in hand.

**Note:** the thresholds per rung are initial values. They are exactly the
kind of parameter the section 23 ablations should tune against data rather
than argument, and revising them does not need a new entry unless the
routing structure itself changes.

---

## Divergence checking at the cheap tier — 2026-09-05

**Decision:** For a step whose verify rungs all pass, optionally re-run it
on a **second, different cheap provider** and compare the two diffs
semantically. Agreement is recorded as supporting evidence and shown to the
human with the diff. Disagreement routes to cross-review or escalation with
both candidate diffs attached. Gated on cost: on by default for steps
touching more than one file or flagged by a prior lesson as error-prone;
off for single-line and mechanical edits.

**Rationale:** This is not a new pillar — it is cross-review (mechanism 5
in the bet) applied at the cheap tier, before the expensive one is
consulted. Framing it that way is deliberate: it keeps "seven mechanisms"
intact across the spec log, section 01 and the ablation table.

Its value is the price of the information. Two cheap runs cost roughly
twice cheap, which on realistic price ratios is a small fraction of one
strong-model call — and disagreement is a genuine uncertainty signal
obtained for that price. It also produces a per-step-type agreement rate,
which is a calibration signal nothing else in the design generates: where
agreement is high, verification can be relaxed; where it is low, those step
types are where spending is justified. And it bounds how much of the bet is
really being carried by the escalation path rather than by the cheap tier,
which is a question the project has to be able to answer honestly.

The mechanism requires two providers with genuinely uncorrelated failure
modes. That is available here and unavailable to a single-vendor agent at
any price — running the same model twice shares its blind spots, so
agreement proves nothing.

**Alternatives considered:**
- *Always run divergence checking.* Rejected — it doubles cheap spend on
  steps where the verify ladder is already conclusive.
- *Use the strong model to review every cheap diff.* Rejected — that is the
  cost profile this project exists to avoid, and it is the design the
  cheap-by-default routing is arguing against.
- *Same provider twice at temperature.* Rejected — correlated failure modes
  make agreement uninformative, which is the whole point.

**Open risk:** semantic diff comparison is itself a judgement. Start with
cheap structural signals (same files, same tests green, overlapping hunk
ranges) and only involve a model in the comparison where those disagree.

---

## The repository is indexed once and queried, and sessions are scoped — 2026-09-05

**Decision:** Repository structure is a persistent, incrementally-updated
index under `.varuna/`, invalidated per file by content hash — not a
per-session discovery pass. The index is queried, never loaded; only a
scoped slice enters context. A monorepo is decomposed into detected
workspaces, each indexed separately with its own stack detection and verify
commands. Session scope is **inferred from task text, git state, prior
similar tasks and any referenced issue, then presented for confirmation**
with a one-keystroke override and a cost estimate — Varuna asks outright
only when inference is genuinely ambiguous. Durable repo facts persist
across sessions as entries keyed to workspace and path, retrieved by
relevance. Scope cannot be silently widened mid-session.

**Rationale:** Rediscovery is the largest avoidable context cost in a real
repository, and it is paid at the worst possible moment — the opening of a
session, in the context window of a cheap model, before the task has even
been framed. Structure changes on the order of commits, not prompts, so
paying for it once and diffing thereafter is straightforwardly correct.
Cold-start context tokens should not scale with repository size, and that
is now a tracked number rather than an aspiration.

Workspace decomposition matters because "the repo" is the wrong unit for a
monorepo: a Python backend, a React frontend and a Node service have
different stacks, verify commands, language servers and conventions.
Treating them as one produces a repo map too coarse to be useful *and* a
window full of code the task will never touch.

On scoping, the design point is that inference-plus-confirmation beats
interrogation. A bare "which workspace?" at every session start is friction
paid on every run, and friction of that shape trains people to answer
reflexively — which yields a wrong scope more often than no scope. Asking
is reserved for genuine ambiguity, which is also the case where the answer
matters most and the question therefore earns its cost.

**Alternatives considered:**
- *Rebuild the map each session (v0's implied design).* Rejected — pays a
  stable cost repeatedly, in the most expensive currency available.
- *Ask the user to choose a scope every session.* Rejected for the friction
  argument above; retained only for the ambiguous case.
- *Load the whole index and let the model select.* Rejected — this is the
  "stuff the prompt and hope" pattern the plan explicitly warns against,
  and it fails worst on exactly the weak models being bet on.
- *A flat, ever-growing memory file.* Rejected — a memory that only grows is
  a context cost that only grows, reintroducing this problem one layer up.
  Entries are keyed and retrieved by relevance instead.
- *Build a second graph implementation.* Rejected — `graphify` already
  exists in this project and is the natural substrate; whether it is
  extended or wrapped is an open item.

**Guard recorded with the decision:** a confidently wrong index is worse
than none. Invalidate on content hash and never on age, and when a stored
fact disagrees with current code, the code wins — the entry is corrected or
dropped. Memory trusted without verification does not save work, it
relocates the error somewhere harder to see.

---

## The code graph is a built-in, always-on substrate — 2026-09-05

**Decision:** Varuna maintains a typed knowledge graph of the codebase as
core infrastructure: nodes for code entities, documentation concepts and
design rationale from intent comments; edges for `calls`, `imports`,
`inherits`, `uses`, `references`, `depends_on`, `method`, resolved across
file boundaries; every edge tagged `EXTRACTED` or `INFERRED`; node degree
for hub detection and algorithmic community partitioning for subsystem
labels. Built deterministically from tree-sitter ASTs with no model
inference, updated incrementally on changed files and refreshed on commit
and checkout. Always on — a session that has not indexed the repo is not a
supported state. **A structural question is answered by a graph query;
`grep` is the fallback when the query misses or the question is textual.**
Graph *construction* is taken as a dependency on `graphify` rather than
reimplemented; Varuna owns the query layer, storage lifecycle, scoping
policy, provenance handling, and the integration into context assembly,
verification, review and permissions.

**Rationale:** Grep-and-read is a strategy that spends context to
compensate for not knowing where things are, and a cheap model is both the
one that can least afford that spend and the one that least reliably judges
when to stop searching. A graph query returns a bounded, relevant subgraph;
grep returns however many matches happen to exist. Only one of those has a
predictable context cost, and predictable context cost is the whole of the
context-economics argument this project rests on.

Making it always-on rather than optional follows from how many other
mechanisms turn out to need it: context selection ("the subgraph this step
touches" is a better budget primitive than "the top N files"), test-impact
selection (traversal from changed nodes to reaching tests, which is what
makes per-edit impacted tests fast enough to be practical), blast-radius-
scaled approval, subagent scoping by community, reviewer context including
callers the diff does not show, and graph deltas as a per-task measure. A
substrate that six mechanisms depend on cannot be a flag.

Depending on `graphify` for construction rather than writing extractors is
the same principle already recorded for skill and hook formats: build what
is differentiated, adopt what is solved. Forty language extractors, cross-
file resolution and community detection are solved.

**Alternatives considered:**
- *Reimplement graph construction natively.* Rejected — enormous, and on
  the axis where this project has no advantage to gain.
- *Shell out to the CLI per query.* Rejected — the graph is consulted
  several times per step; process startup per call is not affordable. The
  dependency is taken in-process.
- *Keep the graph optional, fall back to grep when absent.* Rejected — an
  optional context mechanism will be off in exactly the low-resource
  setups where the weak-model bet most needs it, and six dependent
  mechanisms would each need a degraded path.
- *A flat ranked file outline (the earlier design).* Superseded — it
  cannot express cross-file relationships, which is the specific thing
  grep also cannot do and therefore the specific thing worth having.

**Guard:** `INFERRED` edges are hypotheses, not facts. Provenance tags
survive into whatever enters the model's context, and any step whose
correctness depends on an inferred edge verifies it against source first.
An unlabelled graph invites a weak model to act on a guessed call edge with
the same confidence as a literal import.

**Open item:** confirm `graphify` licensing and embedding terms before it
becomes a hard dependency, and decide extend-vs-wrap.

---

## Project trust gates project-supplied executable configuration — 2026-09-05

**Decision:** Loading project-local *executable* resources — settings,
hooks, extensions, skills, slash commands, MCP server launches — requires a
trust decision for that directory, taken once and stored by canonical path,
with the closest decision on the current or a parent path applying. Until
trust resolves, only global configuration and instruction files load.
Instruction files (`CLAUDE.md`, `AGENTS.md` and equivalents) load either
way, as data passing through the untrusted-content envelope. Non-interactive
runs have nobody to ask, so an unresolved project is **untrusted by
default** and its resources are skipped; trusting one in CI is an explicit
flag, never a timeout or an inferred yes.

**Rationale:** Section 16 deliberately imports configuration from the
repository, including other agents' config directories. That is a genuine
adoption advantage and a genuine supply-chain hole: without a gate, cloning
a repository and starting Varuna in it executes code that the repository
chose, before the user has read anything. The split is on *executability*,
not on origin — instruction files are already handled as untrusted data, so
they need no gate, while a hook is a program.

Failing closed in non-interactive mode matters more than it looks: CI is
precisely where an untrusted repository is most likely to be processed and
where no human is present to notice.

**Scope, stated so it is not oversold:** this is an input-loading guard,
not a sandbox. It prevents a repository from silently reconfiguring the
agent before approval. It does nothing about prompt injection from
repository content once work begins, and nothing about what the model asks
tools to do afterwards — those remain the untrusted-content envelope and
the container profile respectively. A guard described as more than it is
becomes a false sense of safety, which is worse than an absent one.

**Alternatives considered:**
- *Load project config unconditionally.* Rejected — that is the hole.
- *Never load project config.* Rejected — it discards the compatibility
  advantage that makes adopting other agents' ecosystems cheap.
- *Prompt on every session.* Rejected — decisions are saved per directory
  with ancestor inheritance; re-asking trains reflexive approval.

---

## One tool-execution pipeline, from which no exception escapes — 2026-09-05

**Decision:** Every tool call — built-in or MCP — traverses one ordered
pipeline: record to the durable log, pre-execute (hooks, permission,
sandbox), guards, around-dispatch (timeout, retry, metrics), tool body with
a filesystem write/edit-intent gate, post-execute, finalize to one frozen
result, record. Three invariants: **a throw at any stage normalizes into an
error result** rather than propagating; **guards may only deny or abstain**,
never grant; and **approval fails closed** — an approval that cannot be
obtained is a denial, never a timeout into allow. Concurrency
classification is re-checked immediately before a call starts, not only
when its batch was planned.

**Rationale:** The ledger rule (every emitted tool call gets a result) is
stated in section 04 as an invariant, and an invariant that depends on every
tool author remembering it is not an invariant. Centralising the pipeline
is what makes it structurally true: an escaped exception is exactly how a
call ends up with no result, which breaks resume, breaks undo, and puts a
hole in the eval trajectory. Timeout and retry live in the wrapper for the
same reason — otherwise each tool implements its own and one forgets.

Guards being deny-only is a small rule with a large property: adding a
guard can tighten the system but never loosen it, so safety checks compose
without needing to reason about interaction between them. Approval failing
closed matters because the alternative failure — a headless run where an
unanswerable prompt becomes an implicit yes — grants exactly the
permissions nobody was present to consider. Re-classification before start
is there because an earlier call in the same batch can change what is safe
to run concurrently.

**Alternatives considered:**
- *Let each tool own its own timeout, retries and error handling.*
  Rejected — inconsistent by construction, and the ledger guarantee becomes
  unenforceable.
- *Let exceptions propagate and catch them in the loop.* Rejected — by then
  the association with a specific tool call is lost, which is the thing
  needed to synthesise a correct result.
- *Allow guards to grant as well as deny.* Rejected — it makes the
  permission outcome depend on guard ordering and turns every added guard
  into a potential privilege escalation.

---

## Thesis reframed as a gap-closure gradient — 2026-09-05

**Decision:** The project's claim is no longer "a cheap model doing an
expensive model's work." It is: **how much of the gap between a cheap
coding model and an expensive one is closable by deterministic
infrastructure, by which mechanism, and at what cost?** The deliverable is
a curve — cheap raw, cheap in Varuna, mid raw, mid in Varuna, strong raw
— plus the section 23 ablation table attributing movement to mechanisms.
Positioning changes to match: Varuna is a **model-agnostic control plane
for coding agents**, and Claude Code and Codex are backends it wraps, not
competitors it replaces.

**Rationale:** The original framing was a binary claim, and binary claims
about a gradient phenomenon fail badly in both directions. Anything short
of parity reads as failure even where the harness turned out genuinely
valuable, and — worse — it creates a standing incentive to report the
number charitably, which is corrosive in a project whose entire subject is
verification. The gradient framing makes every outcome informative: large
movement is a strong result; small movement is a real finding about where
model capability is irreducible; and movement on *expensive* models too
(likely) reveals that the harness is a reliability mechanism rather than a
discount mechanism, which is a better product and a different pitch.

The positioning change fixes a contradiction that had been sitting in the
document: the hero described a "personal Claude Code alternative" while
phase 4 wraps the `claude` CLI as a backend and section 16 exposes Varuna
over MCP. The architecture had already outgrown the pitch. Naming Claude
Code and Codex as backends also removes the losing framing — competing
feature-for-feature against better-resourced single-vendor teams on
sandboxing, ecosystem and model quality — and keeps the ground that is
actually defensible, which is the multi-backend layer neither has a reason
to build.

Recorded alongside it, in section 01: scaffolding is strong against
**execution** failures (wrong import, broken edit, missed test, repeated
mistake) and weak against **judgment** failures (wrong abstraction,
misread intent, an approach that works and should not have been taken).
Verification catches code that does not do what it says; it does not catch
code that does exactly what it says when that was wrong. Stating the
ceiling explicitly is what keeps the gradient claim honest.

**Alternatives considered:**
- *Keep the catchy framing for motivation, measure the gradient
  privately.* Rejected — the public claim is what the work gets judged
  against, and holding two versions is how a result gets presented
  charitably.
- *Drop the cost thesis and pitch reliability only.* Rejected as
  premature: whether the harness is primarily a cost mechanism or a
  reliability mechanism is exactly what the phase-0 measurement answers,
  and deciding it by assertion now would skip the experiment.

---

## Capability negotiation: normalize the contract, not the capabilities — 2026-09-05

**Decision:** The normalizer is layered. The **contract** is universal and
non-negotiable — `ToolCall`, durable event shapes, permission decisions,
the step record, the cost ledger. **Capabilities** are declared per adapter
and used opportunistically: extended reasoning modes, provider-side cache
semantics, native parallel tool calls, structured-output guarantees. One
rule governs the split: **a capability may change how a step is executed;
it may never change what the step record contains.** Capability handling
lives in the adapter, never as a branch in the loop.

**Rationale:** A strict intersection-of-all-backends contract would reduce
every provider to its least capable form, making Varuna reliably worse
than using any of those providers directly — which would turn the
multi-backend design from the project's advantage into its tax. But
unconstrained per-provider divergence destroys the properties everything
else depends on: a step must stay portable across tiers when it escalates,
and two backends must remain measurable on identical terms or divergence
checking compares nothing. The how/what rule is the smallest constraint
that preserves both.

**Alternatives considered:**
- *Pure lowest-common-denominator.* Rejected — cleanest code, worst
  product, and it wastes the specific strengths each backend was chosen
  for.
- *Per-provider code paths in the loop.* Rejected — five special cases
  wearing a protocol's name, and it breaks the guarantee that logging,
  eval and permissions never branch on provider.
- *Capabilities allowed to extend the step record.* Rejected — it makes
  records non-portable at exactly the moment portability matters, which is
  escalation to a different provider.

**Credit:** this gap was identified in external review of the v1 plan; the
document as written did read as lowest-common-denominator.

---

## Two backend classes; account OAuth becomes the primary subscription path — 2026-09-05

**Decision:** Backends split into two classes rather than one list.

- **Model backends** return a `ToolCall` that Varuna executes. The loop,
  verify ladder, step record, anchored editor and graph all apply.
  Interchangeable **per step**. Reached by metered API key *or* by
  connecting the operator's subscription account through an OAuth provider
  registry.
- **Agent backends** are whole coding agents behind a command
  (`claude -p`, `codex exec`). They own their loop, tools and context and
  return a finished result. Varuna delegates a task and verifies what
  comes back. Interchangeable **per task**, never per step.

Account connection is its own subsystem, parallel to the adapters rather
than inside them: authorisation-code with PKCE, device-code, and a manual
paste fallback; credentials in the OS keyring; one shared transparent
refresh per provider; expired grants surfaced as "reconnect this account"
rather than as a model error.

**Reverses:** the v0 position recorded in `varuna-build-plan.html`
§09 — *"Wrapping the official, already-authenticated CLI is less code and
more durable. Treat direct OAuth reimplementation as an opt-in stretch
mode, not the default."* That reasoning was about durability and it is
still correct on its own terms; it was answering the wrong question.

**Rationale:** Wrapping a vendor CLI does not give access to a *model* on a
subscription — it gives access to that vendor's *entire agent*. `claude -p`
runs Claude Code's loop, its tools, its prompt and its context management.
Nothing of Varuna's scaffolding operates inside it. So a CLI-wrapped
subscription backend cannot be a step-level backend at all, and more
importantly it cannot carry the thesis: if the step runs inside someone
else's agent, their scaffolding is what is being measured. A project whose
entire claim is that *its* scaffolding closes the model gap cannot reach
its cheap tier through a path that substitutes someone else's.

Direct account OAuth is the only mechanism that yields raw inference on a
subscription while leaving the loop in our hands. It is demonstrably
buildable — the reference implementation in this space maintains roughly
twenty provider flows behind a single interface — and it is what makes the
cheap tier economically real rather than a metered-API line item.

Agent backends are kept, repositioned as delegation targets. Their
flagship use is the thing no single-vendor tool can assemble: one vendor's
agent implements, a *different* vendor's agent reviews, with Varuna owning
the spec, the verify ladder, the git history and the decision.

**Alternatives considered:**
- *CLI wrapping as the only subscription path (v0).* Rejected — see above;
  it cannot deliver a step-level backend, which is the thing needed.
- *API keys only, no subscription access.* Rejected — metered billing on
  every step of every experiment makes the ablation matrix and the
  regression suite prohibitively expensive to run repeatedly, which is
  precisely the work this project depends on doing often.
- *One backend list with a flag distinguishing them.* Rejected — they are
  not substitutable at the same granularity, and pretending otherwise puts
  a step-level router in front of task-level components.

**Costs accepted, recorded so they are not rediscovered as surprises:**
1. **Fragility.** Vendor flows change without notice and break silently.
   Each connected provider is ongoing maintenance.
2. **Rate limits.** A subscription is sized for a person typing; an
   automated harness consumes it far faster. Subscription capacity is an
   exhaustible resource in the cost model, not zero, and the routing policy
   must back off against real measured numbers.
3. **Terms.** Provider terms govern what a non-vendor client may do with
   subscription credentials; they differ per provider and they change.
   Varuna is scoped to personal use with the operator's own accounts.
   Before any public release, each provider's terms are checked
   individually and any that do not permit this ship API-key-only. This is
   a release gate.

**Two consequences recorded elsewhere:**
- Agent backends are **excluded from the section 23 gradient** — a run
  through another agent measures that agent's version, not a fixed harness.
  Reported as "Varuna orchestrating X", never "Varuna on model M".
- Invoking an agent backend in a directory **requires the section 14
  project-trust decision first**, because a wrapped agent generally loads
  the repository's own hooks, settings and MCP servers, and its
  non-interactive mode typically shows no trust prompt. Without this, our
  trust guard holds for our tools and is silently absent for theirs.

---

## Account connection ships in phase 1.5, and is never load-bearing — 2026-09-05

**Decision:** Subscription login moves from phase 4 to **phase 1.5**,
immediately after the first working loop, scoped to the OAuth registry
interface plus **exactly one** provider flow — whichever subscription is
actually in daily use — alongside the API-key path for that same provider.
The keyring-backed credential store moves into phase 0. Remaining provider
flows and agent backends stay at phase 4.

Paired with a hard guarantee: **every model backend keeps a working
API-key path, and nothing in the system may depend on a connected
account.** A revoked grant, rotated client or changed flow degrades that
backend to metered billing and leaves the harness working. Auth state is a
property of a backend, never a precondition of the loop.

**Rationale:** Varuna is built by using Varuna. Leaving subscription
access until phase 4 means three phases of metered dogfooding, and the
predictable result is a tool used less than it should be and fewer
experiments run — which attacks the project where it is weakest, since the
ablation matrix and regression suite are meant to run repeatedly across
many task × config combinations. The cost of *not* having it early is paid
continuously and invisibly, in experiments not run.

Two secondary reasons decided the sequencing independently. Building it now
forces the credential interface to exist **before** the routing layer
hardens around its absence — retrofitting an auth boundary into a router
is worse than designing with it present. And it surfaces the fragility of
these flows while the surrounding code is still small enough to design
around them cheaply.

Scoping to one provider is what keeps this from inflating phase 1: the
registry interface plus a single flow is a small amount of work, and the
remaining ~N flows are the part that scales badly and can wait.

**Why the guarantee is mandatory rather than good practice:** shipping
something early is exactly how it accumulates dependents. If account
connection lands in phase 1.5 without the constraint, phases 2 through 9
will quietly assume it works, and the first vendor change then breaks the
whole harness rather than one backend. The constraint has to be stated
before the dependents exist, not after.

**Recorded consequences:**
- The **local backend is the true floor** — no auth, no rate limit,
  nothing revocable. A gap-closure result demonstrated on a local model is
  one no vendor decision can take away, which makes it the most defensible
  form of the thesis.
- **Section 23 measurements run on API keys regardless**, for
  reproducibility and declared model config. Account connection is an
  operating-cost optimisation for daily use, not a dependency of the
  experiment. This is what bounds the blast radius of its fragility.

**Risk accepted, now stated explicitly in §09:** the downside of a
detected non-official client is not only a broken flow — the *account*
itself can be rate-limited or suspended, and an automated harness produces
a far more conspicuous traffic pattern than a person typing. This was
raised before the decision and reaffirmed; it is recorded here so it is a
known accepted risk rather than a later surprise.

**Alternatives considered:**
- *Keep it at phase 4 (prior sequencing).* Rejected — the dogfooding cost
  is real, continuous, and invisible in a plan document.
- *Ship all provider flows in phase 1.5.* Rejected — the flows are the
  part that scales badly; one is enough to make daily use affordable and
  to validate the interface.
- *API keys only until the experiment is done.* Rejected — it optimises
  the artifact over the process that produces it, and the process here
  depends on running many experiments cheaply.

---

## Credentials are a set; multiple providers connect from the start — 2026-09-05

**Decision:** The credential store holds **many** credentials, each
`{id, provider, value}` where the value is a tagged union of **OAuth**
(`access`, `refresh`, `expires`, metadata) or **Key** (an API key,
metadata). A backend declares a credential *selector* (provider, optionally
a named account); resolution picks the preferred credential, then any other
usable one for that provider, then reports the backend unavailable. Phase
1.5 connects **every provider the operator holds an account with**, not one.

**Supersedes:** the "exactly one provider flow" scoping in *"Account
connection ships in phase 1.5, and is never load-bearing"* (same date).
The early sequencing and the independence invariant from that entry stand;
only the one-provider limit is replaced.

**Rationale:** Two uncorrelated provider families are a **precondition** of
divergence checking and cross-review, not an enhancement to them. Scoping
phase 1.5 to a single provider would have left the mechanism this project
calls its clearest differentiator unexercised until phase 4 — building the
flagship last, and discovering its integration problems at the point where
the surrounding code is hardest to change.

The scoping instinct was also wrong on cost, because it misjudged where the
work is. Connecting an additional provider is *data* in a
collection-shaped store, not code; what scales is the number of distinct
OAuth flow implementations, and those are per-provider modules behind one
interface regardless of when they land. Limiting the store to one provider
would not have saved the flow work — it would only have deferred it while
hardcoding a singleton that later needed generalising.

**The shape matters more than the count.** Making credentials a set with an
id each, and OAuth and Key peers in one union, produces three properties
that a per-provider-singleton design would have had to bolt on afterwards:
- **Many providers at once** — a collection, so a third is an entry.
- **Many accounts per provider** — which is also what the section 07
  credential rotation needs in order to be real rather than aspirational.
- **The API-key fallback stops being a separate code path.** A revoked
  OAuth grant resolves to a different credential for the same provider
  rather than to a different branch, which turns the independence
  invariant from a discipline someone must maintain into a property of the
  data model.

That third point is the one that decided the shape. An invariant enforced
by structure survives; one enforced by remembering does not.

**Alternatives considered:**
- *One provider in 1.5, generalise at phase 4.* Rejected — defers the
  flagship mechanism and hardcodes a singleton that must then be undone.
- *Separate stores for OAuth grants and API keys.* Rejected — it makes
  fallback a branch in every consumer, which is exactly the fragility the
  independence invariant exists to remove.
- *One credential per provider.* Rejected — forecloses multi-account and
  makes credential rotation unimplementable.

**Credit:** the credential model is adapted from opencode (MIT), which
represents credentials this way.

---

## Live streaming is a functional requirement, not presentation — 2026-09-05

**Decision:** Everything streams: model output token by token; tool calls
as cards updated in place through pending → running → done; `bash` stdout
and stderr **while the command runs**, with a bounded live tail; diffs
highlighted as proposed; background jobs and subagent fan-out as live
rosters; and meters for context budget, cumulative cost, active model and
role. Routing events — which backend ran a step, and when an escalation or
recovery ladder fires — are surfaced, not logged silently. Permission
prompts appear **inline mid-turn** and resume the turn in place. Interrupt
is instant, closes the ledger, and leaves resumable state; typing during a
turn queues a steering message. The TUI, `stream-json` and the editor
client are three consumers of one event stream, never three
implementations.

**Rationale:** These are not polish items, they are failure modes.
A three-minute test run with no output is indistinguishable from a hang. A
diff that appears all at once cannot be interrupted while it is still
wrong. A permission prompt that ends the turn and forces a re-run trains
users to widen permissions until prompts stop — which defeats the
three-valued model in section 14 by making the safe path the expensive one.
And cost that is visible only afterwards never becomes an intuition, which
matters disproportionately in a project whose entire argument is about
cost.

Two are specific to this system rather than generic agent UX. **Routing
visibility**: in a multi-backend harness, "which model just did that" is
the primary thing a user needs to see, not a debugging detail — and an
escalation that happens invisibly is the mechanism the whole thesis is
measuring, hidden. **Subagent rosters**: parallel work that cannot be
watched mid-flight cannot be debugged, and fan-out is where cost runs away
fastest.

The section 04 durable/live channel split is what makes aggressive
rendering safe: the renderer may coalesce frames and drop intermediate
states because nothing resumes from what was drawn. Resume, undo and the
section 23 trajectories all read the durable log.

**Alternatives considered:**
- *Render on completion, keep the loop simple.* Rejected — it is the most
  common way a working agent looks broken, and it removes the window in
  which a wrong action can still be cheaply stopped.
- *A rich TUI with its own private state.* Rejected — it is how headless
  mode ends up a second-class citizen with different capabilities, and the
  eval adapters depend on headless parity.
- *Permission prompts that end and restart the turn.* Rejected — it
  discards generated context and pressures users toward blanket approvals.

**Constraints recorded:** backpressure — a tool emitting megabytes holds a
bounded tail in the live view while the full output goes to the durable log
with a rehydrate handle, never stalling loop or renderer. Degradation — a
non-TTY, narrow terminal or screen reader gets the same events rendered
plainly; no capability is reachable only through the rich view.

---

## Yama is an independent QA role, not an end-of-task command — 2026-09-06

**Decision:** Add Yama as Varuna's quality assurance and verification
specialist. It derives a typed `QualityPlan` from an approved TaskSpec before
meaningful edits; selects and executes evidence-backed tests during the task;
performs an independent acceptance QA pass; and promotes only confirmed,
stable regressions into scoped project memory. Yama operationalises the
existing mandatory-verification and cross-review mechanisms rather than adding
an eighth unmeasured pillar.

**Authority:** Yama may read task, diff, graph, tests and durable evidence; it
may run policy-approved bounded verification. It cannot grant permissions,
accept a diff, silently repair production code, convert unavailable verification
into a pass, or leave resources running beyond its parent step. Test and fixture
edits remain ordinary governed edits. High-risk QA uses a different provider
family from the editor when available.

**Rationale:** A final suite run is too late to shape the specification,
identify a missing oracle, produce a reproducing regression or distinguish a
test fault from a product fault. Treating an agent's self-report as proof also
contradicts Varuna's core thesis that observable state, not a model claim, is
evidence. The role therefore participates at planning, per-edit verification,
acceptance and regression promotion, while deterministic checks remain the
first gate.

**Alternatives considered:**
- *Run Yama only at task completion.* Rejected — it discovers defects after
  the cheap feedback window and cannot influence testable design.
- *Require TDD for every change.* Rejected — test-first is valuable for
  deterministic behaviour and bug reproduction but is not a substitute for
  acceptance criteria, integration contracts or human product judgment.
- *Use line coverage as Yama's quality gate.* Rejected — coverage locates
  possible gaps but does not establish behavioural value or oracle quality.
- *Let Yama repair code autonomously.* Rejected — conflates independent QA with
  implementation, weakens review independence and expands authority.
- *Treat the senior-tester persona as evidence of capability.* Rejected — the
  quality mechanism is a typed contract, guardrails, executable evidence and
  an ablation, not a biographical prompt.

**Measurement:** Phase 9 runs Yama on/off against the frozen, pinned-model
suite and reports accepted and verified outcomes, adversarial escaped defects,
false positives, flakes, behavioural-criterion coverage, regression promotion,
cost, latency, intervention and maintenance burden.

---

## Shani is an independent security role, not a permission bypass or autonomous attacker — 2026-09-07

**Decision:** Preserve Yama as Varuna's independent QA specialist and add
Shani as its complementary security-assurance specialist. Shani derives a
redacted, provider-neutral `SecurityPlan` before meaningful edits; reviews
assets, trust boundaries, abuse cases, change surfaces and required controls;
runs only authorised bounded checks; and returns a typed `SecurityReport`.
Yama establishes behavioural quality; Shani establishes security posture.
Neither accepts a diff, and the three-valued permission pipeline remains the
sole authority that can allow execution.

**Authority:** Shani reads approved scope, task, diff, graph slice, policy
decisions and redacted durable evidence. It defaults to read-only local
analysis. Network access, dynamic testing, writes, secrets or external targets
need normal permission and explicit ownership/scope. It cannot grant or relax
permission, alter policy, access or expose secret values, probe an unowned
target, accept a diff, silently repair production code, claim compliance, or
call an unassessed surface safe. A skipped or inconclusive check is visible,
never a pass.

**Rationale:** The existing permission, trust, ledger and verify mechanisms
prevent classes of unsafe action, but they do not independently ask whether a
proposed change creates a new trust-boundary, identity, input, data,
dependency, configuration, execution or observability risk. Treating generic
security advice as a late checklist produces unprioritised scanner noise;
treating an agent as an attacker expands authority exactly where the system is
designed to constrain it. The structured plan/report makes risk reasoning
durable, scopes evidence, preserves secret redaction and makes the specialist's
incremental value measurable without crediting it for controls supplied by the
runtime.

**Alternatives considered:**
- *Fold security into Yama.* Rejected — a behavioural oracle and an
  asset/trust-boundary argument are distinct disciplines; combining them makes
  neither independently reviewable and turns every QA task into a vague
  security scan.
- *Make Shani the permission gate.* Rejected — model judgment cannot grant
  authority. Existing guards may deny or abstain but never grant, and that
  property must remain structural.
- *Give Shani autonomous scanning or exploitation tools.* Rejected — security
  assessment without explicit ownership and scope is unsafe; dynamic actions
  remain ordinary permissioned tool calls, not persona privileges.
- *Use a compliance score or zero-finding result as acceptance.* Rejected —
  they obscure scope and unknowns. Findings need reproducible evidence, and
  absence of evidence is not evidence of security.
- *Replace Yama with Shani.* Rejected — security posture does not establish
  behavioural correctness. The two roles are complementary and separately
  measured.

**Measurement:** Phase 9 runs Shani on/off on frozen, repository-local,
intentionally vulnerable fixtures with protected ground truth, holding model,
authorisations and deterministic checks fixed. Report severity-weighted escaped
defects, confirmed-finding precision, false positives, unexamined coverage,
remediation/retest success, cost, latency, intervention and maintenance burden.
Never evaluate against unowned live systems.

---

## Narada is a native web-research surface, with privileged crawling separated from public research â€” 2026-09-07

**Decision:** Add Narada as Varuna's native provider-neutral web-research
capability. It has replaceable discovery/search and Crawl4AI retrieval layers,
normalised into the existing `ToolCall` pipeline. Narada includes domain
mapping, trusted custom hooks, keyring-backed cookie/credential sessions,
proxy profiles, expert browser launch profiles and owner-approved private
targets, but they are separate policy tiers rather than ambient web-search
rights.

**Authority:** Public search/fetch remains three-valued permissioned work.
Mapping and deep crawl require an explicit owned target scope. Credentials and
proxies are opaque keyring references. Hooks must be trusted local extensions;
web/MCP/model-derived executable code is forbidden. Advanced browser arguments
require project trust, direct approval and the container profile. A private
target needs verified ownership, an approved host/CIDR scope and connection-
time DNS/IP enforcement on every redirect; loopback, link-local, metadata and
unapproved private ranges remain denied. Nothing returned by Narada can grant
the next call authority.

**Rationale:** Crawl4AI is valuable for JavaScript-capable, LLM-ready page
retrieval, but it is not a broad public-web index. Separating discovery from
retrieval preserves vendor choice and makes search quality measurable. The
advanced features are important for legitimate authenticated documentation,
intranet and testing workflows, but collapse the network, code-execution and
secret boundaries if offered as unscoped crawler parameters. Tiering keeps
those workflows usable without turning a research fallback into an SSRF,
reconnaissance or remote-code-execution path.

**Alternatives considered:**

- *Expose Crawl4AI's full API directly to the model.* Rejected â€” raw hooks,
  browser arguments, URLs, cookies and proxy configuration would bypass typed
  policy and leak a third-party API into the durable contract.
- *Use Crawl4AI as the sole web search engine.* Rejected â€” it retrieves and
  discovers URLs but does not supply an independent general-web result index.
- *Omit authenticated, mapping and private-network features.* Rejected by the
  user â€” they are necessary for legitimate research; they remain gated by
  ownership, scope, trust, sandboxing and redaction.
- *Allow advanced profiles automatically after a knowledge miss.* Rejected â€”
  a model's uncertainty cannot expand network reachability or execute code.

---

## JSONL is canonical session truth; SQLite is a rebuildable projection — 2026-09-12

**Decision:** Store each Varuna session as an ordered append-only JSONL event
stream and treat that stream as the sole durable source of truth for resume,
recovery, undo, export, and evaluation. SQLite may index and normalize those
events for fast search and cross-session queries, but it is optional derived
state. It must be deterministically rebuildable from JSONL. Whenever JSONL and
SQLite disagree, JSONL wins and the projection is repaired, quarantined, or
rebuilt.

**Rationale:** Append-only JSONL keeps the complete trajectory inspectable,
portable, stream-friendly, and recoverable without binding the durable
contract to a database schema. A derived SQLite projection retains efficient
queries without creating two competing authorities. This preserves Varuna's
durable-versus-live boundary and ledger invariant while adopting the useful
session-log shape established by coding-agent harnesses.

**Consequences:** Events require a versioned envelope, authoritative
session-local sequence, strict replay validation, explicit writer ownership,
and bounded tail recovery. Projection cursors must detect drift and rebuilding
must not mutate valid JSONL history. Projection failure is visible but cannot
invalidate a successful canonical append. Schema evolution uses readers or
upcasters rather than rewriting prior event lines.

**Alternatives considered:**

- *SQLite as source of truth with JSONL only as export.* Rejected because
  resume/evaluation would depend on mutable normalized state and the exported
  trajectory could disagree with the database that produced it.
- *Maintain JSONL and SQLite as co-equal stores.* Rejected because partial
  failure creates an ambiguous split-brain recovery decision.
- *Use JSONL only and omit SQLite permanently.* Rejected because optional
  derived indexing materially improves search and cross-session queries while
  remaining safe when it is rebuildable.

## Varuna is rewritten in Rust end to end (2026-12-26)

**Decision:** Teerth directed a full rewrite in Rust, by one owner working with
agents. This reverses "Stay Python; defer any native extension to a
measurement" (2026-09-05) and the "do not use Rust" tables in both
`rust_updates.md` files. The architecture is unchanged: one `ToolCall`
protocol, two backend classes, three-valued permission, JSONL as the truth,
and recovery kept separate from escalation.

**Rationale:** The earlier objection was speed: an agent loop waits on the
network, so Rust does not make it faster. That still holds. What Rust buys is a
single binary with instant startup, no interpreter or PyInstaller bundle to
ship, in-process search and parsing, and types that carry the protocol.

**Consequences:** The Python package, its tests and `uv.lock` leave the tree and
stay in git history. PyInstaller and hatchling are replaced by `cargo install`.
There is no in-process Python SDK; other programs use `--output-format json`,
`varuna mcp serve` or the Rust library.

**Alternatives considered:** Keep Python and finish the tickets. Rejected by
the owner.

## Windows: jobs, named pipes and Git Bash (2026-12-28)

**Decision:** Varuna supports Windows itself, not only inside WSL. Commands run in
the bash of Git for Windows, which is therefore required there. Each child is put in
a job object, and so is Varuna, so whatever it started ends with it. The team tools
use a named pipe where Linux and Mac use a socket. The owner approved this.

**Rationale:** The permission check judges a command by parsing bash. A second shell
would need a second parser and a second set of rules, and a mistake there lets a
command through. Varuna needs git anyway, and Claude Code asks for the same program.
A job is stronger than what Linux offers: the system ends its processes even when
Varuna is killed.

**Consequences:** Without Git for Windows, commands and checks fail and say so.
Children get no request to end first, because Windows has none for programs without
a window. Every change is tested on Windows too.

**Alternatives considered:**
- *PowerShell or `cmd`.* Rejected for the second set of permission rules.
- *Only WSL.* Rejected by the owner: one installation should work for everyone.

## Narada retrieves in two tiers: native Rust first, Crawl4AI as an optional container (2026-12-28)

**Decision:** Narada fetches pages in process by default, with `reqwest` and its own
reduction of HTML to text. Crawl4AI stays as the engine for pages that need JavaScript,
but as a separate container that Narada talks to over local HTTP. It is never linked
in and never required. When it is absent the rendered tier reports as unavailable, not
as a failure. Manvi approved this on 2026-12-28. It amends "Narada is a native
web-research surface" (2026-09-07), which installed Crawl4AI as an optional Python
extra; everything else in that decision stands.

**Rationale:** Crawl4AI is a Python library and Varuna is now one Rust binary. A
research path that needs a Python environment would undo the reason for the rewrite.
Most documentation is plain HTML, so the native tier covers the common case on a fresh
install. A container also gives the browser the isolation the earlier plan asked for.

**Consequences:** `src/research/preflight.rs` is the one address check for every web
request, and `fetch` already goes through it. The container cannot use that check,
because Narada cannot pin DNS inside another program's browser, so its network profile
must enforce the same address rules. Hooks, expert browser arguments and
private-network targets wait for the container sandbox, which the Rust tree does not
have yet. The image is pinned by digest after an advisory and release review.

**Alternatives considered:**
- *Drive headless Chrome from Rust.* Rejected: browser automation as built-in code is a
  named non-goal.
- *Drop Crawl4AI.* Rejected: it loses pages that need JavaScript and reverses more of
  the approved decision than the rewrite requires.
- *Keep the Python extra.* Rejected: there is no Python package left to hang it on.

## Varuna stays the base and takes opencode's code into it (2026-12-29)

**Decision:** opencode is the baseline for the experience. Varuna is not rebuilt on top of
it. We use its code inside ours: the published Rust library `opencode-ai` becomes the way
Varuna talks to models, and logic that exists only in TypeScript is translated into Rust.
Teerth approved this on 2026-12-29: "yes we can and their typescript thing we can replicate
it in rust ... logics are important". The same day: no shortcuts, the long route.

**Rationale:** opencode is MIT, covers far more providers and cases, and handles requests
more completely (20 gaps were listed that day). Writing all of it again would be slower and
worse. Its working part is a TypeScript server, though, so taking the whole repository over
would drop or rewrite about 47,000 lines of Rust and undo the one-file install.

**Consequences:** copied or translated parts name their source file, and `THIRD_PARTY.md`
and `licenses/opencode.txt` carry the notice. The library is young (0.1.1), so its version is
pinned and it stays behind `ModelBackend`: the loop, the log and the eval never see its types.
Our permissions, secrets, checks and cost limit stay ours. Not taken: opencode's name, its
sign-in ids, its place on Google's list, and its free models, which "require OpenCode".

**Alternatives considered:**
- *Take the whole repository over.* Rejected: everything at once, but a TypeScript product
  that follows a very large project, not Varuna.
- *Use its Rust window.* Not possible alone: unreleased, and it needs the TypeScript server.
- *Write everything ourselves.* Rejected by the owner.
