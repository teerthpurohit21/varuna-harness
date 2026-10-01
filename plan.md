# plan.md — W1 VAR-5 + VAR-6 foundations · APPROVED 2026-09-15

**VAR-5 integration checkpoint (2026-10-01):** The approved durable-foundations
implementation is integrated on top of Manvi's merged VAR-6 work. The detailed
VAR-5-only plan approved on 2026-09-13 is preserved in
`plans/linear/teerth/VAR-5-implementation-plan.md`; its source and credential
boundaries govern this implementation. Existing CLI/config/event-renderer
contracts and tests remain. Draft PR acceptance is local and fake-transport
based; live OpenAI and Anthropic smoke evidence is pending because no matching
API keys are configured. The user explicitly selected a draft PR and asked
that Linear remain unchanged until they confirm the merge to `main`.
Handoff and verification evidence: `plans/linear/teerth/VAR-5-handoff.md`.

**State file.** This plan combines Teerth's VAR-5 durable-foundations work and
Manvi's VAR-6 CLI-shell work because Teerth is implementing both during W1. It
uses a CLI-first vertical sequence so configuration and authentication can be
exercised before the full durable runtime exists. The user approved this plan
on 2026-09-15.

The previous approved Narada plan is preserved unchanged as `narada_plan.md`.

**Progress checkpoint (2026-09-16):** CLI help, version, the non-secret `init`
project-config marker, the strict `output_format` settings schema, and read-only
project TOML parsing/validation plus the `config show` command are
implemented and verified. User-wide `config.toml` loading and precedence below
shared `varuna.toml` are also verified. Local TOML, environment and CLI value
overrides, provenance, credential commands, durable sessions, and event
writing remain. Versioned fixture events and deterministic plain-text/JSON/Rich
table rendering are implemented through `events render`, including
`--follow` to render events as they are appended to a JSONL file. Typed errors
now translate to stable exit codes (0, 1 environment, 2 invalid input) in one
place (`varuna/cli_errors.py`); the JSON output envelope remains. Connecting the
follower to the real session writer (VAR-5) at Sunday integration, and richer
presentation (cards, diffs, meters, live rosters), remain.

## Outcome

Deliver a runnable Python package and Typer CLI with deterministic text/JSON
output, typed configuration and credential boundaries, testable OpenAI and
Anthropic authentication preflight, canonical JSONL session events, a closed
tool-call ledger, restart recovery, and an optional rebuildable SQLite query
projection.

## Accepted storage contract

- Per-session JSONL event files are the canonical durable source of truth.
- SQLite is optional derived state for fast search and cross-session queries;
  it must be deletable and deterministically rebuildable from JSONL.
- If JSONL and SQLite disagree, JSONL wins.
- Live presentation state is ephemeral and is never used for resume.
- Every emitted tool call receives exactly one terminal result, synthetic when
  execution was interrupted or abandoned.

## Scope

Included:

- Typer shell, help, version, init, config inspection, auth commands, stable
  exit codes, and deterministic Rich/plain/JSON rendering.
- Strict layered TOML configuration, source-aware errors, central redaction,
  secret-free credential summaries, ephemeral environment credentials, and
  OS-keyring-backed persistent credentials.
- OpenAI and Anthropic OAuth preflight and API-key probe boundaries, verified
  with injected fake transports.
- Versioned JSONL events, writer ownership, recovery, ledger closure, cost
  records, and the optional SQLite projection/rebuild path.

Excluded:

- Browser OAuth execution, PKCE/device-code exchange, callback servers, token
  persistence/refresh/revocation; these remain VAR-11.
- Model calls, routing policy, the agent loop, tool execution, TUI, and MCP.
- Live provider/network smoke tests as a required acceptance condition.
- SQLite, rendered output, or live state acting as canonical history.

## Shared contracts to freeze first

