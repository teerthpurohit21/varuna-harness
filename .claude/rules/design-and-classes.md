---
paths:
  - "**/*.py"
---

# Class and module design

## Single responsibility
A class or module should have one reason to change. If describing what a
class does requires "and," it's probably two classes. In Harness this
shows up concretely: a backend adapter's only job is translating one
vendor's wire format to `ToolCall` — it does not also decide routing
policy, log to the lessons file, or manage the approval gate. When you
notice a class doing two unrelated things, split it before adding a
third.

## Small classes, not just small functions
Classes should be small too, measured by number of responsibilities, not
line count. A class with a huge public surface (dozens of methods) is
usually several classes glued together out of convenience. Prefer
several small, obviously-named classes over one that "does everything
related to X."

## Depend on abstractions, not concrete details
High-level code (the plan/act/observe loop) should depend on interfaces
(`BackendAdapter`, `ToolCall`) not on concrete backend implementations.
This is why the normalizer layer exists at all — the loop, logging, and
eval harness must never branch on which backend produced a `ToolCall`.
When you're tempted to `isinstance()`-check a backend type in loop code,
that's the signal the abstraction leaked; fix the interface instead.

## Objects vs. plain data
Keep a clean line between objects that hide state behind behavior (a
`BackendAdapter` with a `send()` method) and plain data structures that
just carry values (a `ToolCall` Pydantic model with no behavior beyond
validation). Don't build hybrids — a class that exposes all its fields
*and* has business-logic methods is the worst of both: hard to extend
with new data shapes and hard to extend with new behavior. If you find
yourself reaching through an object's public fields to make a decision
that object should be making itself, move the decision onto the object
(this is the "tell, don't ask" instinct, and it's also why
`error-handling.md` says don't return `None` to signal absence — let the
object that has the information decide the behavior).

## Separate construction from use
Don't let ordinary runtime code decide which concrete class to
instantiate. Object construction (which `BackendAdapter` subclass to
build, wiring config into it) belongs in one identifiable place — a
factory or the CLI's startup path — not scattered through the loop.
Runtime code should receive already-constructed objects and just use
them. This is what makes the "cheapest-backend-by-default,
escalate-on-failure" policy swappable without touching loop internals.

## Simple design, in priority order
When judging whether a design is good enough to ship, check in this
order:
1. It passes its tests.
2. It has no duplicated logic.
3. It expresses the intent of every class and function clearly (names,
   structure — not comments doing the work names should).
4. It has no more classes or functions than the above three points
   require — don't add ceremony (an interface with one implementation, a
   factory for something never varied) that isn't earning its keep yet.

Apply these in order: don't sacrifice passing tests or de-duplication for
the sake of a smaller class count.
