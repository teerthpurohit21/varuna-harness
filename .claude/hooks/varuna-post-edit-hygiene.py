#!/usr/bin/env python3
"""PostToolUse hook: best-effort format check after editing a .rs file.

Advisory only: always exits 0 and never blocks the edit. A clean run here is
not a substitute for the test suite (see CLAUDE.md). Silent without rustfmt.
"""

import json
import shutil
import subprocess
import sys


def main() -> int:
    try:
        payload = json.load(sys.stdin)
    except ValueError:
        return 0

    file_path = (payload.get("tool_input") or {}).get("file_path", "")
    if not file_path.endswith(".rs") or not shutil.which("rustfmt"):
        return 0

    result = subprocess.run(
        ["rustfmt", "--check", "--edition", "2024", file_path],
        capture_output=True,
        text=True,
    )
    if "error" in result.stderr:
        print(f"{file_path} does not parse:\n{result.stderr.strip()[:2000]}")
    elif result.returncode != 0:
        print(f"{file_path} is not formatted. Run `cargo fmt`.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
