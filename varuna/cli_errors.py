"""One place that turns typed Varuna errors into CLI messages and exit codes.

Exit codes are a public contract for scripts and editors:

* ``0`` - success.
* ``1`` - environment, file or configuration problem.
* ``2`` - invalid input, such as a malformed event or a bad option value.

Commands raise a typed :class:`VarunaError` and wrap their work in
:func:`translated_errors`; errors that are not Varuna's own (bugs) are left
to propagate rather than be dressed up as expected failures.
"""

from __future__ import annotations

from collections.abc import Iterator
from contextlib import contextmanager
from typing import NamedTuple

import typer

from varuna.errors import ConfigError, EventStreamError, VarunaError

EXIT_OK = 0
EXIT_ENVIRONMENT = 1
EXIT_INVALID_INPUT = 2


class _Translation(NamedTuple):
    exit_code: int
    message_prefix: str


_DEFAULT_TRANSLATION = _Translation(EXIT_ENVIRONMENT, "")
_TRANSLATIONS: dict[type[VarunaError], _Translation] = {
    ConfigError: _Translation(EXIT_ENVIRONMENT, "Configuration error: "),
    EventStreamError: _Translation(EXIT_INVALID_INPUT, ""),
}


@contextmanager
def translated_errors() -> Iterator[None]:
    """Report a raised Varuna error on stderr and exit with its stable code."""
    try:
        yield
    except VarunaError as error:
        translation = _translation_for(error)
        typer.echo(f"{translation.message_prefix}{error}", err=True)
        raise typer.Exit(translation.exit_code) from error


def _translation_for(error: VarunaError) -> _Translation:
    for error_type in type(error).__mro__:
        if error_type in _TRANSLATIONS:
            return _TRANSLATIONS[error_type]
    return _DEFAULT_TRANSLATION
