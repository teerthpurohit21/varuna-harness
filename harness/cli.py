"""Command-line entry point (plan section 18)."""

from __future__ import annotations

import typer

from harness import __version__

app = typer.Typer(
    name="harness",
    help="A model-agnostic control plane for coding agents.",
    no_args_is_help=True,
    add_completion=False,
)

auth_app = typer.Typer(help="Connect and manage provider accounts.")
app.add_typer(auth_app, name="auth")


def _version_callback(value: bool) -> None:
    if value:
        typer.echo(f"harness {__version__}")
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
    """Harness."""


@auth_app.command("list")
def auth_list() -> None:
    """List connected credentials."""
    raise NotImplementedError("phase 1.5")


@auth_app.command("add")
def auth_add(provider: str, label: str | None = None) -> None:
    """Connect a provider account, or add an API key."""
    raise NotImplementedError("phase 1.5")
