# Varuna Harness Learnings

**Status:** Evidence record and proposal set — not an approved architecture decision.

**Purpose:** Preserve what the public coding-agent survey established, distinguish source-backed architecture from product claims, and translate proven patterns into Varuna-specific implementation guidance. A pattern is *source-derived* when supported by public runtime source. It becomes *battle-tested in Varuna* only after Varuna's own behavioural and fault-injection tests pass.

## 1. Executive decision

Varuna remains a **Python async control plane**. Its dominant latency is model streaming, subprocesses, MCP/LSP RPC, repository tools, and verification—not local loop execution. Rust is a future accelerator for a measured CPU-bound boundary, never a speculative rewrite of the control plane. TypeScript is not a required runtime dependency.

The product distinction is essential:

```text
Model backend: returns normalized events and ToolCall proposals.
               Varuna executes, verifies, records, retries, and may escalate per step.

Agent backend: owns its own loop (for example, claude -p or codex exec).
               Varuna delegates one bounded task, then verifies repository state.
```

Do not merge those interfaces. A wrapped vendor CLI is a full agent, not a portable model endpoint.

## 2. Evidence qualification rule

A public repository is not automatically the shipped agent runtime. Before using a project as language or architecture evidence, confirm all of:

1. a source license applicable to the runtime;
2. a build manifest and executable entrypoint;
3. runtime source—not only an installer, SDK, examples, plugins, or docs;
4. a current canonical repository rather than an archived predecessor.

This rule excluded 24 listed products from implementation-language conclusions.

## 3. Source-backed harness inventory

### Python

