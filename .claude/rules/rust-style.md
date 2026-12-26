---
paths:
  - "**/*.rs"
---

# Rust style

- `cargo fmt` and `cargo clippy --all-targets -- -D warnings` are clean before
  a commit. Allow a lint only next to the line that needs it, with the reason.
- No `unwrap`, `expect` or indexing on anything a user, file, network or child
  process controls. Return `Error` with a message that says what to do next.
  Tests may unwrap.
- Data that crosses a boundary (config, `ToolCall`, session events, provider
  replies) is a typed serde struct. Unknown fields in *our* config are errors;
  unknown fields from *others* are ignored.
- Name a constant instead of a bare number, with its unit (`IDLE_LIMIT`,
  `MAX_LINE`).
- Commands take argument lists. Never build a shell string from a path or from
  model text. `sh -c` is only for command lines the user or project wrote, and
  for the `bash` tool, whose command has passed the permission check.
- `unsafe` is for libc calls the standard library lacks. Each block says why it
  is sound.
- A deliberate shortcut is marked `// shortcut: <limit>, <when to upgrade>`.

## Concurrency

- Tokio tasks, not threads. Blocking work (keyring, large files, prompts) goes
  through `spawn_blocking`.
- Never hold a lock across an `.await` unless it is a `tokio::sync` lock that
  exists for that purpose.
- Every wait can be cancelled. Pass the turn's `CancellationToken` down; a
  fresh token makes Ctrl-C do nothing.
- Dropping a future must be safe: children are killed and reaped by a guard,
  not by code after the `.await`.
