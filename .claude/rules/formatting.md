---
paths:
  - "**/*.rs"
---

# Formatting

`cargo fmt` decides the layout. Never work against it. What it cannot decide:

- **File size**: a file past a few hundred lines is a sign to look for a split
  along responsibilities.
- **Reading order**: the public entry point first, then what it calls, going
  down. A reader who starts at the top should get the gist before the details.
- **Vertical grouping**: a blank line separates two ideas. Lines that belong
  together stay together.
- **Vertical distance**: bind a value just before its first use. Keep a private
  helper next to its only caller.
- **Long expressions**: break a long iterator chain or a nested `match` into
  steps with names.
