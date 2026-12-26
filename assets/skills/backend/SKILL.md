---
name: backend
description: How to plan, build, verify and ship backend work - APIs, SQL and migrations, background jobs, syncs and backfills, third-party integrations, email sending, webhooks, LLM features, browser automation, logging, tests and deployment. Use for any server-side feature, bug fix, data change, integration, scheduled job or release, and for reviewing one.
---

# Backend work

## The rules that matter most

1. **Plan before the first edit**, in writing, with a checklist.
2. **Ask before anything hard to undo or visible to others.** One yes covers one step.
3. **Evidence before "done".** Read back what you wrote; confirm what you deployed; say what you did
   not check.
4. **"Could not check" is not "none".** Return, log and show them as different things.
5. **A timeout is not a failure.** The other side may have done the work. Check before repeating.
6. **Save what you paid for or fetched before asking for more.**
7. **Always test the second run**: the same job again, after a crash, and after the source changed.
8. **Find the root cause.** Name the function and the reason before changing anything.
9. **Log every outcome, never personal data or secrets.**
10. **Reuse what exists.** Copied rules drift and miss later fixes.

## How to run the work

**Plan**
- Investigate read-only first: logs, live rows, real definitions. Rank the likely causes and test them.
- Write the goal, evidence, files to touch, what you will **not** touch, risks, how to undo, then
  small steps as unticked boxes. Quote the request, and say how you read anything unclear.
- Ask one short question when a request can be read two ways. A question says what the thing is, the
  problem, the options and your recommendation.
- Check past decisions before asking or building. Do not reopen a settled one.
- Match the process to the job: an urgent fix or a log line needs a short plan, not a full spec.
- When the plan changes, update it first, with the reason. Do not rewrite its history.

**Get a separate yes for each of these**
- commit, push or merge (unless the project has standing permission), and any deploy
- applying a migration, or any live data write, delete or backfill
- changing production settings, credentials or permissions
- a paid run: give the number of calls, cost and time first; the approved limit is the limit spent
- any real message, form submission or write to an outside system
- a new dependency, a large refactor, or a change outside the request

"Written, not applied" is a normal finished state. If a permission check refuses, hand the step over;
do not look for another way round.

**Build**
- Make the smallest complete change. List unrelated problems separately; do not fix them silently.
- For bugs and rules, write the test first, see it fail for the right reason, then fix. An import
  error is not a real failing test: add a stub so the assertion fails.
- Use a branch or worktree of your own. Stage files by name. Never discard, overwrite or commit
  someone else's uncommitted work; restoring a file from version control also wipes theirs.
- Put values the business may change (limits, wording, thresholds, schedules) in settings that record
  who changed them and when. Keep secrets, URLs and switches in the environment.
- Never invent a business value, field name or price. Read it from the source or ask.

**Using other agents**
- Use few, with a fixed cap, separate files and one task each. Queue the rest.
- Put every rule the worker needs in the brief: exact files, test command, import style, a real
  redacted sample of any data it must parse, a private scratch folder, and what "done" means.
  Workers skip documents they are only told to read.
- Check names, types and URLs in the brief against the code first: a wrong brief gets built.
- Review the result and rerun the tests yourself. Do not repeat a worker's count.

**Tick and report**
- Tick a box only when it is finished and checked. Code that was never run stays unticked.
- Report in short, plain English: what changed, how it was checked, what failed, was skipped or not
  done, and what is needed next. Give passed, failed **and skipped** counts.
- State decisions you made without asking, so they can be overruled. Mark guesses as guesses.
- Report what a paid run cost against the results saved, including waste.
- Update the changelog and docs in the same task. Take times from the clock, not from memory.
- After a mistake, record the root cause and the habit that prevents it. Check that list at the start
  of the next task.
- Keep checks proportionate: no repeated full test runs, extra reviews or exports nobody asked for.
- Clean up afterwards: test data, temporary services, diagnostic files, local servers.

## Writes to outside systems

- Put each write path behind its own switch, default off. Off means a logged dry run, not silence.
- Large writes go: dry run with counts, approval, small pilot, read back, the rest, read back all.
- Export the old values first and write the undo before the change. Keep a list of failed rows and
  resend only those.
- Read the live record just before writing, compare it with what you expected, and refuse if it moved.
  Local copies are stale.
- Read back the exact thing you needed. A success code can hide a skipped item. Allow for a short
  delay before calling it missing.
- Fill blanks only. Never overwrite a value a person entered, and never change an existing record as a
  side effect of creating another.
- Read the live schema and allowed values. Saved descriptions go stale.
- Look for automations that fire on save before a bulk update; they can multiply load or loop.
- Match records by id. A name, email or phone number can belong to two people; if several match, ask.
- Treat documented response shapes as unproven until one small read-only live call confirms them.
- Never fall back to a shared login for an action done in a person's name. Handle a dead token at the
  moment of the call with "reconnect your account".
