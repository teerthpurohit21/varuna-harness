---
paths:
  - "**/*.rs"
---

# Testing

- Test first on anything with a branch, a loop or a parser: write the test, see
  it fail for the right reason, write the code, then tidy up.
- Test what callers rely on, not how it is done inside. A test that breaks on
  every refactoring tests the wrong layer. Do not make something public only for
  a test.
- One behaviour per test, named after it: `undo_keeps_later_edits`, not
  `test_undo_2`.
- Fast, independent of order and of each other, the same result on every
  machine, and pass or fail without reading output. No fixed sleeps: wait for the
  thing itself, with a limit.
- Unit tests sit in the module they cover (`#[cfg(test)] mod tests`), long ones
  in a `tests.rs` beside it. `tests/start.rs` runs the program itself.
- Fake a model by implementing `ModelBackend` (`src/engine/tests.rs`) and an
  agent by implementing `AgentBackend` or with a small script as its program.
- Never block a runtime thread in an async test: no `std::sync::Barrier`, no
  `thread::sleep`. It hangs at random. `tokio::sync` has both.
- Tests never touch the real home folder, the keyring or the network, never
  change the process environment, and never make a paid call.
