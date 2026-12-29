<p align="center"><img src="assets/varuna.png" width="720" alt="The chat: a small blue water god with a crown, a message, two questions about permission, and the box to type in"></p>

# Varuna

One harness for every coding agent and model.

Varuna runs your task with a model you have a key for, a local model, or a
coding agent you already use (Claude Code, Codex, Antigravity). It checks the
result itself, can undo it, and can put several agents on one goal at once.

**Status: early, usable.** One Rust binary, tested on Linux. On macOS and
Windows only automatic tests have run. On Windows it needs
[Git for Windows](https://git-scm.com), whose bash runs the commands.

## Install

```bash
npm install -g varuna-harness   # or: bun add -g, pnpm add -g
varuna doctor                   # what is installed, signed in and ready
```

From the source, with Rust 1.91 or newer: `cargo install --path . --root ~/.local`.

When a newer version is out, the chat says so and names the command for it. It never
installs one by itself. For that, a Varuna that a package manager installed asks npm at
most once a day, with only the name of the package in the request. `update_check = false`
in your settings turns this off, and so does `CI` in the environment.

Then start `varuna` in a project. If nothing on your computer can work yet, it
lists the ways to begin, and what works right now stands first: your ChatGPT
account, a free model, a key of one of 22 providers, or a model on this
computer. For `claude`, `codex`, `agy` and Ollama it shows the maker's own
install command, runs it only after your yes, and goes on to the sign-in.
[Accounts](#accounts) says what the free ways do with your text.

## Use

```bash
cd your-project
varuna                     # the chat
varuna run "fix the failing test in src/parser.rs"
varuna run "@claude:opus fix the parser bug @codex write tests for the lexer"
varuna run "why is the button cut off?" --file shot.png
varuna swarm "add CSV export with tests and docs"
varuna review              # a different vendor's agent reviews your changes
varuna undo                # take the last message back, with what it did to the files
```

| You want to | Command |
|---|---|
| choose who does the work | `--model claude`, `--model codex:low`, `--model deepseek/deepseek-v4-pro`, `--model ollama/<name>` |
| choose how hard it thinks | `--effort high`, or at the end of the name: `claude:opus:high` |
| trust a folder without the chat | `varuna trust` |
| look without touching | `--mode plan` |
| stop being asked about each edit | `--mode accept-edits` (commands still ask, and so do files that start programs, such as hooks. An agent that cannot ask runs commands without, and a line says so when it starts) |
| continue yesterday's session | `varuna --continue`, or `varuna --resume <id>` for another one. A chat that came with a cloned project is only opened by its id |
| continue a swarm that stopped | `varuna swarm --resume`, or `varuna swarm --resume <id>` for another one. One that came with a cloned project is only opened by its id |
| use it from a script | `--output-format json`: one event per line, the last one always a `result`, exit code 0 only when done and no check fails, except what failed before. `refused` counts the steps that were not allowed. `cost_usd` is `null` when the price of a model is not known, and `cost_usd_at_least` then says what the rest came to |
| see what a delegated agent did | `varuna trace` |
| use it from an editor | `varuna acp` (Agent Client Protocol) |
| let another agent use its tools | `varuna mcp serve` (`--write` to let it edit; only your own config can allow something there) |
| measure models on your own tasks | `varuna eval suite.toml` |

Settings live in `varuna.toml` (shared), `varuna.local.toml` (yours) and your
user config folder. `varuna config` shows each value and where it came from. A
turn stops after 5 dollars of metered cost, helper models included; change
`max_turn_usd` to allow more. Agents on a subscription and models without a known
price do not count, and Varuna says so once for such a model. Without a network, or
when a provider is busy, Varuna waits and goes on by itself: an hour at most for one
answer, or ten minutes when nobody watches. `max_wait_secs` changes that, and Esc
stops it.

Tell the model how you work in `AGENTS.md` (or `CLAUDE.md`, or `VARUNA.md`; the last
of these three wins over the others in its folder). Varuna reads the one in your user
config folder, or else that of Claude Code, then those from the top of the repository
(without one, from your home folder) down to the folder you are in. One that lies
deeper comes with the first file that is read next to it. When you change one, the
model is told with its next step, and so are you. More can be listed in the settings:

```toml
instructions = ["CONTRIBUTING.md", "docs/rules/*.md", "~/my-rules.md", "https://example.com/rules.md"]
```

They are advice for the model and allow nothing. A project that you do not trust can
list none, a link that leads out of the project is left out, and an address gets five
seconds when the chat opens.

## The chat

The chat has the whole window. Your box stays at the bottom, and answers appear
above it while they are written, also those of several agents at once. What was
in your terminal before is there again when you leave.

The top edge of the box says who answers, in which folder and branch, how full
the conversation is (for Claude and for models with a key) and what it costs.
The bottom edge says how much it asks first, and the colour of the box says the
same.

Whether you trust the folder is asked once, when it matters: before an agent
works there, when the folder brings settings, hooks or servers of its own, or
when an answer of yours is to be kept for later chats. Until you say yes, none
of them is used and nothing is kept. If these files change later, or a script of
the project that they start by name, you are asked again. What such a script
loads itself is not looked at.

| Key | What it does |
|---|---|
| `/` | lists the commands; keep typing to find a skill |
| `@` | names an agent, a model, a file or a folder. A model gets the file with your message, of `@src/main.rs#20-45` only those lines |
| `!` | in an empty box: runs a command of yours, such as `!git status`, and shows it to the model with your next message |
| Enter | sends. While a model or Codex works, it reads the message at its next step; an agent that takes none gets it when it is done. In an empty box: sends the first message that waits at the next step |
| Ctrl-X, then Enter | while something runs: the message is sent when that is done |
| Ctrl-X, then E | opens `$VISUAL` or `$EDITOR` with what is in the box, like `/editor` |
| Up | in an empty box: takes back a waiting message, or an earlier one |
| Esc | stops (twice when several agents work) |
| Ctrl-P | finds everything that can be done here by its name |
| Shift-Tab | asks first, edits freely, or plan only |
| Ctrl-O | shows thinking and whole outputs |
| Ctrl-T | opens and folds the list of tasks, when the model keeps one |
| Page Up, Page Down, the wheel | go back and forth in the conversation |
| End | in an empty box: back down to the newest line |
| Down | in an empty box, when several agents work: opens one of them. Left and Right go to the others |
| Alt-Enter | starts a new line |
| Ctrl-D | leaves, and prints how to come back |

Drag with the mouse to copy: the text is on the clipboard when you let go. Hold
Shift while you drag to select as your terminal does it. A click opens an agent
or folds the list of tasks.

A command that takes longer than two minutes goes on in the background, and so
does a server that the model starts for you. The bar at the bottom says how many
there are; `/background` shows what each one says and can end it. When one ends,
the model reads how and goes on by itself, within what your last message may
cost. After Esc it waits for you instead. All of them end with the chat, even if
Varuna is killed. Only what you may be using by then stays, such as a browser
that a command opened, a tmux session or a program that works outside the
project, and Varuna names it when you leave. (On a Mac a program that has cut
itself loose from its command is not found, and on Windows a window that a
command opened closes with it.) `varuna run` waits for a command that only took
too long, and ends a server when the work is done.

When you are in another window, a message on your desktop says that the work is
done, has stopped, or needs an answer. It never says what is in the chat. The
terminal shows it, so it must be one that can: kitty, foot, Ghostty, WezTerm,
Warp, iTerm2, Konsole, Windows Terminal and some others. In tmux it needs
`set -g focus-events on` and `set -g allow-passthrough all`. The terminal's bell
rings everywhere when something is asked, and after more than 20 seconds of work.

`/undo` takes your last message back: the conversation and the files are as they
were before it, and your words are in the box again, to change and send. It also
works while something still runs, and after a restart. `/redo` cancels it, step by
step, until you send something new. What you wrote in the middle of the work goes
back alone, with what followed it, and the next `/undo` takes the message before
it. `/back` lists all your messages, to go back to an earlier one, with its files
or only in the conversation. What you or another program changed afterwards is
never overwritten: such a file stays as it is, and Varuna names it. During the
work it is different: nobody can tell a file that you changed or made from one
that a command did, so `/undo` puts that back too, and removes the new ones.
Varuna names them when the work ends, before you undo anything, and `/redo`
brings them back. If you and the agent change the same file during the work,
undo takes both changes back, and Varuna cannot warn you of that. Files that git
ignores go back too when Varuna's own tools changed them, or an agent that says
which files it edits. What a command changed in them stays, and so do files that
may hold secrets, because Varuna keeps no copy of those, and new files over 2 MB.
It names them when the work ends, as "not covered by undo", and again when you
undo. What the work cost stays counted. Outside the chat, `varuna undo` and `varuna redo` do the
same for the last one here.

A model can look at pictures and PDFs in the project: say "look at shot.png". It
gets PNG, JPEG, GIF (the first image) and WebP files, and what an MCP server
returns, such as a screenshot of a page. Your own can be anywhere on the computer:
drop them on the chat, paste a path, write `@shot.png`, or use `varuna run --file`.
A picture that you copied, such as a screenshot, is pasted with ctrl-v, or with alt-v
where the terminal keeps ctrl-v for itself. On Linux this needs `wl-clipboard` or
`xclip`.
In the box each becomes a label such as `[Image 1]`, with its name and size below.
Only files whose label is still there go along when you press enter, and a click on
that line in the chat opens our copy. An editor can send them as well, and shows
those of the chat.

Of a picture, Varuna sends a copy that it wrote anew, at most 2000 pixels a side
and without the place where a photo was taken. A PDF goes as it is, up to 19 MB, so
what it says about its author stays in it. The copies stay in `.varuna/blobs`;
`varuna doctor` says how much room they take. When a model takes no pictures or no
PDFs, a message with one stops before anything is sent. One that a model opens
itself is left out, and you hear it. Claude Code and Codex get your pictures as they
are. For your PDFs, and for everything with the other agents, they are told where our
copy is and open it themselves.

`/compact` shortens what the model has to read: a summary takes the place of the
older part, and the newest part, about 15,000 tokens, stays word for word. You can
say what it must not lose: `/compact keep the names of the endpoints`. The same
happens by itself before the model's window is full. Your own messages, what you
refused, the plan, the task list and the names of the files are not left to the
summary, they come from the chat as it was. `/undo` past it brings the whole
conversation back. With a large window the summary is written beside the work, so
that you do not wait for it. A line then says that it is ready and what it cost,
and `/cost` names that part. It is not begun when what is left of `max_turn_usd`
would not pay for it, and it stops when you stop the work or leave. An agent such
as Claude Code or Codex keeps the chat on its own side and shortens it itself.

`/model` lists what you can use, with the effort of each on the left and right
arrows; the choice is remembered. `/effort` changes only the effort, and
`/login` opens the list of all ways in. With several Claude accounts on one
computer (`~/.claude`, `~/.claude-work`, ...) it also lists them, and the choice
is remembered. When a sign-in has run out, the list opens by itself and your
message is sent again afterwards.

In a folder that you trust, what the model writes is formatted as your project
does it. Varuna knows the usual formatters, such as `rustfmt`, `gofmt`, `prettier`,
`biome`, `ruff`, `black`, `clang-format` and `shfmt`. It uses the one that your
project names, for example in `package.json`, or that belongs to the language. A
file that was not formatted before stays as it is around the change. In
the settings, `after_edit = false` under `[format]` switches this off. A command
of your own works too, on the file itself:

```toml
[format.programs.deno]
command = ["deno", "fmt", "$FILE"]
extensions = [".md"]
```

What you will see that other harnesses do not show:

- **Checks after every edit**, by name and result. A check that could not run
  says so, and is never counted as passed. "Failed before this change too" means
  that the check was failing before this chat changed anything, or that your own
  edit brought it, so nobody is blamed for it. What the chat broke stays its own
  until it was repaired once, also after Esc, an error or `--resume`. Say "repair
  them" and an agent works on the old ones; from then on they count as its own.
  A failure is the same one when it is on the same line of code, wherever that
  line is now. When nobody can tell whose it is, that is what you read, and
  `varuna run` ends with an error code. On Windows that is so for every check that
  could write files, such as your tests: nothing there keeps it out of your project
  while it runs on the earlier files. The model is asked once to look at the
  failure, and no stronger model is called for it.
- **`↑ stronger model`**, only after the checks kept failing, with the reason.
- **Questions in place**, one for each real change, also when Claude leads or
  works beside others. Choose with the arrows and press Enter, or click: allow it
  once, always allow it, or reject it and say what to do instead. "Always" first
  shows exactly what would run without asking from now on in this project. In a
  folder that you have not trusted, it holds until the chat ends, or for good if
  you say there that you trust the folder. A question takes no answer before you
  had time to see it, so a half-written message, or the click that brought the
  window to the front, cannot approve anything.
- **`/permissions`** lists what you always allow, and removes it. That is kept
  outside the project and never beats a rule that denies or asks.
- **`/review`**, by an agent of a different vendor than the one who wrote it.

## Several agents in one chat

Name them in the message. Each gets the text after its name, and all of them
work at the same time:

```
@claude:opus fix the login bug @codex write tests for the cart @agy explain the build
@claude @codex is this migration safe?
```

With `then` before a name, that agent waits for the ones before it and gets
their whole answers: `@claude explain the build, then @agy draw it as a page`.

A name is `claude`, `codex` or `agy`, one of them with a model
(`claude:haiku`), or `provider/model` for a model you have a key for. Each
works in its own copy of your files as they are now, uncommitted work
included. What they change is then put into your files and checked once.
`/undo` takes all of that back, and leaves what you changed yourself meanwhile.
If two changes collide, only the first gets into your files. The other one stays
on a branch, and Varuna says which branch and which files. The same happens to
everything if your files changed meanwhile and the result no longer fits.

One question before they start says who starts and what a yes covers. Edits in
the copies need no more questions. Commands other than ordinary builds and tests
still do, one by one: `npm run build` and `make test` are ordinary, `npm run
publish` and a bare `make` are not. An agent that cannot ask runs them without,
and the question says so, or a line where no question comes.

Name just one, and it does that message in your own files, with the mode you see
on the screen, like the agent of a chat; the next message goes to whoever had
the chat before. One that cannot ask works in a copy instead.

You can also just ask: "have codex and gemini each review this". Claude, Codex
and API models that lead a chat can start other agents themselves. Agents
started this way cannot start more.

All of this also works in a folder that is no git repository. What does not get
into your files is then kept in a folder, which Varuna names, not on a branch.

Pressing Esc twice stops them all. What had finished by then stays on a branch,
not in your files.

`varuna swarm` is for one big goal: it splits the goal, shows you the plan, and
leaves the result on a branch. It starts from your last commit. It names files
that an agent made and git does not record, such as ignored ones, and keeps
them under `.varuna/worktrees/`. Remove such a copy with `git worktree remove
--force <path>`.

Agents started from the chat get a copy without credentials and without changed
files over 2 MB; in a folder without git, without any file over 2 MB. Varuna names
what it left out.

## Skills

Your installed Claude, Codex and agent skills are found automatically, and
six are built in. `frontend`, `backend` and `code-review` each merge the
separate skills and lessons this project grew out of. `harness-lessons` holds
what building Varuna taught, `yama` is for tests and `shani` for security.
`varuna skills` lists them all; `/<skill> <task>` runs one.

The six built-in ones also start by themselves. When a message mentions a page,
an API, a bug, a test, a password or an agent, the skill that fits goes along,
once per chat, and a grey line says so: `claude uses frontend, yama`. A model
with a key sees the list and picks for itself.

## What it refuses

Rules go in the config. The `ask` and `deny` rules of every config file add up. For
`allow`, the last file counts:

```toml
[permissions]
allow = ["bash(cargo test*)"]
ask = ["bash(git push*)"]
deny = ["read(private/**)", "edit(migrations/**)"]
```

After an ordinary build, test, `git add`, `git commit` or a `gh` command that only
looks, the star stands for the usual options. An option that names a program or
another project, such as `cargo test --config`, is still a question, and "always"
then keeps exactly that command. `bash(cargo *)` covers everything.

Files that hold credentials (`.env`, `*.pem`, `*.key`, `.npmrc`, `.ssh` and
others) are refused in every mode. Programs that Varuna starts do not see
variables whose names look like a secret. `VARUNA_PASS_ENV=NPM_TOKEN,OTHER`
passes the ones you name. The keys of Anthropic, OpenAI, Gemini, DeepSeek and
OpenRouter never pass, because an agent could then bill the key instead of using
your plan. The first command that fails in a session says which ones it did not
get. An address with a password inside, such as `DATABASE_URL` or `HTTPS_PROXY`,
does reach them, because tests and the network need it.

Naming such a file in another way does not help: for `cat .en?`, a search through
its folder or `git show HEAD:.env`, Varuna refuses or asks you first. It also asks
when it cannot tell which files a git command prints, as with `git archive`, and
before `git add .` records such a file because `.gitignore` does not name it.

An agent you deny with `deny = ["agent(codex)"]` also reviews nothing and gets no
part of a swarm. `allow = ["agent(claude)"]` lets Claude start in a team without
the question before it. It does not change how Claude works alone in a chat: there
it asks before each change, unless you let it edit freely.

With `require_plan = true` nothing is changed until you approve a plan with
`/plan` in the chat. `varuna run --resume` goes on in that session. `varuna mcp
serve --write` writes nothing while it is on.

Claude is given your deny rules. Codex is given those about files; it does not ask
before every command, and a rule about commands only counts when it does ask.
Antigravity cannot be given any. Varuna names the rules an agent may not follow. If
an agent changes a file that a rule protects, Varuna puts it back and keeps the
agent's version for you.

Codex runs its commands in a sandbox, and Varuna tells it what they may see: your
project, the programs of the system and the usual folders of build tools, such as
`~/.cargo/bin`, `~/.rustup`, `~/.nvm/versions` or `~/go`. For a command everything
else does not exist, so neither do your other projects, `~/.ssh` or the files where
those tools keep a login. Good to know:

- Tool folders are only read. Codex is told to give a tool that has to write to its
  cache one in a temporary folder.
- For a folder that is not on the list Codex can ask you, and the question names it.
  After a yes its commands can use that folder until Codex has answered, without the
  files that hold secrets or that your rules close. While it plans, it can ask for
  folders to read in and for nothing else.
- "Always" for a folder counts in this project only. Your home folder, all above it and
  the whole computer are asked for every time.
- Some folders are refused without a question, and Varuna shows why: one whose files
  with secrets cannot be kept closed or that is too large to look through, one that
  Codex asks for through a link, and one to write in that lies inside or around a folder
  where it can write already. A link or such a folder could lead somewhere else after
  your yes. On Linux that also goes for a folder in which your account cannot write,
  because Codex could run no command after that.
- The whole computer is only opened to be read on Linux, and then files with secrets
  are open too. The question says so.
- Settings outside the project, such as `~/.gitconfig` and `~/.cargo/config.toml`,
  are not seen either. A private package registry named there needs your yes.
- A `git push` that needs a key from `~/.ssh` only works with an ssh agent.
- In a git worktree Git's shared folder is open too, and in a part of a repository
  the whole repository, without the files that hold credentials.
- None of these paths and none of your deny rules go to OpenAI. Codex does send where
  its skills are, which is a path in your home folder, and it keeps the list in its
  own session files on your computer. A Codex version that cannot keep the list to
  itself ends before it sends anything, and Varuna shows why.
- Other users of the same computer can see the list, with the names that your rules
  close, while Codex runs a command: Codex passes it to its sandbox on the command line.
- If the sandbox cannot run anything on your computer, Varuna says so at the start.

This is measured on Linux with Codex 0.170 to 0.180. Versions up to 0.160 refuse every
command in a project with a `.env` in a subfolder. On macOS it is not measured. On
Windows it is not measured either; from its source, the usual sandbox of Codex there
refuses every command under such limits, and each one then needs your yes.

On Linux you may see empty folders named `.git`, `.agents`, `.aws` and `.codex` in
your project while Codex runs a command. Its sandbox makes them so that no command
can. They go when the command ends, and Varuna removes them if Codex was stopped
in the middle. If Varuna itself was killed, they go the next time you start it.

In a folder you have not trusted, `varuna verify` only checks syntax, because the
other checks are the project's own programs.

Git starts programs that a repository names in its own `.git/config` or hooks,
even for `git status`. A clone never brings any, but an unpacked or copied folder
can. Varuna names the setting and asks before such a command, once in every chat.
If the setting is yours, as with `git-crypt`, move it to your own `~/.gitconfig`,
and the question is gone.

What Varuna keeps in `.varuna/` is written for you alone, and never through a
link: one that came with a project could lead to your own files. If you moved the
folder and left a link, put the folder itself back.

## What it does not protect you from

Permissions stop mistakes, not attacks: there is no sandbox yet. A trusted
project's agents and hooks run as you, and its settings can say what runs
without asking and where your API keys are sent. Read what you trust.

## The question

> How much of the gap between a cheap coding model and an expensive one is
> closable by deterministic infrastructure, by which mechanism, and at what
> cost?

Not a parity claim. The deliverable is a curve — cheap raw, cheap in
Varuna, mid raw, mid in Varuna, strong raw — plus an ablation table
attributing the movement to specific mechanisms. Every outcome is
informative, including the one where scaffolding turns out to help less
than hoped.

Scaffolding fixes **execution** failures — a wrong import, a broken edit, a
missed test, a repeated mistake. It does not fix **judgment** failures:
choosing the wrong abstraction, misreading intent, taking an approach that
works and shouldn't have been taken. Architectural disagreement goes to the
human, not to a stronger model.

## Design

Full architecture: [`varuna-build-plan.html`](varuna-build-plan.html)
— 25 sections, the source of truth for scope. Alongside it, three
append-only logs: [`specifications.md`](specifications.md) (what each piece
must do), [`decisions.md`](decisions.md) (architectural calls, with the
alternatives that were rejected and why), and [`memory.md`](memory.md)
(task history).

Start reading at `src/engine/mod.rs` (the loop); every module says what it is
for on its first line.

## Accounts

`varuna login`, or `/login` in the chat, leads to all of these:

| Account | How it is used |
|---|---|
| Claude | through `claude`, which does its own sign-in. Anthropic does not allow other programs to offer it |
| OpenAI | through `codex`, or directly with the ChatGPT sign-in that OpenAI offers to open-source and local apps |
| Antigravity | through `agy`, which does its own sign-in |
| API key | 22 providers, such as Anthropic, OpenAI, Gemini, DeepSeek and OpenRouter, billed by the token. Type to search, also by a model's name: `kimi`, `glm`, `grok`. The list says where each key comes from |
| None | Ollama, with a model on this computer |

Two ways cost nothing and send your text to others, and Varuna says so before
you begin:

- **OpenRouter's free models**, after a sign-in in the browser: 50 requests a
  day. The companies that run them may keep what you send and train on it.
- **Gemini's free quota**, with a key from Google AI Studio. Google uses what you
  send to improve its products, and people may read it. It is for work, not for
  private fun, and not for the EEA, Switzerland and the UK.

Do not use either for private code. A model on your own computer sends nothing
away.

Varuna never takes the login of a vendor's program or poses as it.

If `OPENAI_API_KEY` is set, it is used before the ChatGPT login and costs money
per token. To use the plan first, put this in `varuna.toml`:

```toml
[providers.openai]
credential = "chatgpt"
```

If that login stops working, Varuna goes on with the API key and tells you once,
with the reason.

This is for personal use with your own accounts: not resale, not serving other
people. Each provider's terms still apply to what you run through it.

## Web search

`fetch` reads one public page and needs no setup. `web_search` needs a search
service, and Varuna does not pick one for you: it asks a
[SearXNG](https://docs.searxng.org) instance that you run. Put its address in
your own Varuna config:

```toml
[research]
searxng = "http://localhost:8080"
```

- The instance may be on this machine or your network. No other local address is
  reachable through `fetch` or `web_search`.
- SearXNG answers 403 until its JSON output is on: add `json` to `search.formats`
  in its `settings.yml` and restart it.
- The address counts only from your own config or from a project you trust.
- Without it, `web_search` says that search is not set up. It never scrapes a
  search engine's page.

To start an instance, follow SearXNG's own installation guide; its container
image is the shortest way. Varuna has only been tested against a stand-in for
SearXNG so far, not a real instance.

## Development

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

### Building on Windows

Rust alone is not enough there. You also need:

- **Visual Studio 2022 Build Tools** with the "Desktop development with C++"
  workload. Rust links with Microsoft's `link.exe` and the Windows SDK, and
  some packages compile C. Without it the build stops with
  ``linking with `link.exe` failed``.
  `winget install Microsoft.VisualStudio.2022.BuildTools` gets the installer.
- **Git for Windows**, for the tests too: its bash runs their commands.
- **`python3`** on the `PATH`. Some tests start small helpers with it.
- **Developer Mode** (Settings, System, For developers), or a terminal run as
  administrator. Windows lets no one else make a symbolic link, and the tests
  that need one fail with "A required privilege is not held by the client".

Provider keys stay in the environment or the OS keyring, never in the
repository.

Attributions for adapted design in [`THIRD_PARTY.md`](THIRD_PARTY.md).
Licence: [MIT](LICENSE).
