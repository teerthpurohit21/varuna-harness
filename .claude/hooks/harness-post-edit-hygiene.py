#!/usr/bin/env python3
"""PostToolUse hook: best-effort hygiene check after editing a .py file.

Advisory only — always exits 0. Never blocks the edit; a clean run here
is not a substitute for actually running the test suite (see CLAUDE.md,
"Coding Standards & Style"). Prefers `ruff check` when it's on PATH,
falls back to `py_compile` (a syntax-only sanity check) otherwise, and
stays silent when it can find no checker at all.
"""

import json
import shutil
import subprocess
import sys


def main() -> int:
    try:
        payload = json.load(sys.stdin)
    except (json.JSONDecodeError, ValueError):
        return 0

    file_path = (payload.get("tool_input") or {}).get("file_path", "")
    if not file_path.endswith(".py"):
        return 0

    if shutil.which("ruff"):
        result = subprocess.run(
            ["ruff", "check", file_path], capture_output=True, text=True
        )
        if result.stdout.strip():
            print(result.stdout.strip())
        return 0

    result = subprocess.run(
        [sys.executable, "-m", "py_compile", file_path],
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        print(f"hygiene check: {file_path} failed to compile:\n{result.stderr.strip()}")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
