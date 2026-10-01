# plan.md — VAR-5 durable foundations · APPROVED 2026-09-13

**State file.** This plan covers only Teerth's W1 task, VAR-5. Manvi's VAR-6
CLI application shell, `init` experience, event renderers, and CLI performance
work are explicitly outside this plan. The user explicitly approved this plan
on 2026-09-13.

The previously approved Narada plan remains preserved in `narada_plan.md`.

## Outcome

Deliver the durable core that later Varuna tasks can consume without knowing
storage or credential implementation details:

- typed configuration with deterministic precedence and actionable errors;
- canonical append-only JSONL session/event history;
- an optional, rebuildable SQLite query projection;
- a restart-safe tool-call/result/cost ledger;
- structured redaction and the root exception hierarchy;
- keyring-backed credential references and API-key support for OpenAI and
  Anthropic; and
- OAuth connection preflight only.

## Relationship to VAR-6

VAR-5 may add only the narrow CLI wiring required by its acceptance commands:

```text
python -m varuna --version
python -m varuna auth list
python -m varuna auth test --provider openai
python -m varuna auth test --provider anthropic
python -m varuna auth connect --provider openai --preflight
python -m varuna auth connect --provider anthropic --preflight
```

VAR-5 does not own the general CLI shell, `init`, help UX, Rich event views,
fixture renderers, or startup-performance work. Auth commands live behind a
small exported auth sub-application so VAR-6 can register them without moving
credential/provider logic into the root CLI.

## Accepted storage contract

- Per-session JSONL event streams are the canonical durable source of truth for
  resume, recovery, export, undo, and evaluation.
- SQLite is optional derived state for fast search and cross-session queries.
  It must be deletable and deterministically rebuildable from JSONL.
- When JSONL and SQLite disagree, JSONL wins.
- Live state and rendered output are never resume sources.
- Every emitted tool call receives exactly one terminal result, synthetic when
  execution was interrupted or abandoned.

## Included scope

1. Strict layered TOML configuration with field-level source provenance,
   source-aware typed failures, and no secret values in config files.
2. Versioned event types and per-session JSONL persistence with authoritative
   sequence ordering, writer ownership, strict replay, tail recovery, and
   content-addressed large payloads.
3. Ledger events for sessions, steps, attempts, calls, terminal results, costs,
   recovery, and termination.
4. Optional SQLite projections and forward-only projection migrations for
   restart-safe/cross-session queries.
5. Central redaction before serialization, persistence, logs, exceptions, and
   CLI output.
6. Secret-free credential summaries/references, OS-keyring-backed persistent
   secrets, ephemeral environment credentials, and deterministic selection.
7. Provider-neutral OpenAI/Anthropic API-key probes and OAuth preflight.
8. Focused behavioural, restart, interruption, corruption, redaction, and
   boundary tests.

## Excluded scope

- All VAR-6 deliverables beyond the minimal VAR-5 command registration seam.
- Browser OAuth launch, PKCE/device-code exchange, callback servers, manual-code
  handling, token persistence, refresh, revocation, or multi-account OAuth
  fallback; these remain VAR-11.
- Model calls, agent loop, routing/escalation, tool execution, TUI, MCP, and
  backend adapters.
- Required live-network tests. Live credential probes are optional, separately
  marked, explicitly authorised evidence.
- SQLite or a renderer becoming a second durable authority.

## Contracts proposed for approval with this plan

### Configuration

- Precedence: defaults < user TOML < shared project TOML < local project TOML
  < environment < CLI.
- Unknown keys fail; lists replace rather than merge.
- Read-only inspection creates no file or directory.
- Validation errors identify source, dotted field, expected type, and repair
  hint without echoing rejected secret-like values.

### Events and session durability

- Envelope fields: `schema_version`, `event_id`, `session_id`, session-local
  integer `sequence`, UTC `recorded_at`, `type`, and typed `payload`.
- Sequence is authoritative; timestamps are informational.
- Sessions permit many readers and one advisory-lock-protected writer. A
  second writer receives `SessionBusyError`; W1 has no force bypass.
- Append one compact UTF-8 JSON object per line and flush every event. `fsync`
  session creation, call emission, terminal result, recovery, and termination.
