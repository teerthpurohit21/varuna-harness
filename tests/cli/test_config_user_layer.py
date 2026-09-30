"""Public CLI evidence for user-wide configuration fallback."""

from __future__ import annotations

import json
from pathlib import Path

from tests.cli.support import run_varuna


def test_config_show_uses_user_setting_when_project_has_none(tmp_path: Path) -> None:
    project_root = tmp_path / "project"
    user_root = tmp_path / "user"
    project_root.mkdir()
    user_root.mkdir()
    user_path = user_root / "config.toml"
    original = 'output_format = "json"\n'
    user_path.write_text(original, encoding="utf-8")

    result = run_varuna(
        "config", "show", "--user-config-dir", str(user_root), cwd=project_root
    )

    assert (
        result.returncode == 0
        and json.loads(result.stdout) == {"output_format": "json"}
        and result.stderr == ""
        and user_path.read_text(encoding="utf-8") == original
        and list(project_root.iterdir()) == []
    )
