"""Exception hierarchy.

One root so callers can catch everything Varuna raises deliberately
without also swallowing bugs from the standard library. Subclasses exist
where a caller would plausibly branch on the distinction, not one per
error message.
"""


class VarunaError(Exception):
    """Base for every error Varuna raises deliberately."""


class ConfigError(VarunaError):
    """Malformed or contradictory configuration."""


class CredentialError(VarunaError):
    """No usable credential for a provider.

    Deliberately distinct from a backend failure: an auth problem must
    never reach the escalation policy, or Varuna pays for a stronger
    model to solve a login problem (plan section 09).
    """


class BackendUnavailable(VarunaError):
    """A backend cannot serve a request right now.

    Transport-level, and therefore answered by a recovery ladder on the
    same backend rather than by escalation (plan section 13).
    """


class PermissionDenied(VarunaError):
    """A rule, a guard, or a human denied a tool call (plan section 14)."""


class PhaseGateError(VarunaError):
    """A source write was attempted before an approved plan existed."""


class EventStreamError(VarunaError):
    """A followed event stream held an invalid event or broke its ordering."""