- Only an incomplete final line is automatically recoverable. Interior
  malformed lines, sequence gaps/duplicates, and identity conflicts raise
  `SessionCorruptError`.
- Recovery preserves rejected tail bytes in an artifact, truncates only that
  invalid tail, appends `session_recovered`, and never rewrites valid history.
- Schema evolution uses in-memory upcasters; canonical historical lines are
  immutable.
- Large payloads use SHA-256 content-addressed blobs made durable before an
  event references them.

### Ledger and cost

- `tool_call_emitted` creates pending work; exactly one
  `tool_result_recorded` closes it with `success`, `error`, `denied`,
  `cancelled`, or `interrupted`.
- Identical repeated finalization is idempotent; a conflicting second result
  raises `LedgerInvariantError`.
- Recovery synthesizes interruption only after acquiring session ownership.
  Opening storage alone never marks another process's call interrupted.
- A session cannot complete while calls remain pending.
- Token and latency fields are integers. Monetary cost is a decimal string,
  with explicit `billing_kind`, pricing revision, and provider request ID.
  Subscription/unknown cost is null, never falsely zero.

### SQLite projection

- Projection cursors include sequence, event identity, byte position, and line
  integrity evidence sufficient to detect drift.
- Projection failure is visible but cannot invalidate a successful JSONL
  append.
- A corrupt projection and its sidecars are quarantined, then rebuilt from
  JSONL. Projection migrations never mutate canonical history.

### Credentials and authentication

- Durable `CredentialSummary`/reference types never contain secret values;
  only adapter-boundary `ResolvedCredential` values may contain them.
- Persistent secrets require the OS keyring. Environment keys are ephemeral;
  no plaintext fallback is allowed.
- An atomic non-secret credential catalog makes keyring items selectable
  without enumerating or materializing secret values.
- Selection order: explicit CLI selector, resumed-session binding, backend
  selector, then one usable candidate. Multiple candidates are a typed
  ambiguity in non-interactive mode.
- Auth failure asks for reconnection/another credential and never triggers
  model escalation.
- OAuth work stops at provider/flow preflight. Required tests launch no browser,
  exchange no token, and persist no OAuth secret.
- API-key probe tests use injected fake HTTP transports. Any live probe needs
  explicit approval and redacted evidence.

## Implementation sequence

### 0. Phase gate

1. Preserve Narada's plan as `narada_plan.md`.
2. Record the approved JSONL-canonical/SQLite-projection specification and
   decision.
3. Correct the active plan to VAR-5-only scope.
4. Obtain explicit user approval of this plan.

### 1. Shared types, configuration, errors, and redaction

5. Add failing behavioural tests for precedence, unknown/malformed input,
   provenance, read-only loading, typed errors, and secret-safe diagnostics.
6. Define frozen config/result models and the root exception extensions needed
   by session, projection, ledger, credential, and preflight boundaries.
7. Implement TOML layers with injected environment and CLI overrides.
8. Implement central exact-secret redaction plus conservative key-name/pattern
   defense before every durable or presentation boundary.

### 2. Credential boundary

9. Add fake-keyring tests for multiple providers/accounts, ambiguity, missing
   keyring, partial writes, selection, removal, and non-enumeration of secrets.
10. Separate secret-free summaries from resolved credentials.
11. Implement the injected secret-backend protocol and atomic non-secret
    catalog state transitions.
12. Implement environment credential discovery and deterministic selection.

### 3. Authentication preflight and probes

13. Add provider-neutral probe/preflight protocols and provider registration
    under `varuna/auth`.
14. Contract-test OpenAI/Anthropic preflight without browser/network/token
    writes.
15. Implement the narrow auth Typer sub-application and its root registration
    seam; do not implement VAR-6's broader shell/renderers.
16. Contract-test API-key probe success, rejection, timeout, malformed response,
    ambiguous credentials, and redacted failures with fake transports.
17. Implement OpenAI/Anthropic probes and `auth test` through the neutral
    protocol.

At task 15, OAuth preflight is locally executable. At task 17, API-key probe
behaviour is locally executable with fakes; live checks remain optional.

### 4. Canonical JSONL session store

