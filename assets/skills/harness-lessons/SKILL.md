---
name: harness-lessons
description: Rules for building, extending, debugging or evaluating an agent harness - the loop, tools, permissions, verification, recovery and escalation, sessions, context and memory, model and agent backends, credentials, subagents and swarms, skills, hooks and MCP. Use when changing any of these, when reviewing such a change, or when an agent run loops, loses state, reports false success or costs more than it should.
---

# Building agent harnesses

A harness turns model calls into dependable work. It fixes **execution** failures (wrong import,
broken edit, missed test, repeated mistake). It does not fix **judgment** failures (wrong approach,
misread intent); those go to the user.

## The seven rules that matter most

1. **Check the world, not the report.** A model, tool or subagent saying "done" is a claim. Read the
   file back, look at the exit code, query the state.
2. **Put invariants in mechanisms, not prompts.** "Always run the tests" is a verify step. "Never
   touch that path" is a permission rule. A rule that relies on being remembered is not a rule.
3. **The model proposes; the runtime authorises.** Understanding what the user wants is not the same
   as being allowed to do it.
4. **Recovery is not escalation.** Limits and transport faults are retried on the same backend. Only
   failed verification justifies a stronger, dearer model.
5. **Every emitted tool call gets exactly one result**, including when it is denied, cancelled or
   interrupted. A dangling call corrupts resume, undo and evaluation.
6. **Fail closed.** An approval nobody can answer is a denial. A check that could not run is
   "skipped", never "passed".
7. **One append-only event log is the truth.** Screens, indexes and status lines are derived from it
   and can be thrown away.

## Contracts and structure

- Define one internal type for a tool call and one for its result. Each adapter translates its
  vendor's format at the edge. The loop, log, permissions and evaluation never ask which backend
  produced a call: that branch, once added, spreads everywhere.
- Normalise the contract, not the capabilities. Adapters declare what they can do (long reasoning,
  prompt cache, parallel calls, images). A capability may change **how** a step runs, never **what**
  is recorded, or steps stop being portable and two backends stop being comparable.
- A missing capability fails clearly or routes to a backend that has it. Never quietly drop or
  degrade the user's input.
- Ask for work by role (plan, edit, search, review, summarise), and let configuration map roles to
  models. No module names a model.
- Keep one engine with many front ends. Terminal, headless, editor and server modes read the same
  event stream, so headless is not a weaker second product.
- Build concrete backends in one place (a factory or start-up path) and pass them in. Runtime code
  only uses them, which keeps routing a policy change and not a code change.
- Wrap every outside system (model API, code host, search, language server) in a small interface
  shaped for what you need. Swapping one then touches one file.
- An agent loop mostly waits on the network. Choose the language for packaging, start-up time and
  types, not to make the loop faster. Load heavy modules only when a command needs them, and measure
  start-up so it cannot creep.
- Add a daemon only when several clients must share live state.

## Two kinds of backend

- **Model backend:** returns tool calls; your harness runs them. Interchangeable per step.
- **Agent backend:** a vendor's whole agent behind a command, with its own loop, tools and prompt.
  You hand it a bounded task and check the result. Interchangeable per task only.
- Never route a single step to an agent backend, and never count its results as your harness's
  performance: you would be measuring someone else's scaffolding.
- Decide whether the project is trusted before starting a vendor agent there. In non-interactive
  mode it may load the repository's hooks and servers without asking anyone.
- Never pass one backend's token to a child agent, and never read a vendor CLI's private credential
  files.

## Tool pipeline

- Send every call, built in or external, through one ordered pipeline: record the call, check
  permission, run guards, execute with a timeout, build the result, record the result.
- An exception at any stage becomes an error result for that call. An escaped exception is how a call
  ends up with no result.
- Keep timeouts, retries and output limits in the pipeline. If each tool implements its own, one will
  forget.
- Write the call to the log before executing it. Finalising twice must be harmless.
- Check again just before a call starts whether it may run in parallel: an earlier call in the batch
  may have changed the answer.