1. Event envelope: `schema_version`, `event_id`, `session_id`, session-local
   integer `sequence`, UTC `recorded_at`, `type`, and typed `payload`.
2. Ordering: sequence is authoritative; timestamps are informational.
3. Terminal outcomes: `success`, `error`, `denied`, `cancelled`, and
   `interrupted`.
4. Credential boundary: durable summaries/references contain no secret;
   secret-bearing values exist only at the adapter boundary.
5. Rendering: one event fixture produces stable, semantically equivalent text
   and JSON without opening storage or importing a backend.
6. Expected configuration, credential, session, projection, and ledger failures
   are typed and map to stable CLI exit codes.

## Contract choices proposed for approval with this plan

- Config precedence: defaults < user TOML < shared project TOML < local project
  TOML < environment < CLI. Unknown keys fail, lists replace, and read-only
  inspection creates nothing.
- Persistent secrets require the OS keyring. Environment credentials are
  ephemeral; there is no plaintext fallback. A non-secret atomic catalog makes
  keyring entries selectable.
- Credential selection uses explicit CLI selector, resumed-session binding,
  backend selector, then a single usable candidate. Non-interactive ambiguity
  is an error; auth failure never causes model escalation.
- Sessions allow many readers and one advisory-lock-protected writer. A second
  writer receives `SessionBusyError`; W1 has no force bypass.
- Append compact UTF-8 JSON lines, flush each event, and `fsync` ledger-critical
  boundaries. Large payloads use SHA-256 blobs made durable before reference.
- Only an incomplete final line is auto-recoverable. Interior malformed lines,
  sequence gaps/duplicates, and conflicting identities raise
  `SessionCorruptError`. Preserve a rejected tail artifact, append a recovery
  event, and never rewrite valid history.
- Schema evolution uses in-memory upcasters. Projection cursors detect drift;
  corrupt SQLite files/sidecars are quarantined and rebuilt. Projection failure
  is visible but cannot invalidate a canonical append.
- Cost events use integer token/latency fields, decimal-string monetary cost,
  billing kind, pricing revision, and provider request ID. Unknown/subscription
  cost is null, not zero.
- W1 performs no automatic deletion. Archive is reversible and deletion is
  explicit, confirmed, and supports dry-run. Durable exports are redacted.
- Required auth tests use fake HTTP transports. Real network/credential checks
  are separate, explicitly authorised, redacted live evidence.

## Implementation sequence

### 0. Documentation and phase gate

1. Preserve the Narada plan as `narada_plan.md`.
2. Append the W1 JSONL specification amendment and approved decision.
3. Obtain explicit approval of this plan.
4. Establish the issue-aligned working branch from current `main`.

### 1. CLI walking skeleton

5. Add behavioural tests for clean help/version execution and lazy imports.
6. Make `python -m varuna --help` and `python -m varuna --version` work.
7. Register lazy `config`, `auth`, and future `session` command groups.
8. Add typed CLI error translation, stable exit codes, and a deterministic
   JSON-output envelope.

First checkpoint:

```powershell
python -m varuna --help
python -m varuna --version
```

### 2. Configuration, errors, and redaction

9. Test configuration precedence, unknown/malformed values, provenance, and
   read-only inspection that leaves the filesystem unchanged.
10. Implement frozen typed config models, TOML discovery, injected environment
    and CLI overrides, and secret-safe actionable errors.
11. Implement redaction before serialization, logging, exceptions, persistence,
    and CLI rendering.
12. Implement `varuna config show` and non-secret `varuna init`.

### 3. Credentials and OAuth preflight

13. Test fake-keyring behaviour: multiple accounts, selection ambiguity,
    missing keyring, partial writes, and deletion.
14. Separate secret-free credential summaries from secret-bearing resolved
    credentials; implement an injected secret backend and atomic catalog.
15. Implement environment discovery and deterministic credential selection.
16. Implement provider-neutral auth/preflight registries, `auth list`, and:

```powershell
python -m varuna auth connect --provider openai --preflight
python -m varuna auth connect --provider anthropic --preflight
```

At this checkpoint the OAuth boundary is testable; actual login is not W1.

### 4. API-key probes

17. Contract-test success, rejection, timeout, malformed response, ambiguous
    credentials, and redacted diagnostics with fake httpx transports.
18. Implement minimal provider adapters and `auth test --provider ...` through
    one provider-neutral protocol.
19. Keep live smoke tests separately marked and skipped unless explicitly
    enabled and authorised.

### 5. Canonical JSONL sessions

20. Test ordered append, reopen/resume, locks, strict replay, incomplete-tail
    recovery, hard corruption, and content-addressed blobs.
21. Implement filesystem layout, event codec, advisory writer ownership,
    durable append, strict replay/recovery artifacts, blobs, and
    create/open/read/resume/export operations.

### 6. Ledger, recovery, and costs

22. Test gap-free ordering, exactly one result, idempotent identical
    finalization, conflicting finalization, repeated interruption recovery,
    pending-call completion rejection, and cost totals.
23. Implement durable call emission before dispatch, terminal/synthetic
    results, explicit locked-session recovery, and precise cost aggregation.

### 7. Optional SQLite projection

24. Test a real temporary database for projection, cursors, restart, drift,
    corruption quarantine/sidecars, and deterministic rebuild.
25. Implement forward-only projection migrations and typed queries for
    sessions, steps, attempts, calls, results, costs, and event cursors.
26. Prove projection failure cannot overwrite or outrank canonical JSONL.

### 8. Renderers and integrated acceptance

27. Add versioned fixtures for session, call, result, error, routing, recovery,
    and cost events.
28. Implement deterministic Rich/plain and JSON renderers over the same events;
    verify that neither SQLite nor a backend is required.
29. Measure clean startup/import behaviour and remove eager heavy imports.
30. Run secret-sentinel scans across JSONL, blobs, SQLite, logs, config, stdout,
    stderr, reports, and exception text.
31. Run focused and full test/lint/format gates, update state documents, append
    `memory.md`, and run `graphify update .`.

## Acceptance evidence

- Help/version and read-only config inspection work in a clean environment;
  `init` emits valid non-secret project configuration.
- OpenAI/Anthropic preflight requires no browser, network, or token persistence.
- Auth probes are fully tested with fakes; live checks are explicitly marked.
- A session survives close/reopen and resumes from canonical JSONL.
- Interruption leaves exactly one terminal result per emitted call, even after
  repeated recovery.
- Tail recovery never rewrites valid history; interior corruption fails loudly.
- SQLite can be removed/rebuilt and never changes JSONL interpretation.
- Repeated fixture rendering produces stable text and equivalent valid JSON.
- Secret sentinels appear in no durable or presented artifact.

## Verification gates

```powershell
python -m pytest tests/cli tests/ui -q
python -m pytest tests/config tests/credentials -q
python -m pytest tests/session -q
python -m pytest -q
python -m ruff check varuna tests
python -m ruff format --check varuna tests
python -m varuna --help
python -m varuna --version
```

Unavailable tooling is skipped/inconclusive, never passed. Tests inspect real
observable files, database rows, command results, and streams rather than
accepting self-report.

## Quality, security, and handoff

Yama derives behavioural contracts before meaningful source slices and reviews
acceptance evidence. Shani reviews credentials, redaction, filesystem, locks,
recovery, projection, and optional-network boundaries; dynamic/network checks
need explicit authorisation. No secret-bearing object may leak through reprs,
validation, logs, exceptions, events, or fixtures, and no owned resource may
outlive its operation.

The handoff records the event schema, JSONL layout, projection migration,
public repository/renderer interfaces, CLI and exit-code contract, fixture IDs,
startup measurement, verification evidence, skipped live checks, residual
risks, and exact W2/VAR-11 integration actions.
