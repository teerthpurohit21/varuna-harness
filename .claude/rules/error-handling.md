---
paths:
  - "**/*.rs"
---

# Error handling

The verify/escalate/cross-review loop is this project's actual thesis —
a swallowed or defaulted exception here doesn't just lose one bug, it
quietly breaks the mechanism the whole harness is supposed to prove out.

- Don't swallow exceptions. Only catch one you can fully handle, or are
  re-raising with more context — never a bare `except: pass`.
- When you catch and re-raise as a different exception, chain it:
  `raise NormalizerError(...) from exc`, not a bare `raise NormalizerError(...)`.
  Losing the original traceback is exactly the failure mode that makes a
  verify-loop failure unreadable later.
- Never return a default/`None` on a caught exception unless you are
  certain it can't mask a real failure. Silently returning "no tool
  calls found" instead of surfacing a parse error is how a step passes
  verification it should have failed.
- Don't log a re-thrown exception at the point you catch it — log once,
  where it's finally handled (or let it propagate to the loop's own
  error handling). Logging at every layer it passes through just adds
  noise that makes the real failure harder to find in the trace.
- Catch specific exception types, not bare `Exception`, except at the
  loop's outermost boundary where an unexpected failure needs to trigger
  escalation rather than crash the process.
