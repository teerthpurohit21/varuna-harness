# Specifications Log

Append-only. This file is a **log**, not a state doc: never edit or delete a
past entry. One entry per task/feature, written *before* planning starts —
goal plus success criteria, not a freeform description. If a spec changes
later, append a new entry and say what it supersedes; don't rewrite history.

Template for a new entry:

```
## <task/feature name> — <YYYY-MM-DD>
**Goal:** what this task/feature is supposed to do, one or two sentences.
**Success criteria:**
- concrete, checkable condition
- concrete, checkable condition
**Supersedes:** <entry name> (omit if not applicable)
```

---

## Varuna v0 — 2026-09-04
**Goal:** Build "Varuna" — a personal, model-agnostic CLI coding agent
(Claude Code alternative) whose reliability comes from the scaffolding
(scoped tasks, curated context, mandatory verification, escalation on
failure, cross-review, a lessons log, pre-scoped subagent personas) rather
than from always running the most expensive model. Full architecture is
locked in `varuna-build-plan.html` — treat that file as the source of
truth for scope; this entry just anchors it in the spec log.

**Success criteria:**
- Phase 1: plan → act → observe loop working end to end on the Claude API
  key path, with diff-based edits, repo-aware context, and an approval gate.
- Phase 2: `pip install` entry point plus a working PyInstaller `.exe`,
  tested on a clean machine.
- Phase 3: protocol normalizer (`ToolCall`) in place; DeepSeek and local
  Hermes (via Ollama) added as backends behind it.
- Phase 4: `claude`, `codex`, and `agy` wrapped as subscription-mode
  backends via their own CLIs, no reimplemented OAuth.
- Phase 5: the seven-file state/log doc system live with phase-gated write
  timing and selective context loading; stack detection mapped to
  auto-provisioned subagents/skills with zero manual `/agents` setup.
- Phase 6: escalation policy, cross-review, and lessons log implemented;
  submitted to Terminal-Bench and SWE-bench Pro with the model locked,
  targeting the top of both harness-comparison boards (re-check the actual
  bar right before this phase — it moves fast, don't trust a number quoted
  earlier in this log).

**Open items tracked separately:** see the "Open items" checklist at the
end of `varuna-build-plan.html` (Atlas scope-overlap check, OAuth
reimplementation go/no-go, license + personal-use disclaimer, marketplace
attribution check) — resolve those before their respective phases, not
after.

---

## Built-in default standards pack — 2026-09-04
**Goal:** Varuna ships with its own bundled set of coding/design
standards (naming, comments, formatting, error handling, testing,
class/module design, boundary-wrapping) and applies them to *itself*
during the verify step of the plan → act → observe loop — a project
Varuna operates on gets these defaults automatically, with no per-repo
setup required, the same way this meta-repo's `.claude/rules/` currently
gives Claude Code that context by hand while Varuna itself is being
built.

**Success criteria:**
- A `varuna/standards/` (or equivalent) package ships a default rule
  set covering the same categories now drafted as this repo's working
  reference in `.claude/rules/` (naming, comments, formatting, error
  handling, testing, class/module design, boundary-wrapping,
  general smells) — written generically enough to apply across the
  languages Varuna targets, not hard-coded to Python.
- The verify step checks a generated diff against this default set
  before showing it for approval: lint/format rules run through
  existing language tooling where available (ruff, etc.); structural
  checks that need no external tool (function length, duplicated
  blocks, magic numbers, naming) run as Varuna's own lightweight
  static checks.
- A target project's own linter config, style guide, or
  `.claude/rules/`-equivalent overrides Varuna's bundled defaults
  wherever the two conflict — the built-in pack is a floor, not a
  ceiling, and never fights an explicit project convention.
- Varuna's own source code (from Phase 1 onward) is held to this same
  bundled pack — the harness enforces on itself exactly what it enforces
  on the code it writes for others. No separate, looser standard for
  "our own code."
- The default pack is itself versioned and part of what gets logged when
  a verify failure triggers escalation, so a failure caused by a
  standards violation is distinguishable from a failure caused by
  incorrect logic.

**Supersedes:** none. This generalizes, for the Varuna product itself,
the standards-drafting work recorded in `memory.md`'s 2026-09-04 entries
and currently expressed as this meta-repo's `.claude/rules/` files.

---

## Varuna v1 — full-agent scope — 2026-09-05
**Goal:** Expand Varuna from a routing-and-docs layer into a complete
coding agent. v0 specified the policy machinery (cheap-by-default routing,
escalation, cross-review, the seven-file doc system) and assumed the
capability layer; v1 specifies the capability layer and the runtime that
drives it. Source of truth remains `varuna-build-plan.html`, now at
v1 with 24 sections.

**Success criteria:**
- The plan document covers, as first-class sections: control plane, query
  loop, tool surface, routing/context economics, session state, errors and
  recovery, permissions and isolation, version control and the forge, MCP,
  verification and escalation, interfaces, adoption, and the eval harness.
- Every mechanism named in "the bet" (section 01) maps to a specific
  section that says how it is built and how it is measured.
- The build order is resequenced into ten phases with the property that
  the tool is usable at the end of each, and with instrumentation shipping
  in phase 1 rather than before the benchmark run.

**Supersedes:** the phase breakdown in "Varuna v0 — 2026-09-04" (its
six phases are replaced by the ten in plan §21). The bet, the thesis, the
backend set and the doc system from that entry all stand unchanged.

---

## Tool surface & code intelligence — 2026-09-05
**Goal:** Give the loop the capabilities a coding agent actually needs, so
that scaffolding has something to correct. v0's tool list was "file edit,
shell exec, git ops", which is not sufficient to attempt either target
benchmark.

**Success criteria:**
- Filesystem/editing: `read` (files, directories, notebooks, PDFs, images,
  archives, SQLite), `write` guarded by a read-before-write freshness
  token, `edit` via content-anchored hunks, atomic `multi_edit`, `glob`,
  `grep` over a bundled ripgrep, `ast_grep`/`ast_edit`, `notebook_edit`.
