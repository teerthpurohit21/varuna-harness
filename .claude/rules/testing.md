---
paths:
  - "**/*.py"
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
- Place `test_*.py` next to (or under `tests/` mirroring) the module it
  covers.

## Testing an agent harness specifically

- **Verify the world, not the self-report.** Never assert on what the
  harness said it did. A test that checks a tool returned "file written"
  passes when the write silently failed; a test that reads the file back
  does not. Assert against real state — the filesystem, the process table,
  the git object store, the session database. This project's whole claim
  is that a confident report is not evidence; the test suite does not get
  an exemption from its own thesis.
- **Test the real entry path.** Drive the CLI or the public API, not
  internals. Most integration defects live in the wiring a unit test
  skips.
- **Prefer the real implementation to a mock** wherever affordable. A
  mocked backend adapter cannot reproduce the error-shape divergence that
  the normalization rule exists to absorb, so mocking it tests the mock.
- **Test resource ownership explicitly**: that disposal reaches
  quiescence, that no subagent or background job outlives its parent, that
  temp directories are removed. These defects never surface in one run and
  always surface in a long one.
