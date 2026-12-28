---
paths:
  - "**/*.rs"
---

# Types and modules

## One reason to change
If describing what a type or module does needs "and", it is probably two. A
backend adapter translates one vendor's wire format into `ToolCall`. It does not
also choose the route, write the session or ask for permission. When you notice
two jobs, split before adding a third.

## Small means few jobs
Judge a module by its number of responsibilities, not by its lines. Several
small modules with obvious names beat one that does "everything about X".

## Depend on the interface
The loop knows `ModelBackend`, `AgentBackend` and `ToolCall`, never a concrete
provider. If loop code wants to know which backend it has, the interface is
missing something: fix it there.

## Behaviour or data, not a mix
Either a type hides its state behind methods, or it is plain data with public
fields (`ToolCall`, `Usage`, `Evidence`). Where code reads a type's fields to
make a decision that the type should make, move the decision onto the type.
"Nothing there" and "could not find out" are different answers: `Ok(None)` is
the first, `Err` the second.

## Build in one place, use elsewhere
Choosing and wiring concrete types belongs in the factories (`backends::model`,
`backends::agent`) and in the CLI's start-up. Everything else receives what it
needs. That is what makes "cheapest first, escalate only after a failed check" a
setting instead of a code change.

## Simple design, in this order
1. It passes its tests.
2. Nothing is said twice.
3. Names and structure show the intent, without comments doing that work.
4. It has no more types and functions than 1 to 3 need. No trait with a single
   implementation, no factory for something that never varies.

Never trade a passing test or a removed duplicate for fewer types.
