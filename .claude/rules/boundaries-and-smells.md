---
paths:
  - "**/*.rs"
---

# Boundaries and general code smells

## Wrapping outside code
Varuna leans on outside programs and services: the `claude`, `codex`, `agy` and
`gh` programs, the providers' HTTP APIs, git, SQLite, the OS keyring. Their
shape must not leak through the code.

- Wrap each behind a narrow interface shaped for what Varuna needs, not for all
  the vendor offers. `ModelBackend` and `AgentBackend` exist so that the engine
  never sees a vendor's JSON; `Forge` does the same for GitHub.
- Changing or upgrading a dependency is then a one-file change, and a test can
  use a fake.
- Not sure how a library or program behaves? Pin it down with a small throwaway
  test or a recorded real reply before building on it.

## Talk to friends, not strangers
Call methods on `self`, on what you created, on your parameters and on your own
fields. A chain such as `cx.options.backend.config.timeout` ties you to the
inside of things you do not own. Ask what you hold for the answer.

## Feature envy
A function in module A that mostly reads fields of a type from module B belongs
on that type, in B.

## One place for each distinction
The same `match` on a backend, provider or agent repeated in several places
belongs in one table or one method (`CLIS` in `backends/agent/mod.rs` is the
pattern). Outside `src/backends/` nothing asks which vendor it is talking to.

## Structure over convention
Make a broken rule impossible to write instead of documenting it. A trait method
without a default, an enum in place of two flags, a typed struct with
`deny_unknown_fields`: each is stronger than a comment saying "remember to".

## Do not be arbitrary
Have a reason you can say aloud for where a helper lives and which module owns a
constant. The next person copies the placement.

## Name boundary arithmetic
An `index + 1` or `len - 1` that appears twice gets a name and one home.
