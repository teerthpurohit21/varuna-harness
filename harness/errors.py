"""Exception hierarchy.

One root so callers can catch everything Harness raises deliberately
without also swallowing bugs from the standard library. Subclasses exist
where a caller would plausibly branch on the distinction, not one per
error message.
"""


class HarnessError(Exception):
    """Base for every error Harness raises deliberately."""


class ConfigError(HarnessError):
    """Malformed or contradictory configuration."""


class CredentialError(HarnessError):
    """No usable credential for a provider.

    Deliberately distinct from a backend failure: an auth problem must
    never reach the escalation policy, or Harness pays for a stronger
    model to solve a login problem (plan section 09).
    """


class BackendUnavailable(HarnessError):
    """A backend cannot serve a request right now.

    Transport-level, and therefore answered by a recovery ladder on the
    same backend rather than by escalation (plan section 13).
    """


class PermissionDenied(HarnessError):
    """A rule, a guard, or a human denied a tool call (plan section 14)."""


class PhaseGateError(HarnessError):
    """A source write was attempted before an approved plan existed."""