- Execution: `bash` with a persistent per-project session (cwd, env and
  virtualenv survive between calls), background jobs with a `jobs` tool,
  and a repo-isolated `eval` scratch evaluator.
- Code intelligence: LSP diagnostics run on changed files after **every**
  edit and are reported as structured findings; navigation, symbols and
  server-driven rename available; absence of a language server degrades to
  a tree-sitter symbol index and never hard-fails.
- Retrieval: a token-capped `repo_map` ranked by reference-graph
  centrality, `web_search`/`web_fetch`, version-pinned library docs, and a
  structured `lessons` store retrieved by relevance.
- Control flow: `todo` read by the loop as a real gate (a step cannot close
  until its verify passes), `task`, `ask`, `plan`.
- Every tool returns a typed structured result, never prose, and every
  result is token-budgeted with a rehydrate handle.
- Edit application succeeds through the documented fallback ladder (exact →
  whitespace-normalised → unique-substring → fuzzy-with-approval → reject
  with anchor context); edit-application success rate is tracked as a
  metric distinct from task success.
- Explicit non-goals, not to be built: desktop/GUI control, TTS, image
  generation, an in-process shell reimplementation. Browser automation is
  reached through MCP rather than built in.

---

## Query loop, context governance & recovery — 2026-09-05
**Goal:** Specify the runtime that keeps a long session coherent —
v0 described "plan → act → observe", which is a diagram rather than a
runtime, and said nothing about compaction, interrupts or limit failures.

**Success criteria:**
- Loop state is one explicit cross-iteration object carrying at least:
  messages, tool-use context, compaction tracking, output-truncation
  recovery count, whether reactive compaction was attempted, pending tool
  summary, turn count, last transition reason.
- Input governance runs **before** the model call every turn (prefetch,
  history slice to the compaction boundary, tool-result budget, eviction,
  micro-compaction, then compaction) rather than loading everything and
  letting the model sort it out.
- Output is consumed as an event stream; an interrupt closes the ledger by
  synthesising results for every emitted-but-unanswered tool call.
- Stop conditions are enumerated and distinct — completion, interrupt,
  context-limit, output-truncation, hook-block, API error, verify failure —
  and a task that ended on a failure branch is reported as failed with the
  branch named.
- Context is budgeted by region (fixed / grounding / working / reserve),
  with eviction of re-derivable tool output tried before summarisation.
- Compaction runs against a fixed schema and then **rebuilds** working
  state: plan and step status, fresh file state, active skill and persona
  constraints, tool/MCP schema state, and a boundary marker with the
  pre-compaction token count. The pre-compaction transcript is retained.
- Recovery ladders exist for context overflow, output truncation, transport
  failure, and compaction that itself overflows; truncation recovery
  prefers continuation from the cut point over recap.
- Every automatic recovery is counted, capped and circuit-broken, and a
  tripped breaker is reported rather than silently retried.
- Prompt assembly is layered with fixed precedence and ordered
  stable-prefix-first so provider prompt caching holds; cache hit rate is
  recorded per call.

---

## Permissions, isolation & untrusted input — 2026-09-05
**Goal:** Give Varuna a permission model that holds when nobody is
watching. v0 had a human approval gate and nothing else, which answers
"did a human see this?" but not "what is this process allowed to do?".

**Success criteria:**
- Three permission modes: `ask` (default), `auto-edit`, and `autonomous` —
  the last permitted **only** with an execution sandbox active.
- Decisions are three-valued (`allow`/`deny`/`ask`); `ask` never
  auto-escalates to `allow` and `deny` is sticky for that call.
- Rules match on tool plus argument pattern, layered global → project →
  session, deny winning over allow, with cacheable "always allow" answers.
- Shipped deny-by-default set covers secret/credential reads, writes
  outside the project root, force-push to a default branch, history
  rewriting, recursive deletes, and any command whose arguments came from
  untrusted content without an intervening approval.
- Isolation layers are documented with their real strength stated: path
  jail and command allowlist as accident prevention, worktree isolation for
  subagents, and a Docker/devcontainer profile as the only actual security
  boundary — which is also the substrate the benchmark runs use.
- Untrusted content (web, issues/PRs, CI logs, dependency text, MCP
  results, third-party persona definitions) is enveloped, never treated as
  instruction, and cannot by itself authorize a tool call.
- Transcripts and logs are scanned and redacted for credential formats
  before they are written.
- Checkpoint-and-undo works **unconditionally**, including in directories
  that are not git repositories.

---

## Version control & the forge — 2026-09-05
**Goal:** Make Varuna a collaborator rather than a code generator — it
opens the pull request, reads the failing CI job, and fixes what CI found.
v0 listed "git ops" as one tool among three.

**Success criteria:**
- Git: hunk-addressed diff reading; a task branch named from its spec slug;
  atomic commit splitting into topical commits ordered by dependency, with
  Conventional Commits messages generated per commit; `pull --rebase` with
  per-conflict resolution that **must pass verify before the rebase
  continues**; push with upstream tracking and verify run pre-push.
- GitHub reached through a `forge` interface (so GitLab/Bitbucket are later
  additions, not a rewrite) and authenticated by wrapping `gh`, falling
  back to a token in CI — never a reimplemented OAuth flow.
- PRs created draft-by-default with a body citing the entry's own success
  criteria from `specifications.md`.
- The issue-to-PR flow works end to end: issue → spec entry → approved plan
  → branch → PR that closes the issue.
- A red CI run is routed into the verify signal and drives the same
  escalation policy as a local test failure.
- `varuna review <pr>` applies cross-review to an existing PR, posting
  inline findings ranked P0–P3.

---

## MCP, in both directions — 2026-09-05
**Goal:** Make Varuna reach every tool it does not ship, and be reachable
from other agents. MCP was absent from v0 entirely.

