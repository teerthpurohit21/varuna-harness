# Manvi Rust Future Scope

**Status:** Source-backed future-scope guidance — not an approved architecture decision or implementation authorization.

## Decision

Manvi's workstream remains Python-first. Most of its tools and adapters are bounded I/O, process, Git, LSP, HTTP, packaging, and evidence work; Rust would add packaging and lifecycle complexity without improving the dominant latency. Consume a native helper only when Teerth's shared boundary is accepted through the benchmark gate in `plans/linear/teerth/rust_updates.md`.

Public Rust harnesses such as [Codewhale](https://github.com/Hmbown/Codewhale), [ForgeCode](https://github.com/tailcallhq/forgecode), [Goose](https://github.com/aaif-goose/goose), [Grok Build](https://github.com/xai-org/grok-build), [jcode](https://github.com/1jehuang/jcode), [Open Interpreter](https://github.com/OpenInterpreter/openinterpreter), [VT Code](https://github.com/vinhnx/VTCode), and [zerostack](https://github.com/gi-dellav/zerostack) confirm the useful lesson: Rust may support well-bounded native work, but it does not remove the need for canonical events, permission, verification, and surface-independent state.

## Manvi workstream map

| Plan | Rust decision | Boundary and evidence required |
|---|---|---|
| VAR-8 read-only tools | **Do not create a second walker.** | Use Python path validation, scoped reads, bundled `ripgrep`, and the shared repository-intelligence result from VAR-13. A future native walker belongs to Teerth's shared indexer, not a second implementation in tools. |
| VAR-10 anchored edit/write/bash | **Potential consumer only.** | Python owns permission, stale-anchor refusal, mutation, diff evidence, and process teardown. A future shared native helper may return content-anchor candidates for large patch sets; it must never write files. |
| VAR-12 verification ladder | **Do not use Rust initially.** | LSP, formatter, test, and command runners are external-process/I/O orchestration. Python must classify passed, failed, skipped, unavailable, timed out, signalled, and inconclusive outcomes. |
| VAR-14 Yama quality/test impact | **Do not use Rust.** | Portfolio selection, regression promotion, uncertainty, and authority boundaries are deterministic Python policy over graph/evidence data. It may query a shared native-produced graph but never owns a native quality engine. |
| VAR-16 DeepSeek/Ollama adapters | **Do not use Rust.** | HTTP streaming, capability declaration, typed wire normalization, credential handling, and local availability are adapter/control-plane work. Ollama's keyless local floor remains a routing fact, not a native runtime reason. |
| VAR-18 Git/GitHub forge | **Do not use Rust.** | Native Git and `gh` already provide the optimized engine. Python should orchestrate explicit worktrees, refs, selected hunks, mocked network boundaries, and untrusted remote content; do not introduce libgit2 merely to wrap Git again. |
| VAR-20 distribution/SDK/ACP/evaluation | **Package a shared helper only after acceptance.** | Python retains CLI, SDK, ACP, JSONL trajectory schema, and process cleanup. A validated optional native executable may be bundled in `--onedir`; it cannot become a second event store or alternate SDK/runtime. |

## How Manvi consumes a shared native helper

Do not link a new Rust library into each Python subsystem. When a Teerth-owned native boundary is approved, call one versioned executable over stdio NDJSON:

```json
{"version":1,"operation":"anchor_candidates","workspace":"<prevalidated-root>","file":"src/module.py","expected_hash":"...","needle":"..."}
```

```json
{"version":1,"ok":true,"result":{"candidates":[{"offset":0,"hash":"..."}]},"diagnostics":[]}
```

Manvi-side rules:

1. Validate all request inputs and enforce workspace/trust policy before subprocess launch.
2. Validate every response against Python-owned models and enforce size limits.
3. Treat unknown version, malformed response, crash, timeout, cancellation, or ambiguous candidate as a typed result and fall back to Python when available.
4. Keep tool permission, mutation application, Git operations, verification evidence, durable events, and user-visible errors in Python.
5. Never send credentials, session logs, provider payloads, or untrusted executable configuration to the helper.

## Cross-workstream contracts

### VAR-8 / VAR-13

VAR-8 asks the repository-intelligence API for a bounded ranked result. It does not call a Rust filesystem walker directly. This prevents inconsistent ignore semantics, workspace boundary checks, and stale-cache rules.

### VAR-10 / Teerth native anchor matcher

The helper may calculate candidates only. VAR-10 compares the returned source hash with current content, rejects ambiguity, applies its Python anchored edit, records the diff, and verifies the result. The helper cannot mutate files or decide that an unsafe edit is acceptable.

### VAR-12 / VAR-14

Verification and Yama consume the same canonical graph/evidence identifiers regardless of whether a Python or Rust implementation produced the derived index. Output equivalence is required so test portfolios and regression promotion remain deterministic.

### VAR-20

The native executable is optional. Distribution must prove four modes: helper present and valid; helper absent with Python fallback; helper malformed/version-mismatched; helper cancelled/killed. `--onedir` packaging cannot conceal a fallback failure or orphan a helper process.

## Benchmark and release gate

A Manvi workstream may consume the native helper only after:

1. Golden fixtures demonstrate exact normalized equivalence with the Python fallback.
2. The Teerth benchmark records material end-to-end improvement for the intended workload.
3. Manvi-specific tool, verification, and evaluation tests pass with both native-enabled and forced-Python modes.
4. Child process cancellation/reap and bounded-output tests pass on Windows.
5. Packaging tests prove a clean install, executable discovery, fallback, and no secret/resource leakage.

Absent that evidence, use the existing Python implementation and native platform tools (`ripgrep`, Git, language servers, formatters, test runners) rather than introducing a Rust dependency.

## Sources

- `learnings.md` §§3 and 9: source-backed Rust harness inventory and measured-boundary requirement.
- [Aider](https://github.com/Aider-AI/aider): Git-aware repository mapping and edit orchestration.
- [Keen Code](https://github.com/mochow13/keen-code): stale-edit prevention through content-hash anchors.
- [Plandex](https://github.com/plandex-ai/plandex): reviewable cumulative diffs and durable plan/build/execute state.
- [VT Code](https://github.com/vinhnx/VTCode): replayable events, policy, verification, and sandbox boundaries.
