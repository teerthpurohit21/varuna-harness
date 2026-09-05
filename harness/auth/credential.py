"""The credential model (plan section 09).

Credentials are a **set**, not one per provider. Each carries its own id,
and OAuth grants and API keys are peers in one union rather than two code
paths. Three properties follow from that shape, each of which would
otherwise have to be bolted on later:

* several providers connect at once, because the store is a collection;
* several accounts per provider, which is what makes credential rotation
  implementable rather than aspirational;
* a revoked OAuth grant resolves to another credential for the same
  provider instead of taking a different branch, which makes the
  independence invariant a property of the data model rather than a
  discipline someone has to remember.

Adapted from opencode (MIT); see THIRD_PARTY.md.
"""

from __future__ import annotations

import time
from dataclasses import dataclass, field
from typing import Literal

#: Seconds of remaining validity below which a grant is refreshed rather
#: than used. Covers clock skew plus the round trip of the request itself.
REFRESH_LEEWAY_SECONDS = 120


@dataclass(frozen=True, slots=True)
class OAuthValue:
    """An OAuth grant."""

    refresh: str
    access: str
    expires: int
    """Unix seconds at which ``access`` stops being valid."""
    metadata: dict[str, str] = field(default_factory=dict)
    """Provider-specific fields: account, org, project, endpoint."""

    kind: Literal["oauth"] = "oauth"

    def needs_refresh(self, *, now: float | None = None) -> bool:
        """Whether the access token must be refreshed before use."""
        current = time.time() if now is None else now
        return self.expires - REFRESH_LEEWAY_SECONDS <= current


@dataclass(frozen=True, slots=True)
class KeyValue:
    """A metered API key. A peer of :class:`OAuthValue`, not a fallback."""

    key: str
    metadata: dict[str, str] = field(default_factory=dict)

    kind: Literal["key"] = "key"


CredentialValue = OAuthValue | KeyValue


@dataclass(frozen=True, slots=True)
class Credential:
    """One way of authenticating to one provider."""

    id: str
    provider: str
    value: CredentialValue
    label: str | None = None
    """Human-chosen name, so two accounts on one provider stay tellable apart."""


@dataclass(frozen=True, slots=True)
class CredentialSelector:
    """What a backend declares. Backends bind to these, never to a token."""

    provider: str
    label: str | None = None
    """When set, prefer this named account; otherwise any usable credential."""
