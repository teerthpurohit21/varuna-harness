---
paths:
  - "**/*.py"
---

# Naming

- Names must reveal intent — if a name needs a trailing comment to explain
  what it holds, the name is wrong. `days_since_creation`, not `d  # days`.
- Don't leave false clues. Don't call something a `list` (or type-hint it
  as `List`) unless it's actually a list — use `Set`/`dict`/whatever it
  is. Don't reuse a near-identical name for a materially different
  concept (`get_active_backend` vs `get_active_backends` vs
  `get_active_backend_info` in the same module is a trap, not a feature).
- Names must be pronounceable and searchable. Single-letter names are
  fine only for a loop counter with no semantic meaning and a scope of a
  few lines; everything else gets a real word. A constant used in more
  than one place needs a name greppable enough to find every usage.
- No encoding tricks — no Hungarian-notation-style type prefixes, no
  `m_`/`_` scope prefixes beyond Python's own single-underscore
  convention. The type checker and the editor already tell you the type;
  don't make the human re-derive it from the spelling.
- One word per concept, used consistently project-wide. Don't let
  `fetch`, `retrieve`, and `get` coexist as synonyms for the same kind of
  operation across different modules — pick one verb and use it
  everywhere in Harness (`get_backend`, not `fetch_backend` in one file
  and `retrieve_backend` in another).
- Classes and Pydantic models get noun names (`ToolCall`, `BackendAdapter`).
  Functions and methods get verb or verb-phrase names
  (`normalize_tool_call`, `escalate_on_failure`). A function that returns
  a boolean should read as a question (`is_valid`, `has_expired`).
- Add context by scoping, not by prefixing every related name with the
  same word. If several variables clearly belong together
  (`street`, `city`, `zip_code`), that's a signal to group them into a
  Pydantic model or dataclass, not to prefix them all `addr_`.
- Prefer a name a few characters longer if it removes ambiguity. Don't
  add context that's already given by the enclosing scope (a method on
  `BackendAdapter` doesn't need to be named
  `backend_adapter_send_message` — `send_message` is enough).
