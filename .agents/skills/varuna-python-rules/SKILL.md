---
name: varuna-python-rules
description: Apply Varuna's canonical Python engineering rules before modifying Python source or tests. Use for any `.py` change in this repository; do not use for documentation-only or non-Python work.
---

# Varuna Python Rules

Before changing Python source or tests, read these canonical project rules in
`.claude/rules/` in full:

- `python-style.md`
- `naming.md`
- `comments.md`
- `formatting.md`
- `error-handling.md`
- `design-and-classes.md`
- `boundaries-and-smells.md`
- `testing.md`
- `runtime-safety.md`

Apply them together with `CLAUDE.md` and `AGENTS.md`. The source files above
remain authoritative: do not duplicate or rewrite their content here.

For every implementation change, preserve Varuna's phase gate, write or
update the relevant test first, run the applicable verification rung, and
record task completion in `memory.md` as required by `CLAUDE.md`.
