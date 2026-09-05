---
paths:
  - "**/*.py"
---

# Python style

- Strictly adhere to PEP 8; type hints are mandatory on all function and
  method signatures.
- Pydantic models for all data crossing a boundary (config, the
  normalized `ToolCall` object, anything (de)serialized from JSON).
- No magic numbers besides -1/0/1/2 — name a constant instead
  (`MAX_ESCALATION_RETRIES`, not a bare `3` in the retry loop).
- Keep functions/methods short — soft cap ~25-30 lines and ~4 branch
  points (`if`/`elif`/`for`/`while`/`except` per method). Past that, it's
  usually doing two things; split it or find a simpler approach.
- Keep parameter lists short — soft cap ~4. Beyond that, extract the
  parameters into a Pydantic model or dataclass rather than adding a
  fifth positional/keyword argument.
- Minimize variable scope — declare a name where it's first used, not at
  the top of the function "just in case." `i`/`j`/`k` are fine for loop
  counters with no semantic meaning; everything else gets a descriptive
  name.
- No duplicated logic — extract a shared helper before copy-pasting a
  block with one or two things changed. Design patterns and small,
  focused functions are almost always the fix.
- Never `print()` for diagnostics — route through the project logger.
  Rich console output is the one exception: it's the CLI's actual UI
  layer, not a debug channel, so it's expected in `cli`/rendering modules.
- Subprocess calls (the `claude`/`codex`/`agy`/`ollama` wrappers) take
  argument lists, never `shell=True` with interpolated strings — this
  layer is the project's real injection surface since it composes
  commands from repo paths and task text.
- Never bake API keys or tokens into source — read from env vars or a
  config file at runtime, per the Packaging section of
  `harness-build-plan(1).html`.
- No commented-out code, and no changelog/journal-style comments in
  source (`# 2026-09-10: changed this because...`) — that history
  belongs in git and in `memory.md`/`decisions.md`, not embedded in the
  file itself where it goes stale and misleads the next reader.

## Concurrency

Harness runs concurrent backend calls and subprocess orchestration via
`asyncio`, not threads — but the same defense principles apply:

- Give each concurrent task a single responsibility; don't let one
  coroutine juggle unrelated state on behalf of several callers.
- Limit the scope of data shared across concurrent tasks. Where
  possible, pass copies (or immutable data — a Pydantic model, a tuple)
  into a task rather than a shared mutable object multiple tasks touch.
- Keep concurrent tasks as independent as possible — avoid one task's
  correctness depending on the timing or completion order of another
  unless that ordering is made explicit (`await`ed directly, not assumed
  from scheduling behavior).
