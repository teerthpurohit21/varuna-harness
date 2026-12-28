---
paths:
  - "**/*.rs"
---

# Naming

- A name says what the thing is for. If it needs a comment to explain what it
  holds, the name is wrong: `days_since_creation`, not `d`.
- No false clues. Do not call a set a list, and do not give three different
  things nearly the same name (`active_backend`, `active_backends`,
  `active_backend_info`).
- Names can be spoken and searched for. A single letter is fine in a short
  closure or a loop of a few lines, nowhere else.
- No type or scope in the name (`str_name`, `m_count`). The compiler knows.
- One word per idea in the whole project. If the code says `resolve` for turning
  a selector into a credential, do not add `fetch` and `lookup` for the same.
- Types are nouns (`ToolCall`, `Ladder`). Functions are verbs or, for a cheap
  getter, the noun itself (`provider()`, not `get_provider()`). A function that
  returns `bool` reads as a question (`is_trusted`, `has_secret`).
- Give context by grouping, not by a prefix on every field. The module is part
  of the name: `checkpoint::restore`, not `checkpoint::restore_checkpoint`.
- A few more letters are fine when they remove a doubt.
