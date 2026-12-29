# Varuna

One chat in your terminal for every coding agent and model.

Varuna runs your task with a coding agent you already use (Claude Code, Codex,
Antigravity), a model you have a key for, or a local model. It asks before it
changes things, checks the result itself, can undo it, and can put several
agents on one goal at once.

```bash
npm install -g varuna-harness     # or: bun add -g, pnpm add -g
cd your-project
varuna
```

To try it without installing: `npx varuna-harness`.

`varuna doctor` shows what is installed, signed in and ready. If `claude`,
`codex` or `agy` is signed in, nothing else is needed. Otherwise `varuna login`
leads through a Claude, OpenAI or Antigravity account or an API key. Ollama
needs none.

```bash
varuna run "fix the failing test in src/parser.rs"
varuna run "@claude:opus fix the parser bug @codex write tests for the lexer"
varuna review             # another vendor's agent reviews your changes
varuna undo               # takes the last message back, with what it did to the files
varuna --help
```

Works on Linux and Mac, on Intel/AMD and ARM, and on Windows on Intel/AMD. On
Windows it needs [Git for Windows](https://git-scm.com), whose bash runs the commands.
Early, but usable: keep your work in git.

This is for personal use with your own accounts: not resale, not serving other
people. Each provider's terms apply to what you run through it. Varuna is an
independent project and does not belong to any of them.
