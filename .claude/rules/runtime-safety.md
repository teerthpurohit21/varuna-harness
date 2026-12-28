---
paths: ["**/*.rs"]
---

# Runtime safety

Bug-class rules for lifecycle, concurrency, subprocess and teardown code —
the places an agent harness actually breaks. Each one is a defect class
that is cheap to prevent and expensive to diagnose. Architecture-level
statements of the same ideas live in `CLAUDE.md`; this file is the
mechanical form, and it loads only when Rust is being touched.

## Subprocess and process hygiene

- **Report orthogonal outcomes independently.** A process can time out
  *and* exit 0, because it trapped the signal. Return `timed_out`,
  `signal` and `exit_code` as separate fields; never nest one inside
  another's branch. Nesting them is how a cut-short test run gets read as
  a clean pass — a false green, which is the worst defect this codebase
  can ship.
- **Scrub the child environment.** Subprocesses must not inherit variables
  matching key/secret/token/password patterns unless a rule explicitly
  passes one through. `src/process.rs` does this for every child: start
  programs through it. A test runner does not need a provider API key, and
  anything the child prints may end up in a transcript.
- **Temp files are private and unpredictable.** Owner-only directory,
  random names, exclusive open so an existing path is an error rather than
  a silent reuse. Predictable world-readable paths invite symlink races.
- **Never traverse link-shaped paths.** Before removing a path that may be
  a symlink or a Windows junction, check and unlink the link directly —
  unlink removes only the link and refuses a real directory. Reserve
  recursive deletion for paths known to be real directories. Windows
  junction semantics differ from POSIX symlinks and the naive recursive
  call is the dangerous one.

## Lifecycle and teardown

- **Disposal must reach quiescence, not just request it.** Signal, then
  *await* the child's exit. A teardown that issues kills and returns
  leaves orphans — background jobs and subagents still running after the
  task reported complete.
- **Close listener and notification registries before killing.** Late
  completions from dying children then stay silent instead of firing
  handlers against torn-down state.
- **Contain a failing hook at the dispatcher.** A hook that crashes, hangs or
  answers nonsense must not end the turn, nor starve the hooks after it. We
  import hooks from other agents' project configs, so a broken one is
  expected input, not an edge case.
- **Async state is not synchronous state.** "Idle" is not the completion
  of the specific request you sent — queued follow-ups, steering and
  injected work can share one busy interval. Define the interval you mean
  explicitly, and handle the branch where the awaited transition can never
  occur, or the wait hangs forever.

## Error surfaces

- **Normalize at the public boundary.** Backend adapters signal failure in
  different ways — an HTTP status, an error event in the stream, a
  malformed chunk. Each adapter turns them into one form,
  `Error::Backend` with a `BackendErrorKind`, so callers never guess
  whether the provider, the transport or our own parsing failed.
- **No error escapes the tool pipeline.** A failure at any stage — hook,
  guard, approval, tool body, result snapshot — becomes an error result
  for that call. An escaped error is how a tool call ends up with no
  result at all, which breaks the ledger rule, resume, and the eval
  trajectory.
- **Fail closed.** An approval that cannot be obtained is a denial, never
  a timeout into allow. Guards may deny or abstain; a guard must never be
  able to grant.
