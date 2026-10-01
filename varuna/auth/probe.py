"""Provider-neutral, injected-transport API-key probes."""

from __future__ import annotations

from typing import Literal

import httpx
from pydantic import BaseModel, ConfigDict, ValidationError

from varuna.auth.credential import CredentialInput, ResolvedCredential
from varuna.errors import CredentialError
from varuna.redaction import redact_text

ProbeStatus = Literal["success", "rejected", "unavailable", "malformed"]
CredentialValue = CredentialInput | ResolvedCredential


class ProbeResult(BaseModel):
    """Secret-free result returned by an API-key validation probe."""

    model_config = ConfigDict(frozen=True)

    provider: str
    status: ProbeStatus
    message: str


class ModelListResponse(BaseModel):
    """The minimal successful models-list response accepted by both probes."""

    model_config = ConfigDict(strict=True, hide_input_in_errors=True)

    data: list[dict[str, object]]


def probe_api_key(
    provider: str,
    credential: CredentialValue,
    *,
    transport: httpx.BaseTransport | None = None,
    timeout_seconds: float = 10.0,
) -> ProbeResult:
    """Probe one API key through an injected HTTP boundary."""
    request = _request_for(provider, credential)
    try:
        with httpx.Client(transport=transport, timeout=timeout_seconds) as client:
            response = client.send(request)
    except httpx.HTTPError as error:
        return _result(provider, "unavailable", str(error), credential)
    if response.status_code in {401, 403}:
        return _result(
            provider, "rejected", "The provider rejected this API key.", credential
        )
    if not response.is_success:
        return _result(
            provider, "unavailable", "The provider probe was unavailable.", credential
        )
    try:
        ModelListResponse.model_validate_json(response.content)
    except (ValueError, ValidationError):
        return _result(
            provider, "malformed", "The provider returned malformed JSON.", credential
        )
    return _result(provider, "success", "API key accepted.", credential)


def _request_for(provider: str, credential: CredentialValue) -> httpx.Request:
    normalized = provider.lower()
    summary = (
        credential.summary()
        if isinstance(credential, CredentialInput)
        else credential.summary
    )
    if summary.provider.lower() != normalized:
        raise CredentialError("The credential belongs to a different provider.")
    secret = credential.secret.get_secret_value()
    if normalized == "openai":
        return httpx.Request(
            "GET",
            "https://api.openai.com/v1/models",
            headers={"Authorization": f"Bearer {secret}"},
        )
    if normalized == "anthropic":
        return httpx.Request(
            "GET",
            "https://api.anthropic.com/v1/models",
            headers={"x-api-key": secret, "anthropic-version": "2023-06-01"},
        )
    raise CredentialError("This API-key provider is not supported in VAR-5.")


def _result(
    provider: str,
    status: ProbeStatus,
    message: str,
    credential: CredentialValue,
) -> ProbeResult:
    return ProbeResult(
        provider=provider.lower(),
        status=status,
        message=redact_text(
            message, known_secrets=(credential.secret.get_secret_value(),)
        ),
    )
