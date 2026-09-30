"""Deterministic Rich table view of typed session events."""

from __future__ import annotations

from collections.abc import Sequence
from io import StringIO

from rich import box
from rich.console import Console
from rich.table import Table

from varuna.protocol.events import Event
from varuna.ui.events import describe_event

TABLE_WIDTH = 100


def render_rich(events: Sequence[Event]) -> str:
    """Render events as a plain-glyph table independent of the host terminal."""
    table = Table("Seq", "Type", "Detail", box=box.ASCII)
    for event in events:
        table.add_row(str(event.sequence), event.type, describe_event(event))
    buffer = StringIO()
    console = Console(
        file=buffer,
        width=TABLE_WIDTH,
        force_terminal=False,
        color_system=None,
        legacy_windows=False,
        highlight=False,
    )
    console.print(table)
    return buffer.getvalue()