| Project | Public structure | Reusable lesson |
|---|---|---|
| [Aider](https://github.com/Aider-AI/aider) | `aider/main.py` composes coders, Git repo, repo map, I/O, lint/test loop; `coders/` selects edit formats; `repomap.py` builds a Tree-sitter ranked map. | Provider-neutral adapter, structural retrieval, and Git-aware verification fit naturally in Python. |
| [Deep Agents Code](https://github.com/langchain-ai/deepagents/tree/main/libs/code) | Python CLI/TUI, distinct terminal client and agent server, persistent checkpoints, pluggable filesystem/sandbox backends, HITL middleware. | Keep terminal presentation separate from the stateful worker; headless mode must use the same runtime. |
| [Mistral Vibe](https://github.com/mistralai/mistral-vibe) | `vibe/core/agent_loop`, app server, ACP, plugins, local sessions, checkpoints, compaction, typed tools. | Async generators of typed events; core owns model/tool work while surfaces only project events. |
| [Nanocode](https://github.com/1rgs/nanocode) | One stdlib Python file with a tool registry/schema, model call, and iterative tool-call loop. | A small transparent loop is useful for teaching and tests; it lacks the policy, durability, and sandboxing Varuna requires. |
| [OpenHands CLI](https://github.com/OpenHands/OpenHands-CLI) | Python CLI/TUI/headless/ACP/web entrypoints over a separate agent SDK. | Keep a CLI shell and agent runtime separable. **Caveat:** the CLI is explicitly no longer actively maintained. |
| [Toad](https://github.com/batrachianai/toad) | Python/Textual control surface with data-driven external-agent descriptors, ACP JSON-RPC subprocess bridges, and SQLite resume metadata. | Model-agnostic delegation should be a typed adapter registry, not a branch per vendor. |

### TypeScript, Bun, or Node

| Project | Public structure | Reusable lesson |
|---|---|---|
| [AutoHand](https://github.com/autohandai/code-cli) | CLI composition over lifecycle, context, tool, action, session, permissions, skills, MCP, and UI modules. | Explicit lifecycle/context/tool seams prevent a giant chat handler. |
| [Cline](https://github.com/cline/cline) | CLI app plus shared core/SDK; worker/hub daemon boundary; interactive, headless, NDJSON, Plan/Act, MCP, checkpoints. | One engine with multiple modes; dynamic imports keep cheap CLI paths fast. |
| [Codebuff / Freebuff](https://github.com/CodebuffAI/freebuff) | Bun monorepo with CLI, agent runtime, SDK, code map, streaming model/tool step, templates, MCP, spawning. | Agent specialisation belongs above a stable runtime contract. |
| [Gemini CLI](https://github.com/google-gemini/gemini-cli) | Workspace split between CLI/Ink UI and core agent/context/MCP/policy/sandbox/scheduler/tools. | Keep UI and policy/tool scheduling separate. |
| [Groq Code CLI](https://github.com/build-with-groq/groq-code-cli) | Small CLI → agent → tools → Ink UI split with tool schema registry and approval callbacks. | A minimal core can still have a clean tool registry and read-before-edit guard. |
| [Kilo Code](https://github.com/Kilo-Org/kilocode) | OpenCode-derived monorepo: core, TUI, server, SDK, plugins, provider and IDE packages. | Shared core plus thin surface adapters; do not copy the breadth until Varuna has multiple consumers. |
| [Kimi Code](https://github.com/MoonshotAI/kimi-code) | CLI app over agent core, SDK, telemetry, UI; prompt/headless shell, plugins, MCP, ACP, isolated subagents. | Packaging and update mechanics can remain outside the execution contract. |
| [Letta Code](https://github.com/letta-ai/letta-code) | Modules for agent, auth, backend, channels, CLI, permissions, providers, sandbox, skills, telemetry. | Stateful agent features need explicit boundaries from provider adapters. |
| [Mastra Code](https://github.com/mastra-ai/mastra) | `mastracode` controller composes agents, memory/storage, tools, vectors, auth, hooks, MCP, plugins, workflows. | Treat memory, workflow, and controller features as independently configurable—not ambient global state. |
| [MiMo Code](https://github.com/XiaomiMiMo/MiMo-Code) | OpenCode-derived packages for core, app, desktop, SDK and UI; SQLite FTS memory/checkpoints and deterministic workflows. | Cross-session reconstruction must be durable and testable; distinguish inherited upstream machinery from product additions. |
| [Nanocoder](https://github.com/Nano-Collective/nanocoder) | Import-light CLI fast paths, React/Ink app, conversation and semantic-memory managers, tools, ACP, TUI/plain/VS Code surfaces. | Lazy imports preserve `--help`/`--version`; one conversation/tool manager should serve all frontends. |
| [Neovate Code](https://github.com/neovateai/neovate-code) | Provider loop, compaction/retry/abort; UI bridge and node bridge communicate through transports/message bus; markdown agents. | Per-agent tool scopes and transport-decoupled UI are useful boundaries. |
| [omp](https://github.com/can1357/oh-my-pi) | Bun/TypeScript packages for CLI, agent, AI, TUI and protocol plus Rust native crates and isolated IPC workers. | Use a native boundary only for native work; preserve one control protocol across workers, subagents, and surfaces. |
| [Pi](https://github.com/earendil-works/pi) | ESM workspaces separate provider API, agent core, coding agent, and TUI; event loop supports steering/follow-ups and compaction. | Treat streaming, tool results, compaction, and steering as first-class events. |
| [Prime Agent](https://github.com/PrimeIntellect-ai/prime-agent) | TypeScript client/daemon/supervisor/worker/session host paired with a persistent Python RLM kernel over NDJSON. | A controlled Python worker can be valuable without moving the whole product to a second language. |
| [Qwen Code](https://github.com/QwenLM/qwen-code) | CLI/core split with interactive, headless, and serve/ACP modes, memory scopes, teams, skills, MCP, and SDKs. | Capabilities can expand surface behaviour without changing the canonical step record. |
| [Ralph TUI](https://github.com/subsy/ralph-tui) | Orchestrator with task-tracker and agent plugin registries, retry/abort/rate-limit engine, worktrees, sessions, remote/headless modes. | Delegated agents need a bounded execution contract, explicit error policy, and evidence-based completion detection. |
| [Continue](https://github.com/continuedev/continue) | Shared core plus CLI and IDE extensions; CLI has permission, hooks, tool, stream, and subagent modules. | Shared core/surface separation is sound. **Caveat:** the repository is read-only and not actively maintained. |

### Rust

| Project | Public structure | Reusable lesson |
|---|---|---|
| [Codewhale](https://github.com/Hmbown/Codewhale) | Shared asynchronous engine drives TUI, headless runs, runtime API, tools, MCP, approvals, and fleets. | One engine / many renderers is language-independent. |
| [ForgeCode](https://github.com/tailcallhq/forgecode) | Layered crates for CLI, app, domain, infrastructure, config, repository, services, filesystem, providers, hooks. | Domain boundaries are more important than crate count. |
| [Goose](https://github.com/aaif-goose/goose) | Separate agent, CLI, providers, MCP, context management, SDK, desktop/API crates. | Provider abstractions, context management, and protocol clients should not be UI concerns. |
| [Grok Build](https://github.com/xai-org/grok-build) | Agent, shell, tool, workspace, pager/TUI crates plus headless/leader/ACP modes. | Tool registries and workspace checkpoints are reusable; its periodic public sync limits source freshness. |
| [jcode](https://github.com/1jehuang/jcode) | Modular workspace for agent runtime, providers, server, storage, TUI, MCP, swarm, and memory sidecar; daemon/client sessions. | A server becomes useful only when it owns shared multi-client state and reconnect/resume semantics. |
| [Open Interpreter](https://github.com/OpenInterpreter/openinterpreter) | Current product is a Rust/Codex-derived workspace split into CLI, core, tools, sandbox, skills, protocol, TUI, ACP/app server. | Standard protocol and skill portability matter more than language. The legacy Python project is not the current runtime. |
| [VT Code](https://github.com/vinhnx/VTCode) | Core tools/registry, UI, CLI, ACP, replayable thread events, policy/sandbox/verification. | Event replay, verification, and policy are core infrastructure, not TUI features. |
| [zerostack](https://github.com/gi-dellav/zerostack) | Minimal single crate with session, agent runner, provider enum, permissions, event loop, and compaction. | A small topology can remain understandable; optional best-effort sandboxing is not an adequate security boundary. |

### Go

| Project | Public structure | Reusable lesson |
|---|---|---|
| [Keen Code](https://github.com/mochow13/keen-code) | Cobra CLI, internal commands and tools, permissions, sessions, skills, MCP, subagents, hashline edits. | Content-hash anchored edits safely reject stale changes. |
| [Plandex](https://github.com/plandex-ai/plandex) | Separate CLI and server apps; plan/build/execute pipeline, context retrieval, streaming TUI and reconnect. | Plans should become reviewable cumulative diffs before application. |
| [Vix](https://github.com/get-vix/vix) | Long-lived `vixd` daemon plus client; provider registry, job/hooks/tool handlers, VFS, declarative workflows with fan-out/fan-in. | Introduce a daemon only when it owns jobs, resumable workflow state, and multiple clients. |
| [Zero](https://github.com/Gitlawb/zero) | Internal agent loop, provider/session abstraction, compaction, permission mode, tool registry, hooks, diagnostics, sandbox. | Streaming JSON and durable sessions should expose real policy/diagnostic outcomes. |
| [Zot](https://github.com/patriceckhart/zot) | Agent packages for extensions, modes, SDK, skills, swarm and tools; persistent sessions and NDJSON-RPC subprocess extensions. | A subprocess extension protocol is safer than loading arbitrary plug-in code in process. |

### Zig and source-available exception

| Project | Public structure | Reusable lesson |
|---|---|---|
| [fx](https://github.com/vercel-labs/fx) | Zig native core, gateway, tools, UI, builtins, ACP, and experimental WASM embedding. | A small native binary can be embeddable, but it does not make native code necessary for an I/O-bound controller. |
| [Charm Crush](https://github.com/charmbracelet/crush) | Go app/services with sessions, permissions, LSP, skills, MCP, pubsub, SQLite, and local/shared client-server workspace modes. | Service and pubsub boundaries are useful. **License:** Functional Source License, not currently OSI-open-source. |

## 4. Products excluded from runtime-architecture conclusions

The following were queried but have no verified open shipped runtime source. Their public material may still describe useful external behaviour, but it does not establish implementation language or internal structure:

| Product | What is public | Safely reusable product-level idea |
|---|---|---|
| Amp | Guides, plugins, examples, integrations; no core runtime. | Persistent threads, project instructions, execute/pipe modes. |
| Ante | Public Rust protocol, SDK, and process crates; core is private/prebuilt. | Correlated operation/event protocol and client/daemon split. |
| Antigravity CLI | Docs/demo/release repository and compiled-runtime SDK wrapper. | Permissioned editing and persistent history only as product claims. |
| Auggie CLI | Installer, commands, plugins, examples, proprietary license. | Markdown commands and quiet/headless automation. |
| Blackbox AI CLI | Product claims and package metadata; no canonical source found. | Plan-first and worktree-isolated multi-agent flow are docs-only. |
| Claude Code | Plugins, examples, docs, commercial terms; no shipped runtime source. | Existing skill/hook/MCP/command formats. |
| CommandCode | Documentation/assets shell only. | Feedback/taste loop and workflows are docs-only. |
| Cosine | README/install shell and binary-downloading package tap. | Per-turn checkpoints and plan/review modes are docs-only. |
| Cursor CLI | Docs and feedback repository; no CLI runtime source. | Agent/Plan/Ask modes, print mode, resumability, sandbox controls. |
| Devin for Terminal | README and release automation for a hosted native client. | Thin terminal facade over remotely durable sessions. |
| Droid CLI | Vendor docs/installers; no verified runtime repo. | Interactive/headless parity and approval-gated diffs. |
| GitHub Copilot CLI | Prebuilt-binary installer/docs under restrictive license. | Approval-gated actions and MCP extension boundary. |
| IBM Bob | Public release scaffold, not product runtime. | No architecture conclusion. |
| Jules CLI | Node launcher around downloaded binary and remote VMs. | Scriptable remote-session facade, plan/approval before PR. |
| Junie CLI | Installer/updater shims and ACP plugin, not runtime. | External-process ACP adapter and channelled releases. |
| Kiro CLI | Explicit feedback tracker; source not hosted. | Shared specs, steering, permissions, hooks, MCP across surfaces. |
| Muse Code | SDK/protocol repo only; runtime binary absent. | Official docs claim append-only replay logs; validate before copying. |
| OpenBlock | No canonical coding-agent product repository verified. | No conclusion. |
| Poolside Agent CLI | README/legal metadata and binary distribution, no source. | Task-level ACP/exec/approval surfaces only. |
| Qoder CLI | Docs and companion Action, no runtime source. | Context → plan → tool → observe loop is docs-only. |
| Rovo Dev CLI | ACLI extension/docs and action wrapper, no runtime source. | Config overlays, MCP transports, permission rules. |
| Snowflake CoCo CLI | Docs/installers; distinct from open `snow` CLI. | Plan confirmation and profile reuse only. |
| Standard Code | Cloud/API product documentation, no runtime source. | Durable threads, REST/WS control plane, host bridge. |
| Warp Agent CLI | Open client repo is distinct from the downloaded standalone CLI. | PTY agent experience and transcript handoff are docs-only. |

## 5. Convergent architecture patterns

### 5.1 One event core, many surfaces

The repeated structure is:

```text
provider stream / agent loop
        ↓
canonical typed event stream
        ├── Rich TUI
        ├── headless NDJSON / stream-json
        ├── ACP or editor adapter
        └── later daemon or app-server client
```

Mistral Vibe, Pi, Deep Agents Code, Gemini CLI, Qwen Code, VT Code, and Codewhale all support this separation. Varuna already requires one event stream for TUI, `stream-json`, and editor clients; retain that invariant.

### 5.2 Tool execution is a ledgered state transition

Tools require: proposal → authorization → durable emission → execution → exactly one terminal result → verification evidence. A model’s claimed success is never proof. Existing `varuna.session.ledger.DurableLedger` already provides the most important mechanism: emitted calls are persisted before dispatch, terminal results are exactly-once/idempotent, interrupted calls receive synthetic results, and a session cannot complete with pending calls.

### 5.3 Context should be scoped and rebuilt

Aider's repo map, Pi's compaction, Mistral Vibe checkpoints, and Vix workflow state agree on the useful rule: load a small high-signal work packet, retain durable facts and evidence, and rebuild working context after compaction. Never inject an unbounded transcript or generic “memory” into every step.

### 5.4 Capability declarations prevent lowest-common-denominator routing

Adapters must declare capabilities; the stable contract remains unchanged. Useful capabilities include structured tool calls, streaming, prompt caching, native parallel calls, image input, OCR/document input, audio input, and screen/browser evidence. The router selects a capable backend for the role; it must not make provider-name branches in the loop.

## 6. Provider and OAuth first steps

### Current state

The implemented VAR-5 foundation has:

- secret-free credential summaries/references;
- keyring-backed persistent secrets and ephemeral environment credentials;
- deterministic credential selection, including resumed-session binding;
- fake-transport API-key probes for OpenAI and Anthropic;
- static OpenAI/Anthropic OAuth preflight only;
- no browser launch, token exchange, refresh, or OAuth secret persistence.

This matches the approved root plan. `get_provider_preflight()` deliberately returns only an approved static descriptor and has no side effect.

### Required first implementation sequence

1. **Keep API keys working first.** Every model backend must be testable through an injected transport and fake credential before an OAuth flow exists.
2. **Add provider descriptors, not provider branches.** A descriptor should name provider identity, supported auth flows, scopes, token refresh policy, capability declaration, and probe strategy.
3. **Make credential selection independent of tokens.** Roles bind to a backend; a backend binds to a provider/account selector; the credential store resolves a usable credential. No loop module receives a raw token.
4. **Add OAuth behind the existing registry in phase 1.5.** Begin with providers actually used for cross-family review: Anthropic, OpenAI/Codex, then Gemini. Preserve DeepSeek as key-only and Ollama/local as auth-free.
5. **Use PKCE/device-code/manual-paste as provider-specific flows behind one completion contract.** Store only opaque references and encrypted/keyring-held secrets; persist redacted lifecycle events.
6. **Treat auth failure as recovery, not model failure.** Reconnect, select another credential, or report backend unavailable. Never escalate to a stronger model because login failed.

### OAuth state machine

```text
unconfigured
  → preflighted
  → authorization_started
  → awaiting_callback_or_device_confirmation
  → credential_stored
  → usable
  → refresh_required
  → revoked_or_unavailable

Every transition emits a redacted durable event.
```

### Source-backed multi-provider authentication patterns

#### Oh My Pi: registry, deterministic precedence, provider-specific flows

[omp's provider documentation](https://raw.githubusercontent.com/can1357/oh-my-pi/main/docs/providers.md) describes the clearest source-backed pattern from this survey:

```text
startup catalog
  = bundled providers + user custom models + runtime discovery + extensions
  → provider enabled?
  → model selectable?
  → resolve credential by fixed precedence
  → provider-specific request adapter
```

Its credential precedence is deliberate: process-only override, custom-provider configured key, refreshed stored OAuth (with account rotation), login-stored API key, environment/`.env`, then lower-priority stored/configured fallback. Provider disablement is evaluated before credentials; local engines may be keyless. `/login [provider]` and `/logout` are interactive session commands; broker commands exist for headless/shared operation.

The implementation is a registry, not an `if provider == ...` chain in the agent loop:

- [`packages/ai/src/auth-storage.ts`](https://raw.githubusercontent.com/can1357/oh-my-pi/main/packages/ai/src/auth-storage.ts) represents API-key and OAuth credentials behind local SQLite or a remote vault and keeps process runtime overrides non-persistent.
- [`packages/ai/src/registry/oauth/`](https://github.com/can1357/oh-my-pi/tree/main/packages/ai/src/registry/oauth) holds reusable callback and RFC 8628 device-code machinery plus provider modules such as `openai-codex.ts`, `google-gemini-cli.ts`, and `google-antigravity.ts`.
- [`device-code.ts`](https://raw.githubusercontent.com/can1357/oh-my-pi/main/packages/ai/src/registry/oauth/device-code.ts) bounds polling by expiry, supports cancellation, honors server backoff, and turns terminal provider errors into typed failures.
- [`openai-codex.ts`](https://raw.githubusercontent.com/can1357/oh-my-pi/main/packages/ai/src/registry/oauth/openai-codex.ts) implements browser PKCE and headless device authorization, validates required token fields, and derives a displayable account/workspace identity for selection.
- [`google-antigravity.ts`](https://raw.githubusercontent.com/can1357/oh-my-pi/main/packages/ai/src/registry/oauth/google-antigravity.ts) performs post-login eligibility/provisioning before exposing a usable account. That is a provider-specific post-exchange hook, not generic OAuth.

**Varuna adoption:** copy the *shape*, not the source. Keep the provider descriptor, credential selector, authorization driver, token store, and model/agent adapter as separate Python interfaces. Reuse only officially supported authentication contracts; never reproduce a private client identity, vendor header, or undocumented endpoint merely because another client contains one.

#### Python evidence: Mistral Vibe and Aider

[Mistral Vibe](https://github.com/mistralai/mistral-vibe) demonstrates the appropriate Python split:

- [`ProviderConfig`](https://raw.githubusercontent.com/mistralai/mistral-vibe/main/vibe/core/config/models.py) carries provider name, endpoint, `api_key_env_var`, optional browser auth endpoint, and backend type; model configuration names the provider rather than embedding secrets.
- [`backend/factory.py`](https://raw.githubusercontent.com/mistralai/mistral-vibe/main/vibe/core/llm/backend/factory.py) chooses a backend from configuration; provider selection does not leak into the agent loop.
- [`api_key_persistence.py`](https://raw.githubusercontent.com/mistralai/mistral-vibe/main/vibe/setup/auth/api_key_persistence.py) prefers OS keyring, falls back to a controlled Vibe environment file, and removes stale plaintext after a successful keyring save.
- [`browser_sign_in.py`](https://raw.githubusercontent.com/mistralai/mistral-vibe/main/vibe/setup/auth/browser_sign_in.py) owns PKCE browser setup, process polling, and exchange. Its result is a credential for one provider, not an ambient cross-provider login.
- [`mcp_oauth.py`](https://raw.githubusercontent.com/mistralai/mistral-vibe/main/vibe/core/auth/mcp_oauth.py) keeps MCP-server OAuth separate from model-provider authentication.

[Aider](https://github.com/Aider-AI/aider) provides the narrower API-key pattern: [`aider/models.py`](https://raw.githubusercontent.com/Aider-AI/aider/main/aider/models.py) maps model aliases and metadata, while its documented configuration accepts provider keys through CLI flags, environment variables, `.env`, and configuration. It delegates provider validation to LiteLLM; there is no source-backed generic provider OAuth/device-login subsystem or native Codex/Claude agent-wrapper registry to adopt.

#### What “incorporate Codex, Antigravity, and more” means

There are two incompatible integration categories:

| Category | Examples | Varuna boundary |
|---|---|---|
| **Model provider** | OpenAI API, Anthropic API, Gemini API, local Ollama, a formally supported Codex/Antigravity account flow | A `ModelBackend` selected per step. Varuna owns tools, permissions, verification, and durable events. |
| **Full agent executable** | `codex exec`, `claude -p`, an installed Antigravity-compatible CLI where a documented non-interactive contract exists | An `AgentBackend` delegated one bounded task. The child owns its internal loop; Varuna captures its stream, applies trust policy, cancels/tears down safely, and verifies repository state. |

Do not pass an OAuth token obtained for a model adapter into a child process, and do not parse a vendor CLI's private credential files. Each provider/account must be connected through its documented flow and stored as a Varuna-owned opaque credential reference. The current public Antigravity repository does not expose the shipped CLI runtime, so it is not evidence for a wrapper protocol; omp's direct-provider implementation is evidence only for the registry pattern and must not be copied as an authorization bypass.

#### Independently authored Python reference: descriptor, selector, and bounded device polling

This is an original design reference derived from the public patterns above. It is **not copied provider code**, has no vendor endpoints or client identifiers, and is not yet Varuna production code. Production code must use existing Pydantic error/redaction models and the existing keyring-backed credential store.

```python
from __future__ import annotations

import asyncio
from collections.abc import Awaitable, Callable
from dataclasses import dataclass
from datetime import UTC, datetime, timedelta
from enum import StrEnum


class AuthFlow(StrEnum):
    NONE = "none"
    API_KEY = "api_key"
    BROWSER_PKCE = "browser_pkce"
    DEVICE_CODE = "device_code"
    EXTERNAL_AGENT = "external_agent"


@dataclass(frozen=True)
class ProviderDescriptor:
    provider_id: str
    supported_flows: frozenset[AuthFlow]
    env_names: tuple[str, ...] = ()
    refreshes_credentials: bool = False
    model_backend: bool = True


@dataclass(frozen=True)
class CredentialReference:
    provider_id: str
    account_id: str
    flow: AuthFlow
    secret_ref: str  # Keyring/vault locator; never the secret value.
    expires_at: datetime | None = None


@dataclass(frozen=True)
class DevicePoll:
    state: str  # "pending", "slow_down", "complete", or "failed"
    credential: CredentialReference | None = None
    message: str | None = None


def choose_flow(
    descriptor: ProviderDescriptor, requested: AuthFlow | None
) -> AuthFlow:
    if requested is not None:
        if requested not in descriptor.supported_flows:
            raise ValueError(f"{descriptor.provider_id} does not support {requested}.")
        return requested
    for flow in (AuthFlow.BROWSER_PKCE, AuthFlow.DEVICE_CODE, AuthFlow.API_KEY, AuthFlow.NONE):
        if flow in descriptor.supported_flows:
            return flow
    raise ValueError(f"{descriptor.provider_id} has no usable authentication flow.")


async def poll_device_authorization(
    poll_once: Callable[[], Awaitable[DevicePoll]],
    *,
    expires_at: datetime,
    initial_interval: timedelta = timedelta(seconds=5),
    cancelled: asyncio.Event | None = None,
) -> CredentialReference:
    interval = initial_interval
    while datetime.now(UTC) < expires_at:
        if cancelled and cancelled.is_set():
            raise asyncio.CancelledError("Device authorization cancelled.")
        update = await poll_once()
        if update.state == "complete" and update.credential is not None:
            return update.credential
        if update.state == "failed":
            raise RuntimeError(update.message or "Device authorization failed.")
        if update.state == "slow_down":
            interval += timedelta(seconds=5)
        remaining = expires_at - datetime.now(UTC)
        if remaining <= timedelta():
            break
        await asyncio.sleep(min(interval, remaining).total_seconds())
    raise TimeoutError("Device authorization expired.")
```

The CLI should orchestrate this contract as `varuna auth connect <provider> [--flow ...]`, show only the authorization URL/instructions and redacted progress events, then persist the returned `CredentialReference`. `varuna auth list`, `status`, `disconnect`, and `test` should consume references and selectors only. The model loop receives a resolved short-lived credential capability at dispatch time—not a CLI flag, raw API key, refresh token, or provider-specific object.

## 7. Loop and verification flow

```text
orient from canonical session + scoped graph/context
  → select one step and role
  → select an eligible backend by capability, policy, cost, and credential state
  → stream canonical events
  → normalize ToolCall proposal
  → permission/trust gate
  → DurableLedger.emit_call()
  → execute tool
  → DurableLedger.record_result() exactly once
  → run deterministic verification rung
  → same-backend recovery for transport/limit/context failures
  → escalation only for repeated verification failure at the right rung
  → persist step record, evidence, cost, and next action
```

Recovery and escalation remain separate. Parse/schema/LSP failures do not justify a stronger model; a failed behavioural test may.

## 8. Multimodal flow: proposed capability extension

The build plan already has a `vision` role and requires render/screenshot verification. It does **not** yet define a canonical attachment/input contract. Add one before shipping vision-capable backend adapters.

### Narrow phase-one scope

Support **text plus images** first: screenshots, design comps, rendered UI, and image attachments. Defer audio and video until an actual role requires them. Do not silently OCR, transcode, or downsample user input; those are transformations that require an explicit tool call and durable evidence.

### Canonical flow

```text
attachment supplied
  → validate media type, size, path/trust, and redaction policy
  → persist content-addressed blob before reference
  → emit attachment_registered {sha256, media_type, size, source_kind}
  → router requires backend capability input.image
  → adapter materializes provider-specific content parts
  → model streams normal events / ToolCall proposals
  → response, verification artifact, and attachment references enter StepRecord
```

Store hashes, metadata, and blob references in canonical events—not base64 payloads in prompts, logs, or SQLite rows. Keep the provider-specific URL/upload/inline representation inside the adapter.

### Source-derived Python reference pattern

This is a design reference, **not production code**. It must be integrated with existing Pydantic models, redaction, session blobs, and contract tests rather than copied as a second protocol.

```python
from __future__ import annotations
import asyncio


from collections.abc import AsyncIterator
from dataclasses import dataclass
from enum import StrEnum
from typing import Protocol


class InputModality(StrEnum):
    TEXT = "text"
    IMAGE = "image"


@dataclass(frozen=True)
class AttachmentRef:
    sha256: str
    media_type: str
    size_bytes: int
    blob_id: str


@dataclass(frozen=True)
class ContentPart:
    text: str | None = None
    attachment: AttachmentRef | None = None

    def __post_init__(self) -> None:
        if (self.text is None) == (self.attachment is None):
            raise ValueError("A content part is exactly text or one attachment.")


@dataclass(frozen=True)
class BackendCapabilities:
    input_modalities: frozenset[InputModality]
    streams_events: bool
    structured_tool_calls: bool

    def supports(self, required: frozenset[InputModality]) -> bool:
        return required <= self.input_modalities


class ModelBackend(Protocol):
    capabilities: BackendCapabilities

    async def stream_step(
        self, parts: tuple[ContentPart, ...]
    ) -> AsyncIterator[object]:
        """Yield only canonical events; provider wire shapes stay internal."""
        ...
```

The corresponding durable tool boundary must retain the existing ledger invariant:

```python
async def execute_approved_call(ledger, call, executor) -> dict:
    ledger.emit_call(call.id, call.name, call.arguments)
    try:
        result = await executor(call)
    except BaseException as exc:
        status = "interrupted" if isinstance(exc, asyncio.CancelledError) else "error"
        payload = {"reason": type(exc).__name__}
        ledger.record_result(call.id, status, payload)
        raise
    else:
        ledger.record_result(call.id, "success", result)
        return result
```

Production integration must replace the loose names above with Varuna's typed `ToolCall`, result, redaction, and error models. The contract tests must prove: blob-before-reference durability, denied attachment use never reaches an adapter, capability mismatch is explicit, cancellation closes the call exactly once, and canonical replay never needs raw provider payloads.

## 9. Rust future scope

Rust is a **future, measured acceleration boundary**. It is not part of the next source slice.

Potential candidates only after profiling:

1. large-repository tree-sitter graph/index construction;
2. gitignore-aware walk and ranked repo-map computation;
3. high-volume content-anchor matching;
4. an independently assessed hardened execution sandbox.

Constraints:

- define a versioned subprocess protocol or thin extension boundary;
- retain a correct pure-Python fallback;
- keep canonical events, permissions, credentials, and session semantics in Python;
- benchmark cold start, CPU time, memory, and end-to-end task latency before accepting the dependency;
- never move the model loop merely because other harnesses use Rust.

The existing stack already avoids speculative native work through bundled `ripgrep`, tree-sitter/ast-grep, lazy adapter imports, and `--onedir` packaging.

## 10. Review of current plan and implementation

### Implemented and aligned

| Area | Evidence | Assessment |
|---|---|---|
| Durable truth | `varuna/session/store.py`, `varuna/session/projection.py` | Correctly follows JSONL-canonical / SQLite-derived architecture. |
| Tool ledger | `varuna/session/ledger.py` | Strong foundation: durable emission, exactly-one result, idempotent duplicate finalization, interruption recovery, no completion with pending calls. |
| Credentials | `varuna/auth/credential.py`, `store.py` | Correct secret/reference boundary and deterministic selector approach. |
| API-key probes | `varuna/auth/probe.py` and fake-transport tests | Correctly isolates provider protocol from live credential use. |
| OAuth | `varuna/auth/provider.py` | Correctly limited to static preflight; no unsupported half-OAuth implementation. |
| Verification of foundation | focused session/auth/config tests | Matches VAR-5’s scope. |

### Not yet implemented — and correctly outside VAR-5

- normalized `ToolCall` / `ToolResult` runtime protocol;
- streaming model adapters, role routing, recovery ladder, or escalation;
- tool executor, three-valued runtime permissions, and project-trust gate;
- unified TUI / `stream-json` / editor event consumers;
- repository graph, LSP verification, MCP client/server, and agent wrappers;
- actual OAuth browser/device/manual flows and refresh/revocation;
- attachment/multimodal capability handling.

### Proposed plan amendments — require explicit approval

Do **not** rewrite the approved VAR-5 plan. Add these bounded items to the appropriate future plan before source work:

1. **Phase 1.5 — provider capability and authentication registry:** add descriptors, availability-before-credential gating, documented credential precedence, redacted OAuth lifecycle events, multi-account refresh/revocation tests, Gemini preflight, and API-key-only/local fallback paths.
2. **Phase 2 — canonical event schema before UI:** define public event envelope and backpressure/output-artifact handling before any Rich or editor renderer.
3. **Phase 3 — `ToolCall` plus capability matrix:** add `BackendCapabilities`; make image input a declared optional capability; implement text+image only; add attachment/blob/redaction/replay contract tests.
4. **Phase 3 — step runner integration:** connect the existing `DurableLedger` to the new execution pipeline rather than creating parallel tool-result storage.
5. **Phase 4 — agent-wrapper contract:** standardize bounded delegated-task input, streamed child evidence, cancellation/teardown, repository verification, and trust approval for vendor CLIs.
6. **Phase 5 or later — daemon decision gate:** add an app server only after ACP/editor/TUI consumers need shared session ownership; until then, preserve an event-stream boundary without a resident service.
7. **Phase 2 measurement gate — Rust:** profile repository-map/index cost and record end-to-end impact before approving any Rust module.

## 11. Verification required before adopting these proposals

- Provider descriptors resolve to capabilities and auth flows without provider-name branching in the loop.
- Revoking every OAuth credential still leaves the test suite operational with fake/API-key/local backends.
- A disabled provider remains unavailable even when a valid credential reference exists; a keyless local provider remains eligible only when policy permits it.
- Browser and device flows reject state/expiry/cancellation failures, slow down polling when instructed, and persist only an opaque credential reference after successful completion.
- A child `AgentBackend` receives no model-provider token; it is authenticated only through an explicit, documented executable contract.
- An image attachment is blob-durable before its event reference, survives replay, and never leaks base64 or secret metadata.
- A backend lacking image capability fails explicitly or routes to an eligible backend; it never silently degrades user input.
- Cancellation, timeout, and provider error each close an emitted tool call exactly once.
- `stream-json`, TUI, and ACP consume the same canonical event fixture.
- A Rust proof of concept is accepted only if a benchmark shows an end-to-end measurable gain over the Python baseline.

## 12. Primary source anchors

- Varuna’s current architecture authority: `CLAUDE.md` and `varuna-build-plan.html` sections 07, 09, 17, 18, 20, and build phases 0–4.
- Multi-provider authentication sources: omp [`providers.md`](https://raw.githubusercontent.com/can1357/oh-my-pi/main/docs/providers.md), [`auth-storage.ts`](https://raw.githubusercontent.com/can1357/oh-my-pi/main/packages/ai/src/auth-storage.ts), and [`registry/oauth`](https://github.com/can1357/oh-my-pi/tree/main/packages/ai/src/registry/oauth); Mistral Vibe [`ProviderConfig`](https://raw.githubusercontent.com/mistralai/mistral-vibe/main/vibe/core/config/models.py), [`browser sign-in`](https://raw.githubusercontent.com/mistralai/mistral-vibe/main/vibe/setup/auth/browser_sign_in.py), and [`key persistence`](https://raw.githubusercontent.com/mistralai/mistral-vibe/main/vibe/setup/auth/api_key_persistence.py); Aider [`models.py`](https://raw.githubusercontent.com/Aider-AI/aider/main/aider/models.py).
- Current approved delivery scope: `plan.md` (VAR-5 durable foundations).
- Current code evidence: `varuna/session/ledger.py`, `varuna/session/store.py`, `varuna/session/projection.py`, `varuna/auth/` and their focused tests.
- Public harness survey links are embedded in the inventory above.
