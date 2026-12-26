# plan.md: Varuna in Rust, MVP (approved 2026-12-26)

**State file.** Teerth directed this on 2026-12-26: rewrite everything in Rust,
close every ticket with a swarm of agents, and reach an MVP that can be tested.
It replaces the VAR-5 plan, which shipped in PR #2 and stays in git history.

## Outcome

One `varuna` binary that is usable today. With an API key it runs its own loop.
Without one it delegates whole tasks to the agents already signed in on the
machine (`claude`, `codex`, `agy`), alone or as a swarm.

## How the work is split

Shared types are frozen in `src/protocol.rs`, `src/error.rs`, `src/workspace.rs`
and the public signatures of every `mod.rs`. Each group fills in its own files.

| Group | Tickets | Files |
|---|---|---|
| A | VAR-5 | `config.rs`, `redaction.rs`, `session/` |
| B | VAR-11 | `auth/` |
| C | VAR-16, VAR-15 (normalizer) | `backends/model/` |
| D | VAR-8, VAR-9, VAR-10 | `tools/`, `permissions/` |
| E | VAR-12, VAR-13, VAR-14, Shani | `verify/`, `graph/`, `agents/` |
| F | VAR-17, VAR-18, VAR-19 (subagents) | `backends/agent/`, `vcs/`, `swarm/` |
| G | VAR-19 (MCP, hooks, skills) | `extend/`, `mcp/` |
| H | learnings | `assets/skills/` |
| Integrator | VAR-6, VAR-7, VAR-15, VAR-19 (review, escalation), VAR-20 | `engine/`, `cli/` |

## Done means

- `cargo test` and `cargo clippy --all-targets -- -D warnings` pass.
- A real task completes through the REPL and through `varuna run`.
- A real two-agent swarm merges verified work into an integration branch.
- The Python package is gone and local `main` holds the result.
