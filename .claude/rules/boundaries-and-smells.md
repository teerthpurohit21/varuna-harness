---
paths:
  - "**/*.py"
---

# Boundaries and general code smells

## Wrapping third-party and external code
Harness leans on external boundaries constantly — the `claude`/`codex`/
`agy`/`ollama` CLIs, HTTP clients for backend APIs, the eventual
SQLite session store. Don't let a third-party API's shape leak through
your whole codebase:

- Wrap it behind a narrow interface shaped for what Harness actually
  needs, not the vendor's full surface. `BackendAdapter` exists so the
  rest of the system never imports an `openai`/`anthropic`/vendor SDK
  type directly.
- This makes swapping or upgrading a dependency a one-file change, and
  makes it possible to substitute a fake in tests without touching
  business logic.
- When you're not yet sure how a third-party library behaves, write a
  small throwaway script or test that pins down your understanding
  before wiring it into production code — cheaper to learn its quirks in
  isolation than while debugging integrated failures.

## Law of Demeter — talk to friends, not strangers
A method should only call methods on: itself, an object it created, an
object passed to it, or an object it holds as a field. Avoid reaching
through a chain (`ctx.get_options().get_backend().get_config().timeout`)
— it couples you to the internal shape of objects you don't own. If you
need something buried three objects deep, ask the object you actually
hold for it directly and let it fetch the rest.

## Feature envy
If a function in module A spends most of its body calling accessors on
an object from module B to compute something, that logic probably
belongs as a method on B's class, not as a free function in A poking at
B's internals.

## Prefer polymorphism to repeated type-branching
A single `if backend_type == "claude": ... elif backend_type == "codex":
...` chain repeated in multiple places is a sign the branching should
collapse into one factory that returns the right `BackendAdapter`
subclass, with each subclass implementing its own behavior. One
switch/branch point per concern, not the same branch copy-pasted
everywhere it's needed.

## Structure over convention
Where possible, make an invariant impossible to violate rather than
merely documenting it. A base class with an abstract method that
subclasses must implement is stronger than a comment saying "remember to
implement this." A Pydantic model with validation is stronger than a
docstring saying "this field must be positive."

## Don't be arbitrary
When you make a structural choice (where a helper lives, which module
owns a constant), have and be able to state a reason. An unexplained
placement invites the next person to move it somewhere equally arbitrary,
and the codebase drifts toward disorder one small unprincipled decision
at a time.

## Encapsulate boundary conditions
Off-by-one-prone arithmetic (`index + 1`, `len(x) - 1`) that appears more
than once should be named and computed in one place, not repeated inline
at every call site.
