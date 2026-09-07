# Codex compatibility layer

| Claude artifact | Codex integration |
| --- | --- |
| `CLAUDE.md` | Root `AGENTS.md` routes Codex to the canonical constitution |
| `.claude/rules/` | Root guidance loads relevant rules before Python edits |
| `.claude/agents/` | `claude-specialist` loads the selected canonical role brief |
| `.claude/settings.json` hooks | `.codex/hooks.json` uses the same scripts or native port |
| `decisions.md`, `memory.md` | Referenced directly; they are not duplicated |

Canonical content deliberately stays in one place. Update `.claude/` and the
root logs, not a copied Codex version.