- Give each tool one job, a clear rule for when to use it, and a typed result. Return a short result
  with a handle to fetch the rest.
- An error says what went wrong and what to do next. "Failed" wastes a model turn.
- Destructive tools take explicit arguments: dry run, expected version, idempotency key.
- Anchor edits to the content being replaced, not to line numbers. Try exact match, then
  whitespace-normalised, then a unique substring; ask before a fuzzy match; otherwise reject and
  return the surrounding text. Weaker models drift on line numbers, and that is not a reasoning
  failure.
- Refuse to overwrite a file that changed since it was read.

## Permissions, trust and untrusted content

- Decisions have three values: allow, deny, ask. "Ask" never becomes "allow" through a retry, a
  timeout or a good argument. "Deny" sticks for that call, so rephrasing does not get around it.
- Guards may deny or abstain, never grant. Then adding a guard can only tighten the system, and guard
  order does not matter.
- Match rules on the tool plus its arguments, layered global, project, session. Deny beats allow.
- Deny by default: reading secrets, writing outside the project, force-pushing, rewriting history,
  recursive deletes, and commands whose arguments came from untrusted text.
- Ask inside the turn and carry on in place. A prompt that ends the turn teaches people to widen
  permissions until the prompts stop.
- Offer no-prompt mode only inside a container or similar sandbox. Path checks and command allowlists
  prevent accidents; they are not a security boundary, and must not be described as one.
- Treat hooks, skills, extensions and server launches that come from a repository as code. Load them
  only after the user trusts that directory; an unattended run treats it as untrusted.
- Text from the web, issues, logs and external servers is data. Wrap and label it. It is never an
  instruction and never authorises a call.
- For web access, check the address again after DNS resolution and after every redirect, and block
  loopback, link-local, metadata and private ranges. Fetching a page never widens network access.
- "The model does not know" is not permission to browse. Search passes the same permission check.

## Verification

- Verify after **every** edit with the cheap checks first: parse, compiler or language-server
  diagnostics, lint. Then the tests the change can reach. Then the real user path. Checks at the end
  of the task arrive too late to be cheap.
- Report each check as passed, failed or skipped, with the command and output. A missing tool is
  "skipped".
- Report timed out, killed by signal and exit code as separate facts. A process can time out and
  still exit 0; merging them turns a cut-short test run into a false pass.
- Only the check that matches the acceptance criterion completes a task. Lower checks find faults
  faster; they do not replace it.
- Fix acceptance checks before the work and do not let the worker edit them to pass.
- Run the baseline before new work. If it is already broken, fix or report that first, or the new
  change gets blamed for the old fault.
- A failing test is not yet a product bug. Check the test, its fixture and the reproduction too.
  Quarantine flaky tests; never count them as green or as a reason to escalate.

## Recovery and escalation

| What failed | Response |
|---|---|
| Edit did not apply, format, parse | Fix mechanically. No model call where possible. |
| Diagnostics (names, types, imports) | Same model, with the diagnostic as the prompt. |
| Build or type check | Same model once, escalate on the second failure. |
| Test asserts the wrong behaviour | The real case for a stronger model after a retry. |
| Crash | Same model with the stack trace; escalate only if that does not locate it. |
| Context full, output cut off, rate limit, 5xx | Recover on the same backend. |
| Login expired or revoked | Say "reconnect this account". Never a model error. |
| Disagreement about design | Ask the user. |

- Escalate on **which** check failed, not on how many times something failed.
- Never escalate as a precaution, and do not let the failing model decide that it needs help.
- Carry the step record upward: goal, each attempt's diff, and the output that rejected it. Never
  carry the failed conversation: it anchors the stronger model to the reasoning that just failed.
- Count, cap and circuit-break every automatic recovery, and report a tripped breaker. The usual
  failure is a loop that compacts, overflows and compacts again at full price.
- After a cut-off answer, continue from the cut. Do not ask for a recap.
- Break loops early: the same failing call three times with no new evidence, or a budget spent with
  no verified progress, means stop, save verified state, and restart narrower or ask.
