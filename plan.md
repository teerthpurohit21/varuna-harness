# plan.md: fix what the review found (approved 2026-12-28)

**State file.** Teerth approved this on 2026-12-28 with "fix all", after a review of the
whole repository at `91f6ed8`. It replaces the plan for Windows, which is on `main` and
stays in git history.

## Outcome

Varuna does not lose the user's work, keeps its permission promises, and says "passed"
only when something was checked. This goes into 0.3.0.

## Steps

| # | What | Where |
|---|---|---|
| 1 | One way to start a program, and one rule for the secrets it may see | `src/process.rs` |
| 2 | Read-only commands, deny rules, "always" answers, redirects, false "skipped" | `permissions/`, `tools/`, `verify/` |
| 3 | Undo after a crash, final checks, plan approval, endless fallback, spending limit | `engine/`, `session/` |
| 4 | Quoted tool calls, login sent to a proxy, silent change to a paid key | `backends/model/`, `auth/` |
| 5 | Deny rules reach wrapped agents, trust adds rules, hooks, MCP time limits | `backends/agent/`, `extend/`, `mcp/`, `config.rs` |
| 6 | A swarm never touches the user's checkout and never drops files unseen | `swarm/`, `vcs/`, `eval.rs` |
| 7 | Questions the user can see, exit codes, one display, safe terminal output | `cli/` |
| 8 | Packages with known faults, rule files that still teach Python | `Cargo.toml`, `.claude/rules/` |

Each fix starts with a test that fails for the reported reason.

## Done means

- The whole test suite, `cargo clippy` and `cargo fmt` pass on Linux.
- The scripts that showed the faults no longer show them.
- Someone who built none of it has reviewed the result.
- Pushing, Windows and Mac runs, and publishing are separate steps, and the owner's to start.

## Not now

Removing the 160 catalogue agents and old plans from the repository: the owner decides.
