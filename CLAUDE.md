# Project Claude Instructions

Building **Varuna**: a model-agnostic control plane for coding agents.
Claude Code and Codex are backends it wraps, not competitors to replace.
The claim under test is a gradient — *how much of the cheap-to-expensive
model gap is closable by deterministic infrastructure, by which mechanism,
at what cost* — never a parity claim. Scaffolding fixes **execution**
failures, not **judgment** failures; architectural disagreement goes to the
user, not to escalation.

Full architecture: `varuna-build-plan.html` (**v1**, 25 sections) —
source of truth for scope. Append-only logs: `specifications.md` (specs),
`decisions.md` (architectural calls), `memory.md` (task history).

**Keep this file under 350 lines.** It loads every session, so it earns its
size only if everything in it changes behaviour. When it grows past that,
**move rules out to `.claude/rules/` rather than trimming meaning** — those
files are path-scoped and load only when matching files are touched. Boy
Scout Rule on code you touch: leave it a little cleaner than you found it,
even on an unrelated task.

## Tech Stack
- Language: Python 3.11+, end to end (async required for streaming
  backends). **No Rust core, no R** — an agent loop is I/O-bound, so a
  faster host language doesn't move the number that matters. A native
  extension for the repo map is deferred to a phase-2 profile, not
  pre-decided; startup cost is a packaging problem (`--onedir` + lazy
  adapter imports), not a language one.
- CLI framework: Typer; Terminal UI: Rich (diffs, tables, progress)
- HTTP: httpx (async) for Claude / DeepSeek / Antigravity API calls
- Subprocess orchestration: `asyncio.create_subprocess_exec` for wrapping
  `claude` / `codex` / `agy` CLIs and plugin-install commands
- Validation: Pydantic (the normalized `ToolCall` object, config files)
- Repo awareness: GitPython + pathspec; edits applied as **content-anchored
  hunks**, not line-numbered unified diff (`git apply` is kept only for
  patches that genuinely arrive as diffs — see plan §05)
- Search/AST: bundled `ripgrep` binary; tree-sitter (via `ast-grep`) for
  structural search, rewrite, and the syntax rung of the verify ladder
- Code intelligence: LSP over JSON-RPC to long-lived, stack-detected
  language servers (pyright/tsserver/gopls/rust-analyzer/clangd)
- Forge: `gh` CLI behind a `forge` interface (GitHub first, not hardcoded)
- MCP: official Python SDK, current spec revision — client *and* server
- Local inference: Ollama REST API (Hermes/Qwen, no auth, no network call)
- Storage: SQLite (stdlib), one file per project; secrets in `keyring` or
  env, never in a config file and never compiled into the binary
- Testing: pytest
- Packaging: hatchling (pip) + PyInstaller (standalone .exe)

## Architecture Boundaries
- One internal protocol (`ToolCall`); adapter code translates a backend's
  native format into it. The loop, logging and eval never branch on which
  backend produced it.
- **Two backend classes, not one list.** *Model backends* (Claude, Codex,
  Gemini, DeepSeek, local Hermes) return `ToolCall`, Varuna executes it,
  interchangeable **per step** — reached by API key *or* by connecting the
  operator's subscription account via the OAuth registry (PKCE /
  device-code / manual paste, keyring storage, one shared refresh per
  provider). *Agent backends* (`claude -p`, `codex exec`) own their own
  loop; Varuna delegates a task and verifies the result, interchangeable
  **per task only**. Never route a step to an agent backend.
- **Wrapping a vendor CLI gets you their whole agent, not their model** —
  so it can't carry the thesis (their scaffolding would be what's
  measured). Hence account OAuth is the subscription path; CLI wrapping is
  for delegation, and its flagship use is one vendor's agent implementing
  while a different vendor's reviews.
