---
paths:
  - "**/*.py"
---

# Formatting

Formatting is communication, not decoration — a consistent shape lets a
reader's eye find what matters without conscious effort. Enforced via
`ruff format` (see `python-style.md`); these are the conventions behind
that tooling and the judgment calls a formatter can't make for you.

- **File size**: a source file that's grown past a few hundred lines is a
  signal to split it, not a target to hit before splitting. Prefer many
  small, single-purpose modules over one file that tries to be the whole
  subsystem.
- **Top-to-bottom reading order**: within a file, put the highest-level,
  most-public entry point first, then let each function be followed by
  the functions it calls, descending in abstraction level as you read
  down. A reader should be able to skim top to bottom and get the gist
  before hitting implementation detail.
- **Vertical grouping**: blank lines separate distinct ideas; the absence
  of a blank line signals two things belong together. Related statements
  (a variable and the loop that immediately uses it) stay tight; unrelated
  ones get a blank line between them. Don't let unrelated concepts run
  together just because nothing forced a line break.
- **Vertical distance**: keep closely related code close together.
  Declare a variable right before its first use, not at the top of a long
  function "for visibility." Keep a private helper near the function
  that's its only caller, not alphabetized to a random spot in the file.
- **Horizontal width**: keep lines short enough to read without
  scrolling — long chained expressions or deeply nested comprehensions
  should be broken into named intermediate steps instead of packed onto
  one line.
- **Team consistency over personal preference**: once a formatting
  convention is established for this repo (via `ruff format` config), it
  applies everywhere without exception. Don't hand-format around the
  tool's output because you'd have chosen differently — fix the config if
  the convention itself is wrong, don't fight it file by file.
