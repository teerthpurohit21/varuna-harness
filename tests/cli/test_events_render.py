"""Public CLI rendering of versioned JSONL event fixtures."""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

from tests.cli.support import probe_cli_imports, run_varuna

FIXTURE_PATH = Path(__file__).parents[1] / "ui" / "fixtures" / "events_v1.jsonl"


def test_events_render_shows_terminal_text() -> None:
    result = run_varuna("events", "render", str(FIXTURE_PATH))

    assert result.returncode == 0 and "[2] Call call-1: read" in result.stdout


def test_events_render_emits_valid_json() -> None:
    result = run_varuna(
        "events", "render", str(FIXTURE_PATH), "--output-format", "json"
    )

    assert result.returncode == 0 and json.loads(result.stdout) == [
        json.loads(line)
        for line in FIXTURE_PATH.read_text(encoding="utf-8").splitlines()
    ]


def test_events_render_emits_rich_table() -> None:
    result = run_varuna(
        "events", "render", str(FIXTURE_PATH), "--output-format", "rich"
    )

    assert (
        result.returncode == 0 and "Recovery: interrupted_calls_closed" in result.stdout
    )


def test_repeated_rich_processes_produce_identical_output() -> None:
    arguments = ("events", "render", str(FIXTURE_PATH), "--output-format", "rich")
    first = run_varuna(*arguments)
    second = run_varuna(*arguments)

    assert first.returncode == second.returncode == 0 and first.stdout == second.stdout


def test_events_render_rich_does_not_import_session_or_backends() -> None:
    process_exit, command_exit, loaded, stderr = probe_cli_imports(
        "events", "render", str(FIXTURE_PATH), "--output-format", "rich"
    )

    assert (process_exit, command_exit, loaded, stderr) == (0, 0, [], "")


def test_events_render_rejects_unknown_format() -> None:
    result = run_varuna("events", "render", str(FIXTURE_PATH), "--output-format", "xml")

    assert result.returncode == 2 and "text, json or rich" in result.stderr


def test_repeated_fixture_processes_produce_identical_text() -> None:
    first = run_varuna("events", "render", str(FIXTURE_PATH))
    second = run_varuna("events", "render", str(FIXTURE_PATH))

    assert first.returncode == second.returncode == 0 and first.stdout == second.stdout


def test_events_render_does_not_import_session_or_backends() -> None:
    process_exit, command_exit, loaded, stderr = probe_cli_imports(
        "events", "render", str(FIXTURE_PATH)
    )

    assert (process_exit, command_exit, loaded, stderr) == (0, 0, [], "")


def test_events_render_rejects_malformed_file_without_echoing_input(
    tmp_path: Path,
) -> None:
    event_path = tmp_path / "bad.jsonl"
    event_path.write_text("sensitive sentinel\n", encoding="utf-8")

    result = run_varuna("events", "render", str(event_path))

    assert result.returncode != 0 and "sensitive sentinel" not in result.stderr


def test_text_and_json_rendering_do_not_import_rich() -> None:
    probe = (
        "import sys\n"
        "from typer.testing import CliRunner\n"
        "from varuna.cli import app\n"
        "for fmt in ('text', 'json'):\n"
        f"    CliRunner().invoke(app, ['events', 'render', {str(FIXTURE_PATH)!r},"
        " '--output-format', fmt])\n"
        "print('rich' in sys.modules)\n"
    )
    result = subprocess.run(
        [sys.executable, "-c", probe], capture_output=True, text=True, check=False
    )

    assert result.stdout.strip() == "False"