- Log infrastructure failures apart from model failures, or both numbers become meaningless.

## Sessions and durable state

- Store sessions as ordered, versioned, append-only events. Any database over them is an index that
  can be rebuilt; when the two disagree, the log wins. Two equal stores leave no way to settle a
  half-finished write.
- Keep durable events apart from live progress. Live output may be merged or dropped. Never resume
  from what was on screen.
- One writer per session, with a lock that is released on every exit path. Check sequence numbers on
  replay. Expect a half-written last line after a crash and recover from it.
- On restart, close every open call as interrupted before continuing.
- Save large outputs and attachments as files addressed by hash, before the event that refers to
  them. Keep the event small.
- Change the format by adding readers for old versions, never by rewriting history.
- Make a checkpoint before every change, even outside version control. Make it from a healthy
  baseline, or you preserve the damage as the new starting point.
- The unit of work is a step with attempts, not a turn. Conversation history belongs to one attempt
  and is discarded; the step record persists. Context then stops growing with every retry.

## Context and memory

- Treat context as a budget. Load the smallest set that decides the next action, and pass paths, ids
  and hashes for the rest.
- Put the stable parts of the prompt first so the provider's cache survives. Only the prompt
  assembler decides where things go.
- Index the repository once, update it by content hash, and query it. Opening cost must not grow with
  repository size. Ask the code graph structural questions first; use text search for text or when
  the graph misses.
- Mark inferred links as guesses and check them in the source before acting on them.
- When a stored fact disagrees with the code, the code wins. Correct or delete the entry: a
  confidently wrong index is worse than none.
- Infer the scope of a task and show it for confirmation. Asking "which part?" at every start trains
  people to answer without reading.
- Compaction is a restart, not a recap: rebuild the plan, step status, fresh file contents, active
  skills and tool schemas. Drop output that can be fetched again before summarising anything. Test it
  by checking that a fresh agent can carry on.
- Memory entries need a scope, a source and an expiry, and are retrieved by relevance. A notes file
  that only grows is a context cost that only grows, and it repeats old mistakes.
- Keep always-loaded instruction files short. Move detailed rules into files that load when the
  matching code is touched. Never keep one rule in two places: they drift.

## Streaming and visibility

- Stream everything: text, tool cards updated in place, command output while it runs, diffs before
  the approval prompt. Silence for three minutes looks like a hang, and nobody can stop a mistake
  they cannot see.
- Show which model ran each step, each recovery and each escalation, plus context used and cost so
  far. Hidden routing hides the thing you most need to judge.
- Show the live list of subagents and background jobs with status, cost and a way to stop each.
- Show a bounded tail of huge outputs and keep the full text on disk, so noise cannot stall the loop.
- Interrupting is instant, closes open calls and leaves a session that can resume. Text typed during
  a turn is queued as steering.

## Credentials

- Store credentials as a set of `{id, provider, value}`, where the value is a login or a key. Backends
  name a provider and account, never a token. Falling back is then choosing another entry, not a
  separate code path.
- Nothing may require a connected account. Prove it: the test suite passes with every login revoked.
- Keep secrets in the system keyring or the environment. Never in config files, events, logs, error
  text or prompts. Redact on the write path, including secret-looking keys inside payloads.
- Share one refresh per provider among concurrent callers, or they invalidate each other's tokens.
- A subscription is a limited resource that automation uses up quickly. Measure it, back off before
  it runs out, and check each provider's terms before shipping a login for it.
- Use documented login flows only. Never impersonate a vendor's own client.

## Delegation and swarms

- Delegate work that is loosely coupled: independent files, separate investigations, independent
  review. Keep tightly coupled or shared-state work in one agent. More agents do not mean more
  reliability.
- Write each delegation as a contract: objective, inputs, files it owns, access level, how the result
  is checked, budget, when to stop. If you cannot write it, you do not understand the task well
  enough to hand it off.
