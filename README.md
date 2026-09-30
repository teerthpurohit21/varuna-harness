# Varuna

A model-agnostic control plane for coding agents.

Claude Code and Codex are backends it wraps, not competitors it replaces.
Varuna adds the layer none of them has a reason to build: provider-neutral
state, cross-model review, and routing that picks a model per step.

**Status: pre-alpha.** The W1 CLI and configuration foundations are underway;
the agent runtime subsystems are still placeholders. Missing pieces raise
`NotImplementedError` rather than silently returning a wrong default.

The W1 CLI can initialize a repository with `python -m varuna init`. This
creates a tracked, non-secret `varuna.toml` in the current directory and
preserves an existing file. It is the shared project-config file; it does not
connect an account, start a
session, or provision agents yet.

The first typed setting is `output_format`, which permits `text` (the default)
or `json`. The project-settings reader now parses and validates `varuna.toml`
without creating or changing files. Run `python -m varuna config show` to see
the validated value: text output for `text`, or a JSON object for `json`.
This command combines built-in defaults, user-wide settings, and the shared
project file. Local files, environment overrides, and CLI value overrides
remain W1 work.

User-wide settings now load from `config.toml` inside Varuna's user config
directory. Find its location with:

```powershell
python -c "from varuna.config import user_config_dir; print(user_config_dir() / 'config.toml')"
```

The shared project's `varuna.toml` overrides the user setting when both set
`output_format`. `config show` can inspect a different user config directory
with `--user-config-dir <path>`; it never creates either config file.

The event renderer can read a versioned JSONL file without a session database
or model connection. The checked-in fixture demonstrates all W1 event views:

```powershell
python -m varuna events render tests/ui/fixtures/events_v1.jsonl
python -m varuna events render tests/ui/fixtures/events_v1.jsonl --output-format json
```

This currently displays typed, non-secret event metadata. Live session event
writing and tool-output rendering are still W1 work.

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

The tree mirrors the plan — every package's docstring names the section it
implements, so the architecture is navigable from the directory listing.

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

Create the project environment and install the complete development feature set.
All paths are repository-relative, so the same commands work for every Windows
contributor:

```powershell
uv venv --python 3.11 venv
.\venv\Scripts\Activate.ps1
uv pip install -e ".[anthropic,openai,google,repo,graph,mcp,dev]" hatchling "graphifyy>=0.9.61"
pytest
ruff check .
ruff format --check .
```

Provider credentials remain optional and must be supplied through the
environment or OS keyring, never committed to the repository.

Attributions for adapted design in [`THIRD_PARTY.md`](THIRD_PARTY.md).
Licence is not yet chosen — an open item, since it interacts with the
personal-use scope above.