- Never write into another project's tables.

## Sending messages

- Claim each item under a database lock before sending. After a crash mid-send, mark it "unknown,
  check first" and never resend it automatically.
- Mark it sent when the provider confirms, not when it is queued. If only the bookkeeping fails after
  a send, repair the record; never repeat or undo the send.
- Check duplicates, opt-outs, limits, permissions and attachments again at send time, on every send
  path, with one shared function. Things change between approval and sending.
- If an opt-out, identity or duplicate check cannot be read, do not send.
- Refuse when an attachment is missing, a placeholder is unfilled or the send mode is unknown.
- Store the mode (test or live) and test address with the item when it is approved, so switching to
  live cannot release queued tests to real people.
- Lock approved content on the server. An edit sends it back for review.
- Test the exact text the provider receives; double escaping shows up only there.
- Keep wording short, true for that reader, and not obviously machine-written.

## Retries, timeouts and limits

- Never retry a refused login automatically: it locks accounts. Remember it, alert once, stop the
  queue that depends on it.
- Retry only what is safe to repeat. For anything else use an idempotency key, or check first. The
  same key with different content is an error, not a replay.
- Give every outside call a timeout, limited concurrency and one shared client per service. Long jobs
  must survive one dropped connection.
- Respect the wait the server asks for. On a daily quota, stop: short retries burn what is left.
- Separate refusals: "already done" closes the item, "missing input" returns it for fixing, "could
  not reach" retries.
- Stop a batch after several failures in a row. Give every batch a stop flag that is read before each
  item and survives a restart.

## Background jobs

- Claim work with a row in the database, a heartbeat and a stale-claim rule. A host that dies leaves
  "running" behind and blocks the next run.
- Allow one active run, enforced by a unique index or lock, not a check in the app. A second click
  returns the running job.
- Mark the job failed on any exception after claiming. Catch and log errors per loop pass, or one bad
  item silently ends the scheduler.
- Re-queue a crashed job only if it provably stopped before the irreversible step.
- Save each unit as it finishes, so a deploy resumes instead of restarting. Keep nothing in process
  memory that must outlive a deploy.
- Run schedulers and senders only where a role is set explicitly. A laptop on shared data will
  otherwise take production's work.
- Shut down in order: stop claiming, finish running work with its heartbeat, then stop logging. Make
  the host's grace period longer than that.
- A scheduled job has its own environment. Trigger one real run there before trusting it.
- Schedule in the business's time zone and test daylight-saving changes.
- Return at once from requests that start long work; show progress and stop double clicks.

## Syncs and backfills

- Decide what a second run does to a row that is now changed, blocked or gone. Loads that only add and
  update leave it active for ever.
- An empty or failed read of a source never empties your copy.
- One bad row is skipped, counted and logged; it does not stop the sync.
- A backfill never moves the live cursor, and widening a sync does not bring in history: plan the
  back-read.
- After a missed run, the next one must cover the gap.
- Say what a new rule does to items already stored, listed or exported, not just to the next build.
- Dry-run a ranking or cleanup rule on live data and look at counts per group before storing it.

## Database and migrations

- State the order. Usually the migration goes first; otherwise the code must work without it. Old
  code, new code and open browser tabs all run at once for a while.
- Before applying: list what is pending, stop if any is not yours, show the SQL and the undo. After:
  read back columns, constraints and grants.
- Compare a live function with the repository before replacing it, and keep the live copy as the undo.
- New tables get row-level security and only the grants the service needs, including delete if a
  rerun deletes.
- On large live tables: nullable columns, a short lock timeout, indexes built concurrently, small
  batches.
- Delete by listed ids after checking cascades, never by a broad filter.
- Put "only one of these" in a unique constraint. Read, compute, write needs a lock and a fresh read
  inside it.