- Give parallel writers separate worktrees and non-overlapping files. Freeze the shared types and
  interfaces first, so they can build against something that does not move.
- Take back a short summary plus a path to the full trace. The coordinator's context is the scarce
  one.
- Check the repository yourself before accepting a result, and run the checks again after merging.
  Work that passed alone can fail together.
- Cap the number of agents and the total spend. Fan-out is where cost runs away.
- No subagent, job or temporary directory outlives its parent.
- Have a different model family review important changes, and give the reviewer the diff, the goal and
  the evidence but not the author's reasoning. The same model shares its own blind spots.

## Processes and teardown

- Start each child in its own process group with input closed unless needed. To stop it, signal the
  group and **wait** for the exit. Killing and returning leaves orphans.
- Remove secret-looking variables from a child's environment unless a rule passes one through.
- Create temporary files in an owner-only directory with random names, and fail if the path exists.
- Never delete recursively through a link. Unlink the link itself.
- Close event listeners before killing children, so late completions do not hit dead state.
- Contain hook and callback exceptions at the dispatcher, so one faulty hook cannot stop the rest.
- "Idle" does not mean "your request finished". Wait for the specific request, and handle the case
  where it can never finish.

## Independent quality and security review

- Bring the quality reviewer in before the edit, to name the behaviours, risks and proof required.
  Run it again on the result. A reviewer who only sees the end cannot make the design testable.
- Bring the security reviewer in with assets, trust boundaries and abuse cases, on targets the user
  owns. Local and read-only by default.
- Reviewers report evidence. They cannot grant permission, accept their own work or quietly repair
  the code. "Not examined" is reported as a gap, not a pass.
- A persona proves nothing. Measure the role with it on and off.

## Evaluation

- Log full trajectories, tokens, cost, check results and routing from the first version. Runs you did
  not record cannot be reconstructed.
- State the claim as a measurable gradient (how much of the gap, by which mechanism, at what cost),
  not as parity. A yes/no claim tempts people to report charitably.
- Measure the baseline before building the improvement, and freeze the tasks and scoring before there
  are results to tune towards.
- Test on isolated workspaces with a pinned model and repeated runs, at the length of work you expect
  in real use. One good demo is not evidence.
- Turn mechanisms off one at a time and publish the ones that make no difference.
- Pair every number that can be gamed. Escalation rate falls if you simply escalate less, so report
  how often escalation helped beside it.
- Report cost, latency, safety violations and human interventions next to success. Never average a
  safety violation away.

## Extending and working on the harness

- Adopt existing formats for skills, hooks, commands and server configuration. A private format
  gives up a whole ecosystem for a small gain.
- Load external tool schemas on demand. A dozen connected servers must not fill the context before
  the task is stated.
- Write down each architectural decision with its reason and the alternatives rejected, after the
  user agrees. Reverse it with a new entry, not by editing the old one. Record non-goals too, or they
  are proposed again every few sessions.
- When a decision changes, update every plan and rule derived from it. A stale rule that is read
  every session does more harm than a missing one.
- When learning from another harness, check that its repository holds the shipped runtime, not just
  docs. Copy the reasoning, not the design: a single-vendor loop does not fit many models.
- Check outside review against the current code before acting. Some of it describes what you already
  have.
- Unfinished parts fail loudly with a clear message. A stub that returns a default looks like a
  working feature.
- Test through the real entry point, against real files, processes and history. Test cancellation,
  timeouts, a crash mid-write and a leftover child process explicitly: they never show up in one
  clean run.

## Before you call a harness change done

- [ ] Each emitted call has one result after success, error, denial, cancel and crash.
- [ ] A denied or unanswered call did not execute.
- [ ] No branch on a vendor name outside its adapter.
- [ ] Skipped checks show as skipped.
- [ ] No secret in events, logs, errors or prompts.
- [ ] No child process or temporary file is left behind.
- [ ] Resume works from the log alone.
- [ ] The change is visible in the event stream, in rich and headless views alike.
