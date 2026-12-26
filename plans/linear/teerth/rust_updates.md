# Teerth Rust Future Scope

**Status:** Source-backed future-scope guidance — not an approved architecture decision or implementation authorization.

## Decision

Varuna remains a **Python async control plane**. Rust is permissible only as a measured, isolated accelerator for a CPU-bound or security-critical boundary. It does not own canonical events, credentials, permissions, the model loop, recovery, routing, OAuth, MCP policy, or session lifecycle.

This follows the public architectures of [Codewhale](https://github.com/Hmbown/Codewhale), [ForgeCode](https://github.com/tailcallhq/forgecode), [Goose](https://github.com/aaif-goose/goose), [Open Interpreter](https://github.com/OpenInterpreter/openinterpreter), [VT Code](https://github.com/vinhnx/VTCode), and [zerostack](https://github.com/gi-dellav/zerostack): native code can have clear domain boundaries, but one engine/many surfaces, policy, replay, and provider contracts still need a stable control protocol. Their use of Rust is not evidence that Varuna's I/O-bound controller should be rewritten.

## Teerth workstream map

| Plan | Rust decision | Boundary and evidence required |
|---|---|---|
| VAR-5 durable sessions, config, ledger | **Do not use Rust.** | JSONL durability, SQLite projection, redaction, keyring references, and exactly-once tool results are correctness/state concerns already owned by Python. A second event writer would create split truth. |
| VAR-7 step loop and streaming | **Do not use Rust.** | Model streams, subprocesses, RPC, and verification are I/O-bound. Python owns cancellation, durable event order, and step state. |
| VAR-9 permissions/checkpoints/undo | **Do not use Rust.** | Permission/trust decisions and checkpoint evidence must remain adjacent to the Python ledger and tool pipeline. |
| VAR-11 multi-credential OAuth | **Do not use Rust.** | OAuth drivers, keyring references, redaction, and provider-specific completion hooks are control-plane state, not an acceleration problem. |
| VAR-13 repository intelligence | **First candidate, only after profiling.** | Large-repository Tree-sitter extraction, gitignore-aware traversal, content hashing, dependency-edge construction, and ranked repo-map scoring may become CPU-bound. Rust may return derived graph/repo-map data; Python persists it, applies scope/trust policy, and emits events. |
| VAR-15 normalizer/routing/recovery/context | **Do not use Rust for the runtime.** | `ToolCall`, capability selection, compaction policy, recovery, and escalation remain Python state machines. A future VAR-13 native indexer can provide faster ranked retrieval to this plan. |
| VAR-17 agent-backend lifecycle | **No initial Rust.** | Python must retain process ownership and Windows teardown semantics. A hardened sandbox helper is a separate security proposal, not a substitute for lifecycle tests. |
| VAR-19 MCP/subagents/review/escalation | **Potential hardened sandbox only after independent security assessment.** | MCP policy, trust, delegation, review, and escalation remain Python. A native helper may receive a pre-authorized execution profile but never decide permission or parse untrusted policy as authority. |

## First acceptable native boundary: repository indexing

VAR-13 is the only near-term candidate. Start with the current Python implementation and fixture corpus. Profile an actual large workspace only after the Python path exists and is correct.

If profiling identifies index/repo-map work as the dominant local cost, add a separate executable such as `varuna-native-indexer`. Prefer a versioned stdio NDJSON protocol before PyO3/FFI:

```json
{"version":1,"operation":"repo_map","workspace":"<prevalidated-root>","scope":["src/**"],"ignore_rules":"<resolved-policy>","content_hashes":{"src/main.py":"..."}}
```

```json
{"version":1,"ok":true,"graph_version":"...","result":{"symbols":[],"edges":[],"ranked_files":[]},"diagnostics":[]}
```

Python responsibilities:

1. Canonicalize and authorize the workspace root before launch.
2. Resolve ignore policy, scope, budgets, and content identities.
3. Keep blobs, graph snapshots, JSONL events, SQLite projections, and memory entries authoritative.
4. Validate the native response against a Pydantic schema.
5. Emit all success, failure, timing, and fallback events.
6. Fall back to the correct Python implementation on absence, crash, version mismatch, or invalid output.

Rust responsibilities:

1. Read only the declared workspace/scope inputs.
2. Construct derived symbols, edges, hashes, and rankings.
3. Return bounded, versioned data and diagnostics.
4. Never receive credentials, OAuth data, raw session transcripts, permission rules as executable input, or authority to mutate the repository.

## Secondary candidate: content-anchor matching

VAR-10's content-anchored edit matcher can use the same native-process pattern only if corpus benchmarks show that matching large patch sets dominates end-to-end latency. The native helper returns candidate locations plus source hashes; Python alone applies the edit, records the diff, and enforces permission. A missing, stale, or ambiguous match remains a typed refusal, never a best-effort modification.

## Sandbox research boundary

VAR-17/VAR-19 may propose a Rust sandbox helper only after a separate approved security design specifies operating-system isolation, filesystem/network limits, identity/privilege model, audit logs, failure behaviour, and Windows support. It must consume an already-approved execution profile. It cannot turn path checks into a claimed security boundary or bypass three-valued permission/trust decisions.

## Benchmark gate

Do not add a native dependency until all of the following are recorded for the same fixture corpus and hardware:

1. Python baseline and native candidate produce identical normalized graph/repo-map or anchor-match outputs.
2. Cold start, CPU time, peak memory, and wall time are measured separately.
3. End-to-end task latency improves materially; a microbenchmark alone is insufficient.
4. Python fallback succeeds when the executable is absent, killed, malformed, or reports an unknown protocol version.
5. Cancellation, timeout, bounded output, error classification, and cleanup are tested through the subprocess boundary.
6. Packaging impact is measured for `pip`, PyInstaller `--onedir`, Windows, and clean-machine startup.

If the gain is not material, retain Python plus existing `ripgrep`, Tree-sitter, ast-grep, and lazy imports.

## Sources

- `learnings.md` §§3 and 9: source-backed Rust harness inventory and accepted future-scope constraints.
- [Aider repo map](https://github.com/Aider-AI/aider): ranked structural repository context.
- [Keen Code](https://github.com/mochow13/keen-code): content-hash anchored edit safety.
- [VT Code](https://github.com/vinhnx/VTCode): replay, policy, verification, and sandbox belong to core infrastructure.
- [Zot](https://github.com/patriceckhart/zot): a subprocess extension boundary is safer than arbitrary in-process extension loading.