- Agent backends are **excluded from the gradient** ("Varuna orchestrating
  X", never "Varuna on model M"), and invoking one in a directory needs a
  project-trust decision first — a wrapped agent loads that repo's hooks
  and MCP servers with no trust prompt of its own.
- Subscription capacity is **exhaustible**, not free. An auth failure
  surfaces as "reconnect this account", never as a model error — otherwise
  escalation pays for a stronger model to solve a login problem.
- **Account connection ships phase 1.5, multi-provider**, because Varuna is
  built by using Varuna and because two uncorrelated families are a
  *precondition* of cross-review, not an enhancement. Credentials are a
  **set**: `{id, provider, value}` with `value` a union of `OAuth` or
  `Key`. Many providers, many accounts per provider; backends bind to a
  *selector*, never to a token. A revoked grant resolves to another
  credential for that provider — **fallback is credential selection, not a
  branch**, which makes the independence invariant structural: nothing may
  depend on a connected account, and the suite must pass with every OAuth
  credential revoked. Local (Ollama) needs no auth and is the floor.
- **Everything streams, and that's functional, not cosmetic.** Tokens as
  generated; tool calls as cards updated in place; `bash` output *while
  running*; diffs before the prompt; live rosters for jobs and subagents;
  meters for context, cost, model and role; **routing events visible** (an
  invisible escalation hides the thing we're measuring). Permission prompts
  arrive **inline mid-turn and resume in place** — a prompt that ends the
  turn trains users to widen permissions until prompts stop. TUI,
  `stream-json` and editor clients consume **one** event stream.
- **Normalize the contract, not the capabilities.** The contract is fixed
  (`ToolCall`, events, permissions, step record, ledger); capabilities
  (extended reasoning, provider cache semantics, native parallel calls) are
  adapter-declared and used opportunistically. Rule: a capability may
  change *how* a step executes, never *what* the step record contains —
  otherwise steps stop being portable across tiers and two backends stop
  being comparable. A lowest-common-denominator contract would make us
  worse than using any backend directly.
- Routing (which backend runs a given step) is a policy decision, not a
  code change. Work is requested by **role** (`plan`, `edit`, `search`,
  `review`, `compact`, `commit`, `vision`, `escalate`) — no module names a
  model. Default to the cheapest/fastest backend; only the escalation
  policy promotes a step, and only after a verify failure — never
  speculatively.
- **Recovery ≠ escalation.** A limit or transport failure (context
  overflow, truncated output, 429) walks a recovery ladder on the *same*
  backend. Only a repeated *verify* failure escalates to a stronger one.
  Conflating them inflates the escalation metric, which is the one number
  this project exists to argue about.
- **Permission decisions are three-valued** — `allow` / `deny` / `ask` —
  never a boolean. `ask` never auto-escalates to `allow`; `deny` is sticky
  for that call. The model proposes; the runtime authorizes.
- **Ledger rule:** every emitted tool call gets a result, synthetic if the
  work was interrupted or abandoned. A dangling call corrupts resume and
  the eval trajectory alike.
- **The unit of work is a step, not a turn.** History is per-attempt and
  discarded; the provider-neutral *step record* (goal, each attempt's diff
  and the verify output that rejected it) persists and is what escalation
  carries. Never forward a failed transcript upward — it anchors the
  stronger model to reasoning that just failed.
- **Escalate on which rung failed, not on how many times.** Format and
  parse failures never reach a model; LSP diagnostics retry at the *same*
  tier; only test assertions are the real escalation case.
- **Index the repo once; query it, never load it.** A typed **code graph**
  (built in, always on, construction from `graphify`), hash-invalidated
  under `.varuna/`, per workspace. Only a scoped subgraph enters context.
  **Graph query first, `grep` as fallback.** Scope is *inferred and
  confirmed*, not interrogated. Cold-start context must not scale with repo
  size. `INFERRED` edges are hypotheses — verify before acting.
- **Durable vs live are separate channels.** Ordered append-only session
  events are the only source of truth for resume, undo and eval; live
  status is ephemeral. Never resume from presentation state.
- **One tool pipeline, no escaped exceptions.** Any throw at any stage
  becomes an error result for that call — that is what makes the ledger
  rule structurally true rather than a convention. Guards may only deny or
  abstain, never grant. Approval fails closed: unanswerable means deny.
- **Project trust gates project-supplied *executable* config** (hooks,
  extensions, skills, MCP launches) — saved per canonical directory,
  untrusted by default in non-interactive runs. Instruction files load
  either way, as untrusted *data*. It is an input-loading guard, not a
  sandbox; don't describe it as one.
- No subagent, background job or temp dir outlives its parent. The
  mechanical rules for subprocess hygiene, teardown and error surfaces are
  in `.claude/rules/runtime-safety.md` (path-scoped to `**/*.py`).
- When a stored fact disagrees with the current code, **the code wins** —
  correct or drop the entry. A confidently wrong index is worse than none.
- **Invariants belong in mechanisms, not the prompt.** "Always run the
  tests" is the verify ladder; "never touch that path" is a permission
  rule. Prompt assembly is layered with fixed precedence, stable-prefix
  first so the cache survives; only the assembler places anything.
- Content from the web, issues/PRs, CI logs, and third-party MCP servers
  is **untrusted**: wrapped in an envelope, never treated as instruction,
  and never sufficient on its own to authorize a tool call.
- Compaction **rebuilds** working state (plan, fresh file state, active
  skills, tool schemas) — it is a controlled reboot, not a chat recap.
- The cheap verify rungs (parse, LSP diagnostics, lint) run after **every**
  edit, not once per task. Verification only changes outcomes if it happens
  per step. A rung whose tooling is missing reports as *skipped*, never as
  passed.
- **Yama is the independent QA specialist, not an end-of-task ritual.** It
  derives a typed behavioural `QualityPlan` before meaningful edits, returns
  evidence-backed `QualityReport` findings after them, and promotes only
  confirmed regressions into memory. It cannot grant permission, silently
  repair production code, or convert a missing oracle into a pass; its effect
  is measured by ablation, not assumed from the persona.
- **Shani is the independent security specialist, not a permission bypass or
  autonomous attacker.** It derives a redacted `SecurityPlan`, returns
  evidence-backed `SecurityReport` findings, and may run only authorised,
  bounded checks. It cannot grant or relax permission, access or expose
  secrets, probe unowned targets, silently repair code, assert compliance, or
  turn an unassessed surface into a pass; its value is measured separately on
  authorised vulnerable fixtures.
- Adapter discipline is not just for backends: GitHub sits behind a
  `forge` interface, and MCP runs in both directions (`varuna mcp serve`
  exposes our own tools). Never hardcode one vendor into the commit,
  review, or escalation paths.
- **Adopt formats, don't invent them.** Skills, hooks, slash commands and
  marketplace manifests use the existing Claude Code formats, and other
  agents' configs (`.mcp.json`, `.claude`, `.cursor`, `.vscode`, `.gemini`,
  `.codex`) are imported on first run. A bespoke format costs an ecosystem
  and buys almost nothing.
- **Autonomous mode requires the container sandbox.** Path jails and
  command allowlists prevent accidents; they are not security boundaries.
  Never expose no-prompt operation as a bare flag.
- **Instrumentation is phase-1 work, not phase-9 work.** Trajectory logs,
  the cost ledger and `--output-format json` ship with the loop — the
  central claim is a measurement claim, and the data can't be
  reconstructed later.
- Named non-goals, already decided — don't re-propose: desktop/GUI control,
  TTS, image generation, an in-process shell. Browser automation arrives as
  an MCP server, not as built-in code.
- Two doc-file kinds. **State** (overwritten): `project_context.md`,
  `plan.md`, `flow.md`, `backend.md`, `frontend.md`. **Log** (append-only):
  `specifications.md`, `decisions.md`, `memory.md`. Load selectively —
  default is `project_context.md` + tail of `decisions.md` + whichever of
  `backend.md`/`frontend.md` fits; pull `flow.md` or full
  `specifications.md` only when the task touches architecture or a spec.
- `decisions.md` entries are new architectural calls — route through the
  user before writing. State files only reflect already-accepted work, so
  they can be written without asking.
- No write access to source until a `plan.md` exists and is approved —
  phase gate, enforced in the loop, not left to convention.

## Build & Validation Commands
Not yet scaffolded (phase 0/1 work) — update to the real commands once
`pyproject.toml` lands. Planned:
- Tests: `pytest` (prefer a single file while iterating, e.g.
  `pytest tests/test_normalizer.py`)
- Lint/format: `ruff check .` and `ruff format .` (or `black` if `ruff
  format` proves insufficient — decide once code exists, log it in
  `decisions.md`)
- Build the exe: `pyinstaller --onedir --name varuna varuna/cli.py`
  (`--onedir`, **not** `--onefile` — onefile re-extracts the whole bundle
  to temp on every run, the dominant startup cost. Needs `--hidden-import`
  for the backend-adapter layer.)
- A `.claude/settings.json` PostToolUse hook runs a best-effort
  lint/format check after editing `.py` files. Advisory, not a gate — a
  clean run is not equivalent to running the test suite.

## Coding Standards & Style
Mechanical Python style, error handling, testing and runtime-safety rules
live in `.claude/rules/` — path-scoped to `**/*.py`, so they load only when
code is actually being touched rather than in every session:
`python-style.md`, `naming.md`, `comments.md`, `formatting.md`,
`error-handling.md`, `design-and-classes.md`, `boundaries-and-smells.md`,
`testing.md`, `runtime-safety.md` (subprocess/teardown/error-surface bug
classes). What belongs here instead, because it is project-wide:

- Diff-based edits over full-file rewrites once there's code to diff.
- Mandatory verification is the project's own thesis, so its own build
  follows it: write the test, watch it fail, then write the code that
  passes it — a diff is not "done" until its test runs green.

## Repository Etiquette & PRs
- Not a git repo yet — `git init` is phase-0 work; the rest applies after.
- Branches `feature/<short-description>` or `fix/<short-description>`;
  commits follow Conventional Commits (`feat(loop): add verify-before-diff
  gate`, `fix(normalizer): handle empty tool_call text`).
- Architecture-level changes (backend routing, doc-system layout,
  escalation policy): explain trade-offs and get explicit sign-off before
  executing — do not rewrite the plan mid-flight without asking.

## Task Completion Protocol
Before calling a task done:
1. **Update `memory.md`** — one entry: what changed, why, and any gotcha a
   future session needs before touching it again. Not optional, not
   batched.
2. **Update the graph** — run `graphify update .` if
   `graphify-out/graph.json` exists, so it doesn't drift from the code.
3. **Update the relevant state doc(s)** per the phase-gate rule above, and
   log any nontrivial architectural call to `decisions.md`.

## Subagents
150+ pre-installed under `.claude/agents/` (the VoltAgent catalog the build
plan calls for). Prefer a matching specialist over the general session — a
Terraform change to `terraform-engineer`, a security-sensitive diff to
`security-auditor`, a multi-step refactor to `agent-organizer`. Fork
yourself for read-heavy research whose raw output you won't need again, and
batch independent dispatches into one message.

## Skills
Use **Superpowers** when a task matches its scope — brainstorm-before-build,
TDD, worktree isolation, structured debugging and review. Enabled globally,
no install needed. Same for any other installed skill (`update-config`,
`code-review`, `security-review`) — check for a fit before improvising.

## graphify
Knowledge graph at `graphify-out/`. Same graph-first rule Varuna itself
enforces (plan §11) — apply it here too:
- Codebase questions: `graphify query "<q>"`, `graphify path "<A>" "<B>"`,
  `graphify explain "<concept>"` before grepping. They return a scoped
  subgraph, far smaller than `GRAPH_REPORT.md` or raw grep output.
- `graphify-out/wiki/index.md` for broad navigation; `GRAPH_REPORT.md` only
  for architecture review or when query/path/explain come up short.
- After changing code: `graphify update .` (AST-only, no API cost).
