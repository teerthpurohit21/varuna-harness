# Varuna

One harness for every coding agent and model.

Varuna runs your task with a model you have a key for, a local model, or a
coding agent you already use (Claude Code, Codex, Antigravity). It checks the
result itself, can undo it, and can put several agents on one goal at once.

**Status: early, usable.** One Rust binary, tested on Linux. macOS is untested.
Windows is not supported yet.

## Install

```bash
cargo install --path . --root ~/.local   # needs Rust 1.91 or newer; puts it in ~/.local/bin
varuna doctor                            # what is installed, signed in and ready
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
varuna run "@claude:opus fix the parser bug @codex write tests for the lexer"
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
| continue a swarm that stopped | `varuna swarm --resume` |
| use it from a script | `--output-format json`: one event per line, exit code 0 only when done |
| see what a delegated agent did | `varuna trace` |
| use it from an editor | `varuna acp` (Agent Client Protocol) |
| let another agent use its tools | `varuna mcp serve` |
| measure models on your own tasks | `varuna eval suite.toml` |

Settings live in `varuna.toml` (shared), `varuna.local.toml` (yours) and your
user config folder. `varuna config` shows each value and where it came from. A
turn stops after 5 dollars of metered cost; change `max_turn_usd` to allow more.

## Several agents in one chat

Name them in the message. Each gets the text after its name, and all of them
work at the same time:

```
@claude:opus fix the login bug @codex write tests for the cart @agy explain the build
@claude @codex is this migration safe?
```

A name is `claude`, `codex` or `agy`, one of them with a model
(`claude:haiku`), or `provider/model` for a model you have a key for. Each
works in its own copy of your files as they are now, uncommitted work
included. What they change is then put into your files and checked once, and
`/undo` takes it all back. If two changes collide, the second agent redoes its
part. If your files changed meanwhile and the result no longer fits, it stays
on a branch and Varuna says which.

You can also just ask: "have codex and gemini each review this". Claude, Codex
and API models that lead a chat can start other agents themselves. Agents
started this way cannot start more.

This needs a git repository with at least one commit. The chat waits until all
of them are done; Ctrl-C stops them.

`varuna swarm` is for one big goal: it splits the goal, shows you the plan, and
leaves the result on a branch.

## Skills

Your installed Claude, Codex and agent skills are found automatically, and
six are built in. `frontend`, `backend` and `code-review` each merge the
separate skills and lessons this project grew out of. `harness-lessons` holds
what building Varuna taught, `yama` is for tests and `shani` for security.
`varuna skills` lists them all; `/<skill> <task>` runs one.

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

## Accounts

A ChatGPT plan can be used directly: `varuna auth login openai` runs the
sign-in OpenAI offers to open-source and local apps. Claude and Google
subscriptions, and ChatGPT's if you prefer, are used through their own
signed-in command-line tools, which Varuna starts. It never takes their login
or poses as them. Other model providers are reached with an API key;
OpenRouter also offers a browser login (`varuna auth login openrouter`).
Ollama needs no account.

If `OPENAI_API_KEY` is set, it is used before the ChatGPT login and costs money
per token. To use the plan first, put this in `varuna.toml`:

```toml
[providers.openai]
credential = "chatgpt"
```

This is for personal use with your own accounts: not resale, not serving other
people. Each provider's terms still apply to what you run through it.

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
