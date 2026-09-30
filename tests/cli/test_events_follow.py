"""Public CLI behaviour of `events render --follow`."""

from __future__ import annotations

import json
import subprocess
import threading
import time
from pathlib import Path

from tests.cli.support import probe_cli_imports, run_varuna, start_varuna

FIXTURE_PATH = Path(__file__).parents[1] / "ui" / "fixtures" / "events_v1.jsonl"
IDLE_TIMEOUT = "1.5"
APPEND_DELAY_SECONDS = 0.3
PROCESS_TIMEOUT_SECONDS = 30


def fixture_lines() -> list[str]:
    return FIXTURE_PATH.read_text(encoding="utf-8").splitlines()


def write_lines(path: Path, lines: list[str]) -> None:
    with path.open("w", encoding="utf-8", newline="\n") as event_file:
        event_file.writelines(line + "\n" for line in lines)


def follow_while_appending(
    path: Path, later_lines: list[str], *extra: str
) -> subprocess.CompletedProcess[str]:
    """Run the real CLI and append lines to the file after it has started."""

    def append_later() -> None:
        time.sleep(APPEND_DELAY_SECONDS)
        with path.open("a", encoding="utf-8", newline="\n") as event_file:
            event_file.writelines(line + "\n" for line in later_lines)

    appender = threading.Thread(target=append_later)
    process = start_varuna(
        "events",
        "render",
        str(path),
        "--follow",
        "--idle-timeout",
        IDLE_TIMEOUT,
        *extra,
    )
    appender.start()
    stdout, stderr = process.communicate(timeout=PROCESS_TIMEOUT_SECONDS)
    appender.join()
    return subprocess.CompletedProcess(process.args, process.returncode, stdout, stderr)


def test_follow_renders_events_appended_after_start_like_the_batch_view(
    tmp_path: Path,
) -> None:
    path = tmp_path / "events.jsonl"
    lines = fixture_lines()
    write_lines(path, lines[:2])
    batch = run_varuna("events", "render", str(FIXTURE_PATH))

    followed = follow_while_appending(path, lines[2:])

    assert (followed.returncode, followed.stdout, followed.stderr) == (
        0,
        batch.stdout,
        "",
    )


def test_follow_json_prints_one_valid_object_per_line(tmp_path: Path) -> None:
    path = tmp_path / "events.jsonl"
    lines = fixture_lines()
    write_lines(path, lines[:3])

    followed = follow_while_appending(path, lines[3:], "--output-format", "json")

    assert followed.returncode == 0 and [
        json.loads(line) for line in followed.stdout.splitlines()
    ] == [json.loads(line) for line in lines]


def test_follow_reports_a_sequence_gap_after_printing_earlier_events(
    tmp_path: Path,
) -> None:
    path = tmp_path / "events.jsonl"
    lines = fixture_lines()
    write_lines(path, [lines[0], lines[1], lines[3]])

    result = run_varuna(
        "events", "render", str(path), "--follow", "--idle-timeout", "0"
    )

    assert (result.returncode, result.stdout, result.stderr) == (
        2,
        "[1] Session started (session-1)\n[2] Call call-1: read\n",
        "Event sequence gap at line 3.\n",
    )


def test_follow_reports_an_invalid_line_without_echoing_it(tmp_path: Path) -> None:
    path = tmp_path / "events.jsonl"
    write_lines(path, [fixture_lines()[0], '{"secret":"sentinel-value"}'])

    result = run_varuna(
        "events", "render", str(path), "--follow", "--idle-timeout", "0"
    )

    assert (result.returncode, result.stderr) == (2, "Invalid event at line 2.\n")


def test_follow_rejects_the_rich_table_view() -> None:
    result = run_varuna(
        "events",
        "render",
        str(FIXTURE_PATH),
        "--follow",
        "--idle-timeout",
        "0",
        "--output-format",
        "rich",
    )

    assert (result.returncode, result.stdout, result.stderr) == (
        2,
        "",
        "The rich view cannot be followed; use text or json.\n",
    )


def test_idle_timeout_requires_follow() -> None:
    result = run_varuna("events", "render", str(FIXTURE_PATH), "--idle-timeout", "1")

    assert (result.returncode, result.stderr) == (
        2,
        "--idle-timeout requires --follow.\n",
    )


def test_follow_does_not_import_session_or_backends() -> None:
    process_exit, command_exit, loaded, stderr = probe_cli_imports(
        "events", "render", str(FIXTURE_PATH), "--follow", "--idle-timeout", "0"
    )

    assert (process_exit, command_exit, loaded, stderr) == (0, 0, [], "")
