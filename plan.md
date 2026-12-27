# plan.md: Varuna on Windows (approved 2026-12-28)

**State file.** Teerth approved this on 2026-12-28. It replaces the plan for the
Rust MVP, which shipped as 0.2.0 and stays in git history.

## Outcome

`npm install -g varuna-harness` works on Windows 10 and 11 (Intel/AMD) as it does on
Linux and Mac, and is released as 0.3.0. Git for Windows is required there.

## Steps

| # | What | Where |
|---|---|---|
| 1 | Stop an agent with everything it started, through a job object | `backends/agent/process/` |
| 2 | The team tools reach the lead agent through a named pipe | `engine/team.rs`, `mcp/server.rs` |
| 3 | Find `claude.cmd`, `npx.cmd` and the like, and start what they start | `backends/agent/process/` |
| 4 | Commands, hooks and configured checks run in Git Bash | `tools/bash.rs`, `extend/`, `verify/`, `swarm/` |
| 5 | Paths, permission rules and typed secrets behave the same | what the tests show |
| 6 | All tests run on GitHub's Windows machine for every change | `.github/workflows/ci.yml` |
| 7 | A `win32-x64` program in the npm package | `npm/`, `release.yml` |

## Done means

- The whole test suite passes on Linux, Mac and Windows. A test that is left out on
  Windows says why.
- The packed npm package installs and starts on GitHub's Windows machine.
- Publishing 0.3.0 is a separate step, and the owner's to start.

## Not now

Windows on ARM, PowerShell or `cmd` instead of Git Bash, and `winget`.
