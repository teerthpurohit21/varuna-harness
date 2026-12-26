# Varuna

One harness for every coding agent and model.

Varuna runs your task with a model you have a key for, a local model, or a
coding agent you already use (Claude Code, Codex, Antigravity). It checks the
result itself, can undo it, and can put several agents on one goal at once.

**Status: early, usable.** One Rust binary, tested on Linux. macOS and Windows
are untested.

## Install

```bash
cargo install --path .     # needs Rust 1.91 or newer
varuna doctor              # what is installed, signed in and ready
```

Nothing else is required if `claude`, `codex` or `agy` is installed and signed
in. For direct model access, add a key (`varuna auth add deepseek`) or start
Ollama.

## Use

```bash
cd your-project
varuna trust               # let agents, hooks and MCP servers run in this folder
varuna                     # interactive; /help lists the commands
varuna run "fix the failing test in src/parser.rs"
varuna swarm "add CSV export with tests and docs"
varuna review              # a different vendor's agent reviews your changes
varuna undo                # put the files back
```

| You want to | Command |
|---|---|
| choose who does the work | `--model claude`, `--model codex`, `--model deepseek/deepseek-v4-pro`, `--model ollama/<name>` |
| look without touching | `--mode plan` |
| stop being asked about each edit | `--mode accept-edits` (commands still ask) |
| continue yesterday's session | `varuna --resume` |
| use it from a script | `--output-format json`: one event per line, exit code 0 only when done |
| see what a delegated agent did | `varuna trace` |
| use it from an editor | `varuna acp` (Agent Client Protocol) |
| let another agent use its tools | `varuna mcp serve` |
| measure models on your own tasks | `varuna eval suite.toml` |

Settings live in `varuna.toml` (shared), `varuna.local.toml` (yours) and your
user config folder. `varuna config` shows each value and where it came from. A
turn stops after 5 dollars of metered cost; change `max_turn_usd` to allow more.

## Skills

Your installed Claude, Codex and agent skills are found automatically, and
three are built in: `frontend`, `backend` and `code-review`. Each merges the
separate skills and lessons this project grew out of. `varuna skills` lists
them all; `/<skill> <task>` runs one.

## What it does not protect you from

Permissions stop mistakes, not attacks: there is no sandbox yet. A trusted
project's agents and hooks run as you. Read what you trust.

## The question

> How much of the gap between a cheap coding model and an expensive one is
> closable by deterministic infrastructure, by which mechanism, and at what
> cost?

Not a parity claim. The deliverable is a curve — cheap raw, cheap in
Varuna, mid raw, mid in Varuna, strong raw — plus an ablation table
attributing the movement to specific mechanisms. Every outcome is
informative, including the one where scaffolding turns out to help less
than hoped.

Scaffolding fixes **execution** failures — a wrong import, a broken edit, a
missed test, a repeated mistake. It does not fix **judgment** failures:
choosing the wrong abstraction, misreading intent, taking an approach that
works and shouldn't have been taken. Architectural disagreement goes to the
human, not to a stronger model.

## Design

Full architecture: [`varuna-build-plan.html`](varuna-build-plan.html)
— 25 sections, the source of truth for scope. Alongside it, three
append-only logs: [`specifications.md`](specifications.md) (what each piece
must do), [`decisions.md`](decisions.md) (architectural calls, with the
alternatives that were rejected and why), and [`memory.md`](memory.md)
(task history).

Start reading at `src/engine/mod.rs` (the loop); every module says what it is
for on its first line.

## Scope and disclaimer

Varuna can authenticate to providers by connecting **your own**
subscription accounts. This is scoped to personal use with your own
accounts: not resale, not multi-user serving.

Two things to understand before connecting an account:

- Provider terms govern what a non-vendor client may do with subscription
  credentials. They differ per provider and they change. Each is checked
  individually before any public release; any provider whose terms don't
  permit it ships API-key-only.
- The downside of a detected non-official client is not only that a flow
  stops working — the **account** can be rate-limited or suspended.

Account connection is deliberately **never load-bearing**. Every model
backend keeps a working API-key path, and the test suite passes with every
OAuth credential revoked. The local backend needs no auth at all.

## Development

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

Provider keys stay in the environment or the OS keyring, never in the
repository.

Attributions for adapted design in [`THIRD_PARTY.md`](THIRD_PARTY.md).
Licence is not yet chosen — an open item, since it interacts with the
personal-use scope above.