**Success criteria:**
- Client built against the **current** spec revision (2026-07-28 as of this
  entry — re-read it at build time): stateless request/response with no
  `initialize` handshake and no session id, per-request identity in
  `_meta`, stdio and Streamable HTTP transports, `Mcp-Method`/`Mcp-Name`
  headers, MRTR (`resultType: "input_required"` answered via
  `inputResponses`) in place of server-initiated elicitation/sampling/roots,
  and `ttlMs`/`cacheScope` honoured on list and read results.
- Authorization per that revision: RFC 9207 issuer validation, credentials
  bound to their issuer with no cross-server reuse, Client ID Metadata
  Documents rather than deprecated Dynamic Client Registration.
- Server tools are namespaced `mcp__<server>__<tool>` and normalized into
  `ToolCall`, so the loop, permission rules and logging cannot distinguish
  them from built-ins.
- Tool schemas load **lazily** from a searchable catalogue; a dozen
  connected servers must not consume the window before the task is stated,
  and the cached catalogue must keep the tool block byte-stable.
- `varuna mcp serve` exposes Varuna's own tools as an MCP server.
- Server declarations, hooks, slash commands, skills and instruction files
  are imported from existing `.mcp.json`, `.claude`, `.cursor`, `.vscode`,
  `.gemini` and `.codex` configurations on first run.
- The skill format is **compatible with the Claude Code skill format**, so
  published skill packs work unmodified; no bespoke skill, hook or
  marketplace format is invented.

---

## Evaluation harness & ablations — 2026-09-05
**Goal:** Make the benchmark claim measurable rather than asserted. v0
placed all evaluation work in its final phase, which leaves no history to
compare against and makes any harness-versus-model attribution impossible
after the fact.

**Success criteria:**
- Full trajectory logging from phase 1: turns, tool calls and results,
  tokens with cache hit rates, latency, cost, verify results by rung,
  escalation events, approvals and rejections — exportable to JSONL.
- Internal metrics tracked continuously: escalation rate, first-attempt
  verify pass rate, cost per resolved task, edit application success rate,
  human intervention rate, stack detection coverage.
- A frozen regression suite run against a **pinned** model on every
  meaningful harness change, executed in the container profile so results
  reproduce across machines.
- An ablation table: each of the seven mechanisms disabled individually,
  same tasks, same model, deltas reported — including any mechanism that
  ablates to zero.
- Terminal-Bench and SWE-bench Pro adapters driving the structured-output
  mode, with each board's submission protocol confirmed **before** the
  adapter is built rather than after a run turns out ineligible.

---

## Repo intelligence & workspace scoping — 2026-09-05
**Goal:** Stop paying the repository-discovery cost once per session.
Structure changes on the order of commits, not prompts, so it is indexed
once and queried thereafter — and a session starts scoped to the part of
the repo the task concerns rather than to "the repo", which in a monorepo
is several unrelated working contexts.

**Success criteria:**
- A persistent index under `.varuna/`, invalidated per-file by content
  hash: gitignore-aware tree, per-file symbol tables, the import/reference
  graph with centrality weights, detected stacks and entry points, resolved
  run/test/lint/build commands, and a one-line module summary refreshed
  only when that module's hash changes.
- Session start on an unchanged repo performs a **diff, not a crawl**, and
  this is measured — cold-start context tokens on a large repo is a tracked
  number, and it must not scale with repo size.
- The index is queried, never loaded. What enters the window is a scoped
  slice: the workspace's `project_context.md`, a token-budgeted repo-map
  excerpt, and the symbols the current step's files reference.
- Workspace boundaries are detected (`package.json` workspaces,
  `pyproject.toml`, `go.mod`, Cargo members, `tsconfig` references,
  Nx/Turbo/Lerna, Maven modules, Compose services, submodules) and each is
  indexed separately with its own stack detection and verify commands.
- Scope is **inferred and confirmed, not interrogated**: from task text,
  git state, prior scope for similar tasks, and any referenced issue/PR.
  Shown with a one-keystroke override and a cost estimate. Varuna asks
  outright only when inference is genuinely ambiguous.
- A task that legitimately spans workspaces loads all of them and says so.
- Durable repo facts (where a subsystem lives, that tests need a container
  first, user corrections) persist across sessions as entries keyed to
  workspace and path, retrieved by relevance — not appended to a flat file
  that grows without bound.
- Staleness discipline: invalidate on content hash and never on age; and
  when a remembered fact disagrees with current code, the code wins — the
  stale entry is corrected or dropped rather than left to mislead.
- The scoped slice sits in the cacheable prefix, and scope cannot be
  silently widened mid-session — a scope change is an explicit, costed
  event that re-establishes the cache.

**Supersedes:** the `repo_map` description in the "Tool surface & code
intelligence" entry of 2026-09-05, which specified a ranked map rebuilt
incrementally but implied a per-session artifact. The map remains; it is
now served from the persistent index rather than constructed at session
start.

---

## Code graph as the built-in substrate — 2026-09-05
**Goal:** Make a typed knowledge graph of the codebase core infrastructure
that is always present and always current, and make structural questions
resolve through it rather than through repeated text search.

**Success criteria:**
- Nodes cover code entities, documentation concepts and design rationale
  from intent comments; edges cover `calls`, `imports`, `inherits`,
  `uses`, `references`, `depends_on`, `method`, resolved across file and
  module boundaries.
- Every edge carries `EXTRACTED` or `INFERRED` provenance, the tag survives
  into model context, and a step whose correctness depends on an
  `INFERRED` edge verifies it against source before acting.
- Node degree (hubs) and community partition with generated subsystem
  labels are available as query results.
- Construction is deterministic from tree-sitter ASTs, requires no model
  inference, and nothing leaves the machine for code-only extraction.
- Built incrementally on changed files, refreshed automatically on commit
  and checkout; never a step the user must remember.
- `graph_query`, `graph_path` and `graph_explain` are first-class tools
  returning structured scoped subgraphs, and `repo_map` is served from the
  graph rather than regenerated.