- Compare times on one clock: database times in the database, app times in the app.
- Treat every value read as possibly empty unless the column forbids it. Strip NUL characters.
- Escape `%`, `_` and `\` in user search text.
- Give model- or user-written SQL a read-only role, a timeout and a row limit. The grant is the
  protection; a query filter is only a second layer.

## Speed

- Measure each step first. The usual causes are reads run one after another, a query per row, and a
  missing index.
- Filter, sort and page in the database, return only needed columns, and index what you query in the
  same migration.
- Data APIs may cap rows without an error. Page until a short page, with a unique order. Counts and
  "all" actions cover the whole set.
- Do not search inside raw JSON on large tables. Use typed, indexed columns or a side table.
- Batch reads and writes, and skip unchanged rows. Hold no transaction open during slow work.
- Watch the connection pool: parallel reads times users can empty it while the server is idle.
  Bound the wait, reuse connections, and check for session locks or settings before changing the
  pooling mode.
- Give every cache a size and age limit and a key with everything that changes the answer. Serve the
  old copy while refreshing. Never cache failures as answers, and never decide a send from a cache.
- Store computed results; a page never waits on a model or a slow upstream.
- Prove a faster version returns the same results on live data.

## Paid and LLM calls

- Order: free count, one small wave, check rows and cost, then the rest under a hard cap. Save each
  wave before the next and stop if a save fails. Check the balance before and after.
- Never pay twice: reuse saved answers, remember "not found" for a set time, share one request for
  the same key. After a timeout, check whether you were charged.
- Do not start a paid call because someone opened a page. Use separate keys for production and batch
  work, so one cannot use up the other's limit.
- Use code for facts, numbers and dates, and a model for meaning. Do not use pattern matching to
  understand free text.
- Pick the cheapest model that passes a fixed set of real questions with known answers. Read the
  answers yourself; tune on one set and score on another.
- Token limits copied from another model can cut off answers: a reasoning model spends them thinking.
  Treat an empty reply as an error, log why, retry once. Fix every call path, not just one.
- Check output against the facts and rules in code before saving. A rule in the prompt gets broken.
- Missing evidence means "unsure, needs a person". Hand-check a sample before a classifier may block
  or change anything.
- Never let a model answer a consent question or write a personal declaration for someone.
- A changed prompt means old saved answers are stale. Regeneration skips anything a person edited.
- Log model, tokens, cost, time and outcome per call. Never the prompt or the document.

## Browser automation and logins

- Prefer an official API. Use a browser when there is none and access is allowed.
- One saved login means one live browser, held by a lease shared across servers.
- "Signed in" is not "working": test with a request whose answer you know.
- Submit once, after checking for an earlier submission. Only the site's own confirmation counts as
  success; "clicked, no error" is unknown.
- Never submit with a missing file or a guessed answer. Ask the person for only what is missing, early.
- Opening a form may create a record. While exploring, stop before any step that saves.
- Hand captchas and bot checks to a person. Stop for the day rather than risk the account.
- Match the exact visible element, and refuse when the count is not what you expected.
- After two failed patches, stop guessing. Trace one run, read it, then fix the cause.

## Access, privacy and secrets

- Enforce every permission on the server. Hiding a button protects nothing, and old tabs still have it.
- Keep each rule in one function used by the API, workers and pages. Lists and actions use the same
  eligibility check.
- Fail closed for access, identity and sends. An empty allowlist means nobody. A fail-open choice is
  stated, agreed and logged.
- A development login is off by default and refuses to start anywhere but locally.
- Take the acting user from the session, never from the request body. Look the target up again.
- Webhooks: verify the secret, answer with an error when you could not save so the sender retries,
  and ignore repeats.
- Keep personal data and keys out of URLs, logs, error text, fixtures and commits. HTTP libraries log
  full URLs. Scan staged changes for real names and secrets.
- Block formulas in exported spreadsheets without breaking real values such as "+" phone numbers.

## Logging

- Log start, each meaningful step and the end result of every job, retry, sync and outside call,
  success included. Someone must be able to answer "which ones, how many, why" from the logs alone.
- One searchable line per event: ids, counts, seconds, stage and a reason code. Log every refusal,
  skip and swallowed error, with the provider's error code.
- Log whether the irreversible step happened.
- Store results people need later in a table. Logs and memory do not last.
- Logging code must never be able to break the work.
- Tell the user why nothing happened, in plain words, where they are looking.

## Tests

- Test behaviour through the real entry point. Put business rules in pure functions and test them
  hard. Fake only outside systems, and never call them from a unit test.
- Build fakes from real redacted payloads, including empty and repeated values. Use the real config
  object, or a missing setting passes review.
- A skipped database test is not a pass, and a fake does not prove SQL. Run new queries once against
  a real database before release.
- Compare failures with a clean main branch before calling them old.
- Test the exact case the change is about, limits "per group" with one group that fills them, and
  page sizes at the boundary.
- Control time in tests. Never build ordered output from an unordered set.
- Run the type check and full build as well; the test runner may not check types.
- Prove a guard works by planting the fault it should catch.

## Deploying

- A push is not a deploy. Check the deployed version, health, a log line from the new path, and the
  error list. Check the service real users reach, not its twin.
- Check that no important job is running first; a deploy cuts it off.
- Release writes and risky features behind a switch, off by default, and turn on one at a time.
- Change settings one key at a time, on every service that needs them. Read back names, never
  values, and confirm the running process picked them up.
- When you move a service, move its scheduled jobs, settings and permissions too.
- The release note says what could break, the order of steps and how to undo them.
- "Built" is not "running": check that the code is called, the switch is on, and temporary test
  limits are back to normal.
- When an outside system is down, offer another route, tell the user, and let them choose.
