"""Exception hierarchy.

One root so callers can catch everything Varuna raises deliberately
without also swallowing bugs from the standard library. Subclasses exist
where a caller would plausibly branch on the distinction, not one per
error message.
"""

from __future__ import annotations


class VarunaError(Exception):
    """Base for every error Varuna raises deliberately."""


class ConfigError(VarunaError):
    """Configuration failed validation without exposing an input value."""

    def __init__(
        self,
        message: str | None = None,
        *,
        source: str = "configuration",
        field: str = "<root>",
        expected: str = "valid configuration",
        hint: str = "Correct the configuration and try again.",
    ) -> None:
        self.source = source
        self.field = field
        self.expected = expected
        self.hint = hint
        message = message or (
            f"Invalid configuration in {source} at {field}: expected {expected}. {hint}"
        )
        super().__init__(message)


class CredentialError(VarunaError):
    """No usable credential for a provider.

    Deliberately distinct from a backend failure: an auth problem must
    never reach the escalation policy, or Varuna pays for a stronger
    model to solve a login problem (plan section 09).
    """


class CredentialAmbiguityError(CredentialError):
    """More than one usable credential matched a non-interactive selector."""


class AuthenticationPreflightError(CredentialError):
    """A provider cannot support the requested OAuth connection preflight."""


class BackendUnavailable(VarunaError):
    """A backend cannot serve a request right now.

    Transport-level, and therefore answered by a recovery ladder on the
    same backend rather than by escalation (plan section 13).
    """


class PermissionDenied(VarunaError):
    """A rule, a guard, or a human denied a tool call (plan section 14)."""


class PhaseGateError(VarunaError):
    """A source write was attempted before an approved plan existed."""


class SessionError(VarunaError):
    """Base class for durable session storage failures."""


class SessionBusyError(SessionError):
    """A second writer attempted to own the same session."""


class SessionCorruptError(SessionError):
    """Canonical JSONL history cannot be replayed safely."""


class LedgerInvariantError(SessionError):
    """A durable ledger transition would violate exactly-once closure."""


class ProjectionError(SessionError):
    """The optional derived SQLite projection cannot be safely used."""


class EventStreamError(VarunaError):
    """A followed event stream held an invalid event or broke its ordering."""
