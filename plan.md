# plan.md: a chat as good as opencode's (approved 2026-12-29)

**State file.** Teerth asked for this on 2026-12-29, after watching someone else use 0.3.0:
the experience first, like opencode's full window, with better questions and live answers.
Later that day: "We are not looking for any shortcuts ... We take the long route, we take the
better route", on `main`, with our own Kvasir skills. It replaces the plan for the review
fixes, which stays in git history.

## Outcome

`varuna` opens a screen of its own. The box and the status line stay at the bottom, the
conversation scrolls above them, and the terminal is as it was after leaving. Every agent
answers live and can ask in the middle of its work. Questions take the arrow keys and Enter.

## Steps

| # | What | Where | Who |
|---|---|---|---|
| 1 | A full window: opening with the logo, conversation above, fixed box below, scrolling, resize | `cli/` | A1 |
| 2 | One panel for every question: Allow once, Always allow (shown, then confirmed), Reject with a line on what to do instead; `y`, `a`, `n` still work | `cli/` | A1 |
| 3 | Answers appear while they are written, for one agent and for each agent of a team | `cli/`, `engine/`, `swarm/` | A1, A3 |
| 4 | An agent cannot speak under another agent's name; pasted text without trailing spaces | `swarm/`, `cli/` | A3, A1 |
| 5 | Checks compare with the state before the turn, so a change is blamed only for what it broke, and run only tools that the project uses | `verify/`, `engine/` | A3 |
| 6 | `then` between two agents: the second waits and gets the whole answer of the first | `engine/mention.rs`, `swarm/` | A3 |
| 7 | The next agent gets a long answer whole; links to files work in a folder with a space | `engine/`, `swarm/` | A3 |
| 8 | "Always allow" is saved for the project, outside the repository; `/permissions` lists and removes | `permissions/`, `cli/commands.rs` | A3 |
| 9 | Claude in a team asks in the chat instead of being refused | `engine/team.rs`, `backends/agent/` | A3 |
| 10 | Codex through `codex app-server`: live text and questions, always with our own permission profile | `backends/agent/` | design done, build after 9 |
| 11 | Antigravity through `agy acp`: questions, with its own tools and loop | `backends/agent/` | design done, build after 9 |
| 12 | ChatGPT sign-in: large requests compressed; one real run, which only the owner can do | `backends/model/` | A4 |
| 13 | opencode and Varuna compared area by area | research | done |
| 14 | Models through opencode's Rust library `opencode-ai`, behind `ModelBackend`; many more providers, prices and limits from its list | `backends/model/` | A4 |
| 15 | A good start with nothing installed: ways that work now come first, help to install the others, a free way to begin, every provider of step 14 with a search | `cli/`, `auth/` | after 1 and 14 |
| 16 | The 20 gaps below | see the list | after the step they build on |

Steps 10 and 11 wait for 9 because they ask through the same consent code.

### The 20 gaps (step 16)

Details and file references for both sides: `.worktrees/notes/opencode-gaps.md`, same numbers.
Each is finished fully before the next, translated from opencode's code where that fits.

| Order | Gap | Builds on |
|---|---|---|
| a | 2 task list shown, 8 waiting out a lost network with a countdown | 1 |
| b | 1 a message during the work reaches the model at its next step | 1, 9 |
| c | 3 undo of the conversation and `/redo`, 6 better shortening and `/compact` | 7 |
| d | 5 commands in the background | 1 |
| e | 4 pictures and PDFs, with a short design first | 14 |
| f | 9 rules in subfolders, 11 the box (`!`, `/editor`, line ranges, `/btw`, all actions by name), 18 news of a new version, 19 notifications | 1 |
| g | 7 helpers in the background, 10 finding and naming chats, 12 a view of all changes | b, 1 |
| h | 13 MCP servers with a sign-in, 14 more sign-ins, each after reading that vendor's terms | 14, 15 |
| i | 15 kinder matching in edits, 16 formatting after an edit, 17 own agents and commands read fully | 5 |
| j | 20 themes and own keys | 1 |

**Found on 2026-12-29, in 0.3.0 too:** a command that the user's own Codex rules allow for good
runs outside the sandbox, so `codex exec --sandbox read-only` (plan mode, reviews) can write, also
outside the project. Seen offline with a fake model. The same happens with rules inside a project
that Codex trusts. `--ignore-rules` stops it but drops the user's "forbidden" rules as well; a
permission profile stops it and keeps them. Step 10 uses the profile and proves it with a test.

The design and the comparison are in `.worktrees/notes/`, which git ignores.

Asking first stays the default. A saved answer never beats a deny rule. A key that was already
on its way answers no question. When nobody can answer, the answer is no. Each fix starts with
a test that fails for the reported reason.

What the vendors allow was read on 2026-12-29: `agy` may be run unmodified, but its login may
not be used elsewhere. Claude's login may not be offered. Codex's own client id is not reused.

## State (2026-12-29)

On `main`: steps 1 to 10, 12 without the owner's own run, 13, 14 and 15, and the gaps 1, 2, 3, 8, 9, 11, 18 and 19. Of gap 4,
pictures and PDFs with `run --file` and from the project. Not there yet: step 11, the gaps 5 and 6, the rest of 4, and 7, 10,
12 to 17 and 20.

## Done means

- The whole test suite, `cargo clippy` and `cargo fmt` pass on Linux, on the joined code.
- The new screen was driven in a real terminal: start, chat, question, scroll, resize, leave.
- The tests that showed the faults of that session pass.
- Two checkers who built none of it, Yama and Shani, find nothing that must be fixed.
- Pushing, Windows and Mac runs, publishing, and runs with real accounts are the owner's to start.

## Not in this plan

opencode's web page, desktop and phone programs, its plugins inside the program, its free models, and
its habit of allowing everything without asking. Tabs and a side panel wait until the new screen was tried.