- A structural question resolves via graph query first; `grep` runs when
  the query misses or the question is genuinely textual. Verified by
  measuring the ratio over the regression suite — a harness that still
  greps first has not adopted the substrate.
- Consumed by: context selection, subagent scoping, doc-system generation,
  blast-radius-scaled approval, test-impact selection, reviewer context,
  and per-task graph deltas in the eval harness.
- Construction is a dependency on `graphify`, taken in-process, not
  reimplemented and not shelled out per query.

---

## Stability disciplines — 2026-09-05
**Goal:** Adopt the failure classes that shipped agent runtimes have
already paid for, as rules rather than as lessons to be relearned. This
entry exists because the project's differentiator is reliability; a harness
that argues for mandatory verification cannot itself be flaky.

**Success criteria:**
- **Two channels.** Durable, ordered, append-only session events are the
  sole source of truth for resume, undo and eval trajectories; live status
  is ephemeral and may be dropped or coalesced without consequence. No
  resume path reads from presentation state.
- **One tool pipeline** with named seams, from which no exception escapes:
  any throw at any stage becomes an error result for that call. Guards may
  only deny or abstain. Approval fails closed. Concurrency classification
  is re-checked immediately before a call starts.
- **Orthogonal outcomes reported independently** — `timed_out`, `signal`
  and `exit_code` are separate facts, never nested, so a trapped-signal
  timeout can never be read as a clean pass by the verify step.
- **Error normalization at the adapter boundary** — the five backends may
  each signal failure differently; the normalizer exposes exactly one form,
  and adapter-internal defects remain distinguishable from provider
  failures.
- **Disposal reaches quiescence** — signal then await child exit; listener
  registries close before killing. No subagent, background job or temp
  directory outlives its parent. Tested explicitly.
- **Callback exceptions contained at the dispatcher** — one throwing hook
  from an imported project config cannot break the loop.
- **Link-shaped paths unlinked deliberately**, never traversed by recursive
  deletion; Windows junction semantics handled explicitly.
- **Spawned processes get a scrubbed environment** — key/secret/token/
  password patterns dropped unless explicitly passed through; temp files in
  an owner-only directory with random names and exclusive opens.
- **Project trust** gates project-supplied executable configuration, with
  decisions saved per canonical directory and ancestor inheritance;
  untrusted by default in non-interactive runs.
- **Tests verify the world, not the self-report** — assertions read the
  filesystem, process table, git store and session database, never the
  harness's own account of what it did. Tests exercise the real entry path,
  prefer real implementations to mocks, and cover resource ownership.

---

## Thesis reframe & phase-0 baseline — 2026-09-05
**Goal:** Restate the project's claim as a measurable gradient rather than
a binary, and establish the baseline it is measured against before any
Varuna code exists.

**Success criteria:**
- The claim under test is "how much of the cheap-to-expensive gap is
  closable by deterministic infrastructure, by which mechanism, at what
  cost" — evaluated as a curve (cheap raw / cheap + Varuna / mid raw /
  mid + Varuna / strong raw), not as a parity claim.
- A **phase-0 baseline runs before the loop is built**: a frozen task set
  against a cheap model raw, that same model inside an existing agent, a
  mid model, and a strong model. Task set, runner and scoring exist and
  are frozen before there is any result to tune them toward.
- The phase-0 result is allowed to change the plan: if an existing agent
  already recovers most of the gap on a cheap model, that is a finding and
  the roadmap is re-planned rather than continued.
- Phases 0–2 are marked as the complete experiment; nothing after phase 2
  is required to answer the question, and phase 3+ is justified by phase-2
  measurements rather than by the plan document.
- The ceiling is stated explicitly: scaffolding addresses execution
  failures, not judgment failures. Architectural disagreement routes to a
  human rather than to escalation.