18. Add event-envelope and filesystem-layout fixtures.
19. Test ordered append, close/reopen/resume, concurrent writer rejection,
    strict replay, incomplete-tail recovery, hard interior corruption, and
    blob-before-reference durability.
20. Implement the event codec, session layout, writer lock, append durability,
    replay/recovery artifacts, blob store, and create/open/read/resume/export
    repository operations.

### 5. Ledger, recovery, and costs

21. Test gap-free sequence, exactly-one terminal result, idempotent identical
    finalization, conflicting finalization, denial/cancellation/interruption,
    repeated recovery, pending-call completion rejection, and precise totals.
22. Implement durable call emission before dispatch, terminal/synthetic result
    events, explicit locked recovery, session completion guards, and cost
    records/aggregation.

### 6. Optional SQLite projection

23. Test real temporary SQLite projection, cursor advance, process restart,
    drift detection, corruption/sidecar quarantine, and deterministic rebuild.
24. Implement forward-only projection migrations and typed query repositories
    for sessions, steps, attempts, calls, results, costs, and cursors.
25. Prove deletion/rebuild preserves canonical interpretation and projection
    failure cannot overwrite or outrank JSONL.

### 7. Integrated acceptance and handoff

26. Run sentinel-secret scans across config, JSONL, blobs, SQLite, logs,
    reports, stdout/stderr, reprs, validation failures, and exceptions.
27. Run focused tests after each slice, then full test/lint/format gates.
28. Update state docs, append `memory.md`, and run `graphify update .`.
29. Handoff event schema, JSONL layout, projection migration, public repository
    and auth interfaces, fixtures, evidence, skipped live checks, residual
    risks, and exact VAR-6/VAR-11 integration actions.

## Acceptance evidence

- Invalid configuration fails before execution with a typed, source-aware,
  secret-safe error; read-only loading does not mutate the filesystem.
- A session survives restart and resumes from canonical JSONL.
- Simulated interruption leaves exactly one terminal result per emitted call,
  including after repeated recovery.
- Tail recovery preserves valid history; interior corruption fails loudly.
- SQLite can be removed and rebuilt, and disagreement never changes the JSONL
  interpretation.
- Config, JSONL, blobs, SQLite, logs, reports, errors, and command output contain
  credential references/redaction markers, never secret values.
- OpenAI/Anthropic API-key behaviour is verified with fake transports; live
  smoke evidence, if authorised, is identified separately.
- OAuth preflight reaches each approved provider description without browser
  launch, network access, or token persistence.

## Verification gates

```powershell
python -m pytest tests/config tests/credentials tests/session -q
python -m pytest tests/auth -q
python -m varuna --version
python -m varuna auth test --provider openai
python -m varuna auth test --provider anthropic
python -m varuna auth connect --provider openai --preflight
python -m varuna auth connect --provider anthropic --preflight
python -m pytest -q
python -m ruff check varuna tests
python -m ruff format --check varuna tests
```

Unavailable tooling is skipped/inconclusive, never passed. Tests inspect real
filesystem/database/process state and captured HTTP/CLI boundaries rather than
accepting command self-report.

## Quality and security gates

Yama derives behaviour-focused tests before meaningful source slices and
independently reviews acceptance evidence. Shani reviews the credential,
redaction, filesystem, lock, recovery, projection, and optional-network trust
boundaries. Dynamic/network checks require ordinary explicit authorization.
No secret-bearing object may leak through reprs, validation, logs, exceptions,
events, fixtures, or command output, and no owned resource may outlive its
operation.

## Implementation status — 2026-09-16

Implemented the approved VAR-5 slices: strict config/redaction and keyring
catalog foundations; deterministic credential selection with resumed-session
binding; injected OpenAI/Anthropic API-key probes; OAuth preflight only;
canonical versioned JSONL sessions, writer locking, fsync, tail recovery and
content-addressed blobs; exactly-once tool-result/cost ledger; and a disposable
SQLite projection with cursor integrity evidence and quarantine/rebuild.
Acceptance evidence is local and fake-transport based. Live API-key calls were
not run and require an operator to explicitly invoke `auth test --live` with
an approved credential. OAuth login, browser launch, token exchange, refresh,
and revocation remain VAR-11.
