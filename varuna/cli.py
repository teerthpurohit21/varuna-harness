"""Command-line entry point (plan section 18)."""

from __future__ import annotations

from pathlib import Path
from typing import Annotated

import typer

from varuna import __version__

app = typer.Typer(
    name="varuna",
    help="A model-agnostic control plane for coding agents.",
    no_args_is_help=True,
    add_completion=False,
)

config_app = typer.Typer(help="Inspect project configuration.")
app.add_typer(config_app, name="config")

auth_app = typer.Typer(help="Connect and manage provider accounts.")
app.add_typer(auth_app, name="auth")

events_app = typer.Typer(help="Read and render versioned session events.")
app.add_typer(events_app, name="events")


def _version_callback(value: bool) -> None:
    if value:
        typer.echo(f"varuna {__version__}")
        raise typer.Exit


@app.callback()
def main(
    version: bool = typer.Option(
        False,
        "--version",
        "-V",
        callback=_version_callback,
        is_eager=True,
        help="Show the version and exit.",
    ),
) -> None:
    """Varuna."""


@app.command()
def init() -> None:
    """Create a non-secret project configuration in the current directory."""
    from varuna.config import initialize_project

    try:
        config_path, created = initialize_project(Path.cwd())
    except OSError as error:
        typer.echo(
            f"Unable to initialize project: {error.strerror or 'file error'}", err=True
        )
        raise typer.Exit(1) from error

    status = "Created" if created else "Already exists"
    typer.echo(f"{status}: {config_path}")


@config_app.command("show")
def config_show(
    user_config_root: Annotated[
        Path | None,
        typer.Option(
            "--user-config-dir",
            help="Directory containing the user-wide config.toml.",
        ),
    ] = None,
) -> None:
    """Show validated user and project settings without changing files."""
    from varuna.config import load
    from varuna.errors import ConfigError

    try:
        settings = load(Path.cwd(), user_config_root=user_config_root)
    except ConfigError as error:
        typer.echo(f"Configuration error: {error}", err=True)
        raise typer.Exit(1) from error

    if settings.output_format == "json":
        typer.echo(settings.model_dump_json())
    else:
        typer.echo(f'output_format = "{settings.output_format}"')


@auth_app.command("list")
def auth_list() -> None:
    """List connected credentials."""
    raise NotImplementedError("phase 1.5")


@auth_app.command("add")
def auth_add(provider: str, label: str | None = None) -> None:
    """Connect a provider account, or add an API key."""
    raise NotImplementedError("phase 1.5")


@events_app.command("render")
def events_render(
    event_path: Path,
    output_format: Annotated[
        str, typer.Option("--output-format", help="Render as text, json or rich.")
    ] = "text",
    follow: Annotated[
        bool,
        typer.Option("--follow", help="Keep rendering events as they are appended."),
    ] = False,
    idle_timeout: Annotated[
        float | None,
        typer.Option(
            "--idle-timeout",
            min=0.0,
            help="With --follow, stop after this many quiet seconds.",
        ),
    ] = None,
) -> None:
    """Render a session JSONL event file without opening runtime state."""
    if output_format not in ("text", "json", "rich"):
        typer.echo("Output format must be text, json or rich.", err=True)
        raise typer.Exit(2)
    if idle_timeout is not None and not follow:
        typer.echo("--idle-timeout requires --follow.", err=True)
        raise typer.Exit(2)
    if follow and output_format == "rich":
        typer.echo("The rich view cannot be followed; use text or json.", err=True)
        raise typer.Exit(2)

    if follow:
        _follow_event_file(event_path, output_format, idle_timeout)
    else:
        _render_event_file(event_path, output_format)


def _follow_event_file(
    event_path: Path, output_format: str, idle_timeout: float | None
) -> None:
    from contextlib import closing

    from varuna.errors import EventStreamError
    from varuna.ui.events import render_event
    from varuna.ui.follow import follow_events

    try:
        with closing(follow_events(event_path, idle_timeout=idle_timeout)) as stream:
            for event in stream:
                typer.echo(render_event(event, output_format=output_format), nl=False)
    except EventStreamError as error:
        typer.echo(str(error), err=True)
        raise typer.Exit(2) from error
    except OSError as error:
        typer.echo(f"Unable to read event file: {event_path}", err=True)
        raise typer.Exit(1) from error
    except UnicodeError as error:
        typer.echo(f"Event file is not UTF-8: {event_path}", err=True)
        raise typer.Exit(2) from error
    except KeyboardInterrupt:
        return


def _render_event_file(event_path: Path, output_format: str) -> None:
    from pydantic import ValidationError

    from varuna.protocol.events import parse_event
    from varuna.ui.events import render_events

    events = []
    try:
        with event_path.open(encoding="utf-8") as event_file:
            for line_number, line in enumerate(event_file, start=1):
                try:
                    events.append(parse_event(line))
                except ValidationError as error:
                    typer.echo(f"Invalid event at line {line_number}.", err=True)
                    raise typer.Exit(2) from error
    except OSError as error:
        typer.echo(f"Unable to read event file: {event_path}", err=True)
        raise typer.Exit(1) from error
    except UnicodeError as error:
        typer.echo(f"Event file is not UTF-8: {event_path}", err=True)
        raise typer.Exit(2) from error

    typer.echo(render_events(events, output_format=output_format), nl=False)