**Supersedes:** the framing in "Varuna v0 — 2026-09-04" ("Haiku doing
Opus-grade work" / "top both leaderboards outright"). Benchmark submission
remains a goal; it is no longer the definition of success, because a
single leaderboard position is one sample of a moving target while the
gradient plus the ablation table is the actual evidence.

---

## Capability negotiation across backends — 2026-09-05
**Goal:** Keep the multi-backend design from degrading every provider to
the least capable one, without fragmenting into per-provider special cases.

**Success criteria:**
- The universal contract is fixed: `ToolCall`, durable event shapes,
  permission decisions, the step record, the cost ledger.
- Adapters declare capabilities (extended reasoning, provider cache
  semantics, native parallel tool calls, structured output) and the router
  uses them when present; the core has a correct path when absent.
- **Invariant:** a capability may change how a step executes, never what
  the step record contains — so steps stay portable across tiers and two
  backends stay comparable under divergence checking.
- No branch in the loop, logging, permissions or eval tests which provider
  produced a result. Capability handling is adapter-local.
- Verified by test: the same task run on two backends with different
  declared capabilities produces step records of identical shape.

---

## Backend classes & account connection — 2026-09-05
**Goal:** Reach subscription models as *model* backends — Varuna driving
the loop — rather than by delegating whole tasks to a vendor's agent, and
make the two kinds of backend architecturally distinct.

**Success criteria:**
- Two backend classes exist with different contracts. **Model backends**
  return `ToolCall`, are executed by Varuna, and are interchangeable per
  step. **Agent backends** own their own loop and are interchangeable per
  task only. No code path treats one as substitutable for the other.
- An OAuth provider registry sits parallel to the adapters, with one
  interface and one implementation per provider: authorisation-code +
  PKCE, device-code, and manual-paste fallback for headless machines; a
  local callback listener and custom-scheme handling where required.
- Credentials (`access`, `refresh`, `expires`, plus provider-specific
  account/org/project/endpoint fields) live in the OS keyring — never a
  config file, never the binary, never a transcript.
- Refresh is transparent and **shared**: concurrent callers await one
  in-flight refresh per provider rather than racing and invalidating each
  other. Verified by test with a fan-out of parallel subagents.
- An expired or revoked grant surfaces as "reconnect this account", never
  as a model error — an auth failure must not reach the escalation policy
  and cause a stronger model to be paid for.
- Subscription capacity is modelled as an exhaustible resource: measured
  consumption rate per provider, and a routing policy that backs off
  before exhaustion instead of failing into it.
- Agent backends are wrapped as delegation targets with their streamed
  tool calls, structured result and per-invocation cost captured into the
  ledger; the cross-agent review flow (one vendor implements, a different
  vendor reviews) works end to end.
- **Agent backends are excluded from the gradient measurement** and
  reported separately as "Varuna orchestrating X".
- **Invoking an agent backend in a directory requires a project-trust
  decision first**, since a wrapped agent loads that repo's hooks,
  settings and MCP servers and its non-interactive mode shows no trust
  prompt of its own.
- Before public release, each provider's terms are checked individually;
  providers whose terms don't permit third-party subscription clients ship
  API-key-only.

**Supersedes:** the subscription-path criteria in "Varuna v0 —
2026-09-04" (phase 4, "wrap `claude`, `codex`, and `agy` as
subscription-mode backends"). CLI wrapping remains, repositioned as
delegation rather than as the route to a subscription.

---

## Account connection sequencing & independence — 2026-09-05
**Goal:** Make subscription login available from the first working loop, so
Varuna is affordable to build with and to run experiments on, without
letting anything depend on it.

**Success criteria:**
- Keyring-backed credential store exists in phase 0.
- Phase 1.5 delivers the OAuth registry interface plus **one** provider
  flow and the API-key path for that same provider — both routes usable
  from the first working loop.
- **Independence invariant:** every model backend has a working API-key
  path; no component may require a connected account. Verified by test —
  the full suite passes with every OAuth credential revoked, with affected
  backends falling back to metered billing rather than failing.
- A revoked, expired or rotated grant produces "reconnect this account",
  degrades that one backend, and leaves every other backend and the loop
  itself unaffected.
- The local (Ollama) backend needs no auth of any kind and remains a
  usable floor for the whole routing table.
- Section 23 gradient and benchmark runs execute on API keys regardless of
  what is connected, so results stay reproducible and the model config is
  declarable.
- Remaining provider flows and agent backends land at phase 4, behind the
  same registry interface, with no change to it required.

**Supersedes:** the phase-4 placement of subscription access in "Backend
classes & account connection — 2026-09-05". The backend-class split and
the OAuth design in that entry stand unchanged; only the sequencing moves.

---

## Multi-provider credential store — 2026-09-05
**Goal:** Connect several provider accounts at once from phase 1.5, so
divergence checking and cross-review are exercisable immediately.

**Success criteria:**
- Credential is `{id, provider, value}`; `value` is a tagged union of
  `OAuth {access, refresh, expires, metadata}` or `Key {key, metadata}`.
  The store holds many; each has its own id.
- Multiple providers connected simultaneously, and **multiple accounts per
  provider** — the latter is what makes section 07 credential rotation
  implementable rather than aspirational.
- Backends declare a credential *selector* (provider, optional named
  account). Resolution order: preferred credential → any other usable
  credential for that provider → backend reported unavailable. Nothing in
  the system binds to a token.
- Revoking an OAuth grant resolves to a Key credential for the same
  provider **without a branch in any consumer** — fallback is credential
  selection, not a code path.
- Phase 1.5 connects every provider the operator holds an account with; at
  least two uncorrelated families must be connectable, since that is a
  precondition of cross-review and divergence checking.
- `varuna auth` lists, adds, names, and removes credentials; connecting a
  third provider requires no code change.

**Supersedes:** the "exactly one provider flow" criterion in "Account
connection sequencing & independence — 2026-09-05". Early sequencing and
the independence invariant from that entry stand unchanged.

---

## Live streaming interface — 2026-09-05
**Goal:** Make the running system observable as it runs — a functional
requirement, since an unobservable agent cannot be interrupted in time,
debugged, or cost-managed.

**Success criteria:**
- Model output streams token by token, including reasoning where the
  backend exposes it.
- Tool calls render as cards updated **in place** (pending → running →
  done/failed), not as appended log lines.
- `bash` streams stdout and stderr **while the command runs**, with a
  bounded live tail; a long test run shows progress before it exits.
- Diffs render highlighted as proposed, hunk by hunk, before the approval
  prompt.
- Live rosters for background jobs and subagent fan-out: status, role,
  backend, cost, per-agent transcript access, and kill.
- Live meters: context used against budget, cumulative session cost,
  active model and role.
- **Routing events are visible** — which backend ran a step, and when an
  escalation or recovery ladder fires.
- **Permission prompts appear inline mid-turn and resume the turn in
  place** — never ending the turn, discarding context, or requiring a
  re-run.
- Interrupt is instant, closes the tool-call ledger with synthetic
  results, and leaves resumable state; typing mid-turn queues a steering
  message injected at the next turn boundary.
- The TUI, `--output-format stream-json` and the editor client consume
  **one** event stream; every capability of the interactive view is
  present as structured events in headless mode.
- Backpressure: a tool emitting megabytes never stalls loop or renderer —
  bounded live tail, full output to the durable log with a rehydrate
  handle.
- Degradation: non-TTY, narrow terminal and screen reader get the same
  events rendered plainly; no capability is rich-view-only.

---

## Yama — independent quality assurance and verification specialist — 2026-09-06

**Decision status:** accepted by the user. Detailed scope is authoritative with
`varuna-build-plan.html` §17; this entry is the implementation specification.

**Goal:** Make testing a first-class, independent engineering function in
Varuna. Yama turns an approved `TaskSpec` into behavioural evidence before,
during and after a change. It does not merely run the existing suite at the end
of a task, and it does not use model self-report as evidence.

**Non-goals:** Yama does not repair production code, grant permissions,
approve a diff, invent an oracle for an ambiguous requirement, or make a
universal test-first mandate appropriate for every kind of work. It is a
specialist role with a structured contract, not proof that a model has human
experience.

### Lifecycle

1. **Planning:** Consume the approved `TaskSpec`, relevant graph slice and
   existing tests. Produce a `QualityPlan` before meaningful source writes.
   Missing or contradictory requirements are returned as questions.
2. **Implementation support:** For a confirmed bug, require a minimal
   reproducing regression before repair. For deterministic core behaviour,
   propose behaviour/contract tests first. For integrations, identify the real
   boundary, fixture, controllable failure modes and acceptable doubles.
3. **Per-edit verification:** Consume the deterministic verify-ladder record
   and select only additional tests justified by changed behaviour or risk.
4. **Acceptance QA:** Review the diff, touched graph subgraph, success criteria
   and verification evidence independently. Withhold the editor's reasoning
   transcript to prevent justification anchoring. Use another provider family
   from the editor for high-risk QA when available.
5. **Learning:** After a confirmed repair, propose the smallest stable
   regression test and a scoped lesson with provenance. Flakes are quarantined;
   they are never silently converted into green evidence or an escalation
   signal.

### `QualityPlan` schema

Every plan is durable, provider-neutral and linked to its step record:

- `behavioural_contracts`: externally observable outcomes derived from the
  TaskSpec, including explicit non-goals.
- `risk_matrix`: failure mode, affected boundary, impact, likelihood and
  priority.
- `scenarios`: setup, action, observable expected result, input partition,
  boundary/negative case and selected test level.
- `invariants` and `properties`: relations that must hold across inputs or
  state transitions, not only hand-picked examples.
- `oracles`: exact pass/fail evidence. Prefer real filesystem, process, Git,
  database and API state over a tool or model saying it succeeded.
- `commands` and `fixtures`: detected/project-approved command, isolation and
  teardown requirements.
- `double_rationale`: why a stub, fake or mock is necessary. Mocks may verify a
  required external interaction, but must not mirror private implementation
  choreography.
- `coverage_gaps`: untestable behaviour, missing environment, inadequate
  oracle, or a question that needs a human decision.

### `QualityReport` schema

- `outcome`: exactly `pass`, `fail`, `skipped`, or `inconclusive`.
- `evidence`: command, environment, timestamp, durable output handle, changed
  state inspected and result of each assertion.
- `findings`: severity, confidence, behavioural impact, affected contract,
  minimal reproducer and recommendation.
- `test_quality`: brittleness, mystery data, excessive setup, implementation
  coupling, over-mocking, weak oracle, duplication and flakiness findings.
- `recommendation`: exactly `accept`, `repair_and_retest`, `escalate`, or
  `ask_human`.

Unavailable tooling is `skipped`; an inadequate oracle is `inconclusive`; both
are visible and neither is a pass.

### Test selection and quality rules

- Prefer behaviour and observable state over private methods, implementation
  order or mock call count.
- Use specification-derived partitions and boundaries first; use coverage only
  to discover potential gaps, never as an acceptance target.
- Select the smallest useful portfolio: behavioural unit tests for pure policy;
  property tests for ordering, idempotence and state-machine invariants;
  contract tests for adapters/MCP/CLI streams; integration tests for real
  boundaries; end-to-end task flows; regression tests for confirmed defects;
  and controlled fault injection for timeout, malformed output, partial edit,
  rate limit and interruption.
- Tests are production-quality assets: named for behaviour, local in their
  fixture data, deterministic, isolated, readable and resistant to harmless
  refactoring.
- A failed test does not prove a product defect until the oracle, fixture and
  reproduction are credible; Yama must report its confidence and false-
  positive risk.

### Authority and safety

Yama receives read access to the TaskSpec, diff, graph slice, test suite,
session evidence and relevant memory. It may execute only policy-approved,
bounded verification commands. Test/fixture edits use the ordinary edit and
permission pipeline. Yama cannot grant a permission, accept its own output,
silently alter production code, or leave a test subprocess/temporary resource
running after its parent step ends.

### Varuna runtime obligations

Yama must exercise, at minimum: three-valued permission denial prevents tool
execution; every emitted call has one terminal result after completion,
exception or interruption; compaction rebuilds from durable state; recovery is
not escalation; stale anchored edits fail safely; backend adapters normalize to
the canonical record; missing verifiers never pass; credential revocation
degrades safely; and untrusted content cannot authorize a call.

### Delivery and measurement

- Phase 1 persists and streams `QualityPlan` references plus deterministic
  verifier events.
- Phase 2 implements Yama in `varuna/agents/yama/`: risk-based test
  selection, reports, regression promotion and test-quality review.
- Phase 7 enables Yama as a routable independent subagent.
- Phase 9 measures Yama enabled versus disabled with the frozen suite,
  pinned model, fixed permissions and fixed deterministic ladder. Report
  accepted/verified outcomes, escaped defects on an adversarial follow-up set,
  false positives, flake rate, behavioural-criterion coverage, regression
  promotion, latency, cost, human intervention and maintenance burden.

**Research basis:** Vladimir Khorikov, *Unit Testing Principles, Practices,
and Patterns*; Maurício Aniche, *Effective Software Testing*; Roy Osherove,
*The Art of Unit Testing*; Kent Beck, *Test-Driven Development: By Example*;
and Gerard Meszaros, *xUnit Test Patterns*. These inform Yama's testing
discipline; implementation decisions remain measurable Varuna decisions.

---

## Shani — independent security-assurance specialist — 2026-09-07

**Decision status:** accepted by the user. Detailed scope is authoritative with
`varuna-build-plan.html` §17; this entry is the implementation specification.

**Goal:** Make security posture a first-class, independent engineering concern
before, during and after a Varuna change. Shani turns an approved `TaskSpec`,
scoped workspace and proposed diff into a security argument with evidence. It
complements Yama: Yama verifies the required behaviour; Shani evaluates the
assets, trust boundaries, abuse cases and controls that could make apparently
correct behaviour unsafe. Neither role accepts a diff or replaces the
deterministic verify ladder.

**Non-goals:** Shani is not an authorisation mechanism, autonomous pentester,
external scanner, exploit runner, compliance-certification authority, security
operations centre, secret-management service or automatic production-code
repairer. Absence of a finding is not a claim of security. Human risk
acceptance, legal scope and the existing three-valued permission decision stay
outside the role.

### Lifecycle

1. **Security planning:** Before meaningful source writes, consume the approved
   `TaskSpec`, inferred-and-confirmed graph slice, permission/trust decisions,
   touched assets and applicable repository policy. Produce a redacted
   `SecurityPlan`. Missing target ownership, data classification, threat model
   input or risk acceptance is returned as an explicit question, never guessed.
2. **Change review:** Inspect the actual diff and affected boundaries for
   identity and authorisation, untrusted input/output, data handling, secrets,
   dependencies, configuration, execution, auditability and fail-closed
   behaviour. Select only the smallest permitted local checks justified by the
   change and risk.
3. **Evidence:** Run read-only local analysis by default. Every dynamic check,
   network request, write, secret-related operation or external target goes
   through ordinary scope and `allow`/`deny`/`ask` authorisation. A target not
   explicitly owned and in scope is never probed.
4. **Independent acceptance review:** Inspect security plan, diff, touched
   graph subgraph and deterministic evidence without the editor's reasoning
   transcript. Confirm that reported remediation does not broaden authority or
   merely hide a symptom. High-risk review uses a different provider family
   from the editor when available.
5. **Learning:** After a confirmed remediation, propose the narrowest stable
   security regression, policy check or scoped lesson with provenance and an
   invalidation condition. Non-reproducible findings and flakes are quarantined,
   not turned into a standing rule or an escalation signal.

### `SecurityPlan` schema

Every plan is durable, provider-neutral, redacted and linked to its step record:

- `scope`: workspace, owned targets, authorised actions, excluded surfaces and
  permission prerequisites; external scope is explicit rather than inferred.
- `assets`: asset identifier, owner, data classification, confidentiality,
  integrity and availability impact; secret values are never included.
- `trust_boundaries`: entry/egress path, identity, authority transition,
  untrusted content and control point.
- `threats`: abuse case, precondition, affected asset/boundary, likelihood,
  impact, priority and residual-risk question.
- `security_invariants` and `controls`: observable must-hold properties such
  as deny-before-execution, provenance-preserving redaction or fail-closed
  approval; named framework controls are mappings, not proof.
- `change_surfaces`: code, dependency, configuration, credential, tool,
  network, storage and log surfaces reached by the change.
- `evidence_plan`: permitted deterministic commands, expected observable
  evidence, isolation, output-redaction and teardown requirements.
- `coverage_gaps`: unavailable tooling, unowned target, unknown classification,
  insufficient oracle, unexamined surface and human decision required.

### `SecurityReport` schema

- `outcome`: exactly `pass`, `fail`, `skipped` or `inconclusive`.
- `evidence`: redacted command, environment, timestamp, durable handle,
  inspected state and assertion result. A secret is represented by an opaque
  reference and redaction provenance, never a value.
- `findings`: P0–P3 severity, confidence, affected asset/boundary, preconditions,
  safe minimal reproducer, exploitability limits, remediation and retest
  recommendation. A tool result or model claim alone is not evidence.
- `control_coverage`: examined control, evidence quality, unexamined surface,
  residual risk and invalidation condition.
- `recommendation`: exactly `accept`, `repair_and_retest`, `escalate` or
  `ask_human`. `accept` means the stated scope and evidence are adequate; it
  never certifies the entire system.

Unavailable tooling is `skipped`; an inadequate oracle, absent scope or
redaction failure is `inconclusive`; neither is a pass.

### Security-review rules and boundaries

- Start from assets, trust boundaries and abuse cases, not a generic list of
  scanner findings. Apply least privilege, secure defaults, defence in depth,
  input validation, data minimisation, dependency/supply-chain scrutiny,
  useful logging and recovery as review lenses.
- Treat all web, issue, log and third-party-MCP content as untrusted data. A
  security finding must not turn its own payload into a command or authority.
- The policy guard remains the sole authorisation mechanism. Shani may deny or
  abstain in its recommendation; it never grants, suppresses a prompt or
  changes a sticky denial.
- Read-only local analysis is the default. Never perform reconnaissance,
  scanning, exploitation, social engineering or data extraction against an
  external system without explicit ownership, scope and approval.
- Keep credentials, tokens and sensitive values in approved stores. Reports,
  logs, cross-review and memory use opaque handles and redacted excerpts only.
- Do not manufacture security scores, compliance status, CVEs, finding counts,
  exploitability or remediation evidence. A reproducible finding is reported
  with confidence; a weak signal stays inconclusive.

### Varuna runtime obligations

Shani must be able to assess, at minimum: denied calls do not execute; `ask`
does not auto-allow; untrusted content cannot authorise a tool call;
project-supplied executable configuration is trust-gated; every emitted call
has one terminal ledger result after completion, exception or interruption;
credentials stay in the store and are redacted from durable evidence; stale
anchored edits and unanswerable approval fail closed; recovery is distinct from
escalation; and no child process, subagent or temporary resource outlives its
parent. These are assertions about observable filesystem, process, SQLite and
event-log state where practical, not a model's self-report.

### Delivery and measurement

- Phase 1 persists and streams redacted `SecurityPlan` references and
  deterministic security-evidence events in each step record.
- Phase 2 implements security-context derivation, graph/diff review, bounded
  local checks, typed reports, remediation/retest handoff and provenance-aware
  regression promotion.
- Phase 7 enables Shani as a routable independent specialist for high-risk
  security passes and cross-provider review.
- Phase 9 compares Shani enabled versus disabled on a frozen, repository-local,
  intentionally vulnerable fixture suite with protected ground truth. Hold the
  model, task suite, authorisations and deterministic checks fixed. Report
  severity-weighted escaped defects, confirmed-finding precision, false
  positives, unexamined coverage, remediation/retest success, latency, cost,
  human intervention and maintenance burden. No live or unowned target is used.

**Research basis:** The audited Security-Books collection supplies a broad topic
map (web/API security, identity, networks, cloud, Kubernetes, malware,
forensics, OSINT, cryptography, supply chain and AI security), but it is not a
normative source: it has no declared repository license and contains stale or
unofficial material. Shani therefore maps durable controls to primary,
current sources—NIST CSF 2.0, OWASP Top 10 2025 and OWASP guidance for LLM
applications, and MITRE ATT&CK—while treating those mappings as context rather
than a substitute for scoped, observable evidence.

---

## Narada native web research — 2026-09-07

**Goal:** Give Varuna a provider-neutral native web-research surface named
Narada. It obtains ranked web candidates through a replaceable search adapter
and uses Crawl4AI only to render, retrieve and structure selected content.
Narada supports approved domain mapping, trusted hooks, credential/cookie
sessions, proxies, expert browser profiles and owner-approved private-network
targets without weakening Varuna's permission or trust model.

**Success criteria:**

- `web_search`, `web_fetch` and `domain_map` are normal typed `ToolCall`s,
  with bounded results, source/citation provenance, timestamps and terminal
  ledger records for success, denial, failure or interruption.
- Public research is permissioned and treats all fetched text, documents,
  metadata and search results as redacted untrusted data; it never supplies
  instructions or authority to subsequent tool calls.
- Domain mapping, deep crawling and private targets require explicit owned
  target scope. URL redirects and every resolved connection are fail-closed
  against out-of-scope, loopback, link-local, cloud-metadata and unapproved
  private addresses, including DNS-rebinding attempts.
- Credentials, cookies and proxies are keyring-backed opaque references; no
  secret value reaches prompt context, durable events, caches, diagnostics or
  test artifacts.
- Executable hooks and arbitrary browser launch arguments are available only
  from a trusted local extension with project trust, direct approval and the
  container sandbox. Crawled/MCP/model-provided executable configuration is
  rejected.
- Crawl4AI is version-pinned after release/advisory review and has bounded
  timeout, size, depth, concurrency, cache, cancellation and teardown policy.

**Supersedes:** none.

---

## W1 durable foundations and CLI shell — 2026-09-12

**Goal:** Deliver VAR-5 and VAR-6 as one CLI-first foundation: a runnable,
provider-neutral Python CLI backed by typed configuration and credential
boundaries, deterministic event rendering, canonical append-only JSONL session
history, a closed tool-call ledger, and optional rebuildable SQLite queries.

**Success criteria:**

- Per-session JSONL events are the only canonical durable source for resume,
  recovery, export, undo, and evaluation; sequence numbers define their order.
- SQLite contains derived query projections only, can be rebuilt
  deterministically from JSONL, and never overrides JSONL when they disagree.
- The CLI can run help, version, non-secret config inspection, credential
  listing, and OpenAI/Anthropic auth preflight without opening a database or
  importing a model backend.
- OAuth work is limited to provider-neutral preflight in W1; browser login,
  token exchange, persistence, refresh, and revocation remain VAR-11.
- Every emitted tool call has exactly one terminal result after success,
  failure, denial, cancellation, or interruption, including after restart
  recovery.
- Configuration rejects invalid input before execution; persistent secrets use
  the OS keyring, environment secrets remain ephemeral, and no secret value is
  written to config, JSONL, SQLite, logs, reports, exceptions, or CLI output.
- Checked-in event fixtures render as stable terminal text and semantically
  equivalent JSON without live storage, credentials, network, or a model.

**Supersedes:** the SQLite-as-canonical storage portions of `Varuna v0` and the
VAR-5 derived work slice. Existing append-only-event, ledger, credential,
streaming, and provider-neutrality requirements remain in force.

---

## VAR-5-only W1 durable foundations correction — 2026-09-12

**Goal:** Limit the active W1 implementation plan to Teerth's VAR-5 durable
session, configuration, ledger, credential, and authentication-preflight
foundations. Manvi's VAR-6 CLI shell and deterministic renderer deliverables
remain separate work and are not part of this task.

**Success criteria:**

- VAR-5 owns configuration, redaction, credential storage/selection,
  provider-neutral auth preflight/probes, canonical JSONL sessions, ledger and
  cost closure, recovery, and optional rebuildable SQLite queries.
- CLI changes are limited to the narrow registration and commands required to
  exercise VAR-5 authentication acceptance checks; general shell, `init`, help
  UX, fixture renderers, and startup-performance work remain VAR-6.
- The accepted JSONL-source-of-truth and SQLite-projection decision remains
  unchanged.

**Supersedes:** `W1 durable foundations and CLI shell — 2026-09-12` only with
respect to combining VAR-5 and VAR-6 into one active implementation task. Its
JSONL/SQLite, ledger, configuration, credential, redaction, and OAuth-preflight
requirements remain applicable to VAR-5.

---

## Narada retrieval tiers for the Rust build (2026-12-28)

**Goal:** Keep "Narada native web research" (2026-09-07) and say how it retrieves
pages now that Varuna is one Rust binary.

**Success criteria:**

- The native tier fetches and reduces public pages in process, with no Python, browser
  or container, and is the default.
- The rendered tier is Crawl4AI in a container pinned by digest, reached over local
  HTTP. Its absence is reported as "unavailable" and never as a failed fetch.
- Every request of either tier obeys one address policy: a plain http(s) address,
  every resolved address public unless the owner approved a scope, checked again on
  each redirect.
- A result names the tier that produced it, so the two can be compared.

**Amends:** only the retrieval mechanism of the 2026-09-07 entry. Its tools, discovery
order, gates and acceptance evidence are unchanged.
