"""Codex-native version of the repository's Claude SessionStart reminder."""

import json
import sys


def main() -> None:
    json.load(sys.stdin)
    print(
        "Varuna project rules (full detail: CLAUDE.md):\n"
        "- State files may be overwritten; specifications.md, decisions.md, and "
        "memory.md are append-only. No source writes until plan.md exists and is approved.\n"
        "- At task end, append memory.md, update graphify when applicable, and update "
        "state docs; approved architectural calls go to decisions.md.\n"
        "- Use the matching .claude/agents role through the claude-specialist agent.\n"
        "- Check installed skills before inventing a workflow."
    )


if __name__ == "__main__":
    main()
