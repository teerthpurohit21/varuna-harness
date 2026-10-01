# VAR-5 handoff — 2026-10-01

Local durable foundations are implemented on top of `origin/main` at
`7d11c47` (Manvi's merged VAR-6 PR). This is a draft PR checkpoint, not ticket
closure. OpenAI and Anthropic live authentication evidence is pending because
matching API keys are unavailable. The user requested that Linear remain
unchanged until they confirm merge to `main`.

## Public interfaces

- Configuration: `VarunaSettings`, `load()`, `load_with_provenance()`, and
  feature-specific `load_typed()`. `load()` retains VAR-6's settings return
  shape and `user_config_root` injection. `initialize_project()` and
  `read_project_settings()` remain available.
- Configuration precedence: defaults < user `config.toml` < shared
  `varuna.toml` < local `varuna.local.toml` < `VARUNA_` environment <
  programmatic CLI overrides. Lists replace; unknown/secret fields fail;
  winning sources are recorded. Loading creates no files.
- Credentials: `CredentialSummary` and `CredentialSelector` contain no
  secret. `CredentialInput` and `ResolvedCredential` wrap adapter-bound values
  in `SecretStr`; validation diagnostics hide input values. `CredentialStore`
  uses a non-secret atomic catalog plus an injected OS-keyring boundary.
- Session storage: `SessionRepository.create/read/resume()`,
  `SessionHandle.append/replay/put_blob/close()`. The caller owns and must close
  a returned writer handle. Failed acquisition/replay releases owned locks.
- Ledger: `DurableLedger.emit_call/record_result/recover_interrupted/complete`,
  `record_cost()`, `pending_call_ids()`, and `total_cost_usd()`.
- Projection: `SQLiteProjection.rebuild/is_current/events/event_count/close`.
  Rebuild consumes strict canonical replay; failed derived operations do not
  rewrite or undo canonical history.

## Storage and schema

Given a caller-selected storage root:

```text
sessions/<session_id>.jsonl     canonical ordered history
sessions/<session_id>.lock      advisory single-writer ownership
blobs/<sha256>                  redacted content-addressed payloads
recovery/<session_id>-*.tail    preserved rejected incomplete tail bytes
```

Canonical envelope schema version is `1`: `schema_version`, `event_id`,
`session_id`, positive session-local `sequence`, UTC `recorded_at`, `type`,
and JSON `payload`. Sequence is authoritative. The domain event names include
`session_started`, `session_recovered`, `tool_call_emitted`,
`tool_result_recorded`, `cost_recorded`, and `session_completed`; callers can
append step/attempt events through the same writer.

Each append is flushed and fsynced. Blob durability precedes its referencing
event. Only a malformed incomplete final line is recoverable; valid history
and interior corruption are not silently discarded. A complete last event
without its newline fails explicitly rather than being deleted.

SQLite has `events` and `cursors` tables. Its initial forward schema migration
adds `projection_digest` to older cursor tables; canonical schema versioning is
independent. Cursors track sequence/event identity and source/projection
digests. A corrupt database and its WAL/SHM/journal sidecars are moved to a
common `.corrupt-<id>` artifact family before rebuilding. SQLite is disposable
and never authorizes resume.

## Authentication commands and live evidence

```powershell
python -m varuna auth list
python -m varuna auth connect --provider openai --preflight
python -m varuna auth connect --provider anthropic --preflight
```

`auth list` never resolves persistent keyring secrets. `auth test` currently
uses environment API keys and refuses network traffic without explicit
`--live`. When keys are configured locally, run:

```powershell
python -m varuna auth test --provider openai --live
python -m varuna auth test --provider anthropic --live
```

These make bounded authenticated GET requests to each provider's `/v1/models`
endpoint; output contains provider/status and a redacted result only. Save
provider, date, command, exit status and redacted outcome as acceptance
evidence. Never record keys, headers or raw provider payloads. OpenRouter does
not substitute for the direct Anthropic acceptance check. OAuth browser login,
token exchange, refresh and revocation remain VAR-11.

## Verification and review

The full integrated suite includes the unchanged VAR-6 CLI/config/UI tests,
VAR-5 fake-keyring/fake-HTTP contracts, actual filesystem/SQLite checks,
cross-process writer rejection and abrupt process-exit recovery.

New regression coverage proves failed-resume lock release; exactly-one
interrupted result after a crash and repeated recovery; idempotent redacted
result retries; invalid status/count/non-finite-cost rejection; sidecar
quarantine; provider-mismatch rejection before secret release; malformed
success/redirect rejection; and registered-secret exclusion from credential
diagnostics, payload keys, JSONL, blobs and SQLite.

Independent Yama review retested five high-risk session regressions. Shani
identified and retested two secret leaks; its final 16-test focused gate and
original fake-secret reproducers pass. Neither review used real secrets or
live providers. Final full-suite/lint/format evidence is recorded in the PR
and the dated `memory.md` checkpoint.

## Integration actions and limits

1. VAR-7/VAR-8 consumers should use these public repositories and ledger;
   emit before dispatch, record a terminal result for every call, and perform
   explicit owned recovery rather than recovering while merely inspecting.
2. Register active secrets at the `SessionRepository(known_secrets=...)`
   boundary. Redaction cannot discover unknown opaque secrets automatically;
   local confidentiality also depends on OS permissions.
3. Preserve VAR-6's lazy imports, stable exit translation, `init`, existing
   `config show` output, and text/JSON/Rich/follow fixture behavior.
4. Canonical durable event names/payloads and VAR-6's strict presentation
   event shapes differ. Add a deliberate metadata projection for live UI
   wiring; presentation state must never become a second resume authority.
   The existing fixture renderer is preserved and is not claimed to consume
   arbitrary durable payloads in this checkpoint.
5. Live authentication and real production keyring operation remain
   unverified. Keep the PR draft until the missing live acceptance is
   addressed; update Linear only after the user confirms merge.
