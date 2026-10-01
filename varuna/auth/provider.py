"""Provider-neutral OAuth connection preflight descriptions."""

from __future__ import annotations

from pydantic import BaseModel, ConfigDict

from varuna.errors import AuthenticationPreflightError


class ProviderPreflight(BaseModel):
    """The static capability description needed before an OAuth connection flow."""

    model_config = ConfigDict(frozen=True)

    provider: str
    flow: str = "oauth"
    launches_browser: bool = False
    exchanges_tokens: bool = False
    persists_secrets: bool = False


PREFLIGHTS = {
    "openai": ProviderPreflight(provider="openai"),
    "anthropic": ProviderPreflight(provider="anthropic"),
}


def get_provider_preflight(provider: str) -> ProviderPreflight:
    """Return the static preflight for an approved provider without side effects."""
    preflight = PREFLIGHTS.get(provider.lower())
    if preflight is None:
        raise AuthenticationPreflightError(
            f"Provider '{provider}' has no approved OAuth preflight."
        )
    return preflight
