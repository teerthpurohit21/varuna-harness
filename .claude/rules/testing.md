---
paths:
  - "**/*.rs"
---

# Testing

- Practice TDD on non-trivial logic: write the test, watch it fail, write
  the code that passes it, then refactor with the test as a safety net.
  This mirrors the project's own "mandatory verification" thesis — its
  own build should follow the rule it's built to enforce.
- Test the contract, not the internals. A test suite that has to be
  rewritten every time you refactor internals without changing behavior
  is coupled to the wrong layer. Don't expose private methods or
  internal data structures just to make them testable.
- Test each unit in isolation — mock or fake its dependencies (the
  backend adapters, subprocess calls, the filesystem) rather than
  hitting them for real, except in explicit integration tests.
- One behavior per test, named for what it verifies
  (`test_escalates_after_max_retries`, not `test_loop_2`), and prefer one
  assertion per test — multiple asserts usually mean the test is covering
  more than one concept and should be split.
- F.I.R.S.T.: tests should be Fast (a slow suite stops getting run),
  Independent (no test depends on another's side effects or run order),
  Repeatable (same result in any environment, no flaky network/timing
  dependence), Self-validating (pass/fail, no reading log output to
  decide), Timely (written just before the code that makes it pass, per
  TDD above — not bolted on afterward).
- Unit tests sit in the module they cover (`#[cfg(test)] mod tests`). A model
  is faked by implementing `ModelBackend`; see `src/engine/tests.rs`.
- Tests never touch the real home directory, keyring or network, and never
  make a paid call.
