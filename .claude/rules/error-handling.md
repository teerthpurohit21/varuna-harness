---
paths:
  - "**/*.rs"
---

# Error handling

Varuna's claim rests on the verify and escalate loop. An error that is swallowed
or turned into a normal value here does not only hide one bug: it makes the
measured result wrong.

- Never drop an error. Handle it fully, or pass it on with `?`. `let _ =`,
  `.ok()` and `unwrap_or_default()` on a `Result` need a reason in a comment.
- Add what the reader needs when you pass an error on: what was tried, on which
  file or service, and what to do next. Keep the cause in the text or as
  `#[source]`.
- Never return a default for a failure unless it is certain that it cannot hide
  one. "No tool calls found" in place of a parse error is how a step passes a
  check that it should have failed. "Could not find out" is not "none".
- Report an error once, where it is handled. Not at every layer it passes.
- Match on `BackendErrorKind` and `io::ErrorKind`, not on message text. Catch
  everything only at the outermost edge: the tool pipeline and the CLI.
- No `unwrap`, `expect` or indexing on outside data (`rust-style.md`).
