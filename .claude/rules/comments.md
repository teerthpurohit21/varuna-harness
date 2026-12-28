---
paths:
  - "**/*.rs"
---

# Comments

A comment is a fallback for when the code can't express something on its
own — never a substitute for writing the code clearly in the first place.

- Try the code first. If a comment would explain *what* a block does,
  extract that block into a well-named function instead — the function
  name replaces the comment and can't drift out of sync with what it
  wraps.
- Write a comment only for the *why* that isn't visible in the code
  itself: a non-obvious constraint, a workaround for a specific backend
  quirk, a reason an easier-looking approach was rejected. If removing
  the comment wouldn't confuse a future reader, don't write it.
- Never leave a comment that just restates the line under it
  (`retries += 1; // increment retries`). It adds nothing and is one more
  thing to go stale.
- No commented-out code, ever (covered in `rust-style.md`) — and no
  comments that narrate history (`// changed this on 2026-09-10`,
  `// was previously X`). History belongs in git and `memory.md`.
- A comment describing a *warning* or *consequence* is worth keeping —
  e.g. noting that a retry loop must stay bounded because the backend
  it's calling has no server-side timeout. That's exactly the kind of
  non-obvious fact code can't carry on its own.
- Comments must stay physically next to what they describe and must be
  updated in the same diff as the code they explain. A comment that's
  drifted from the code it sits above is worse than no comment — treat
  finding one as a bug to fix, not a nuisance to route around.
