"""API-key probes use injected HTTP transports and never need live credentials."""

from __future__ import annotations

import httpx
import pytest
from varuna.auth.credential import CredentialInput
from varuna.auth.probe import probe_api_key
from varuna.errors import CredentialError


def _credential(provider: str) -> CredentialInput:
    return CredentialInput(
        id=f"{provider}-test", provider=provider, secret="sentinel-key"
    )


def test_openai_probe_uses_bearer_auth_with_a_fake_transport() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.path == "/v1/models"
        assert request.headers["authorization"] == "Bearer sentinel-key"
        return httpx.Response(200, json={"data": []})

    result = probe_api_key(
        "openai", _credential("openai"), transport=httpx.MockTransport(handler)
    )

    assert result.status == "success"
    assert "sentinel-key" not in repr(result)


def test_anthropic_probe_distinguishes_rejection_without_leaking_the_key() -> None:
    result = probe_api_key(
        "anthropic",
        _credential("anthropic"),
        transport=httpx.MockTransport(
            lambda _: httpx.Response(401, json={"error": {}})
        ),
    )

    assert result.status == "rejected"
    assert "sentinel-key" not in result.message


def test_probe_reports_malformed_success_response_and_transport_failure() -> None:
    malformed = probe_api_key(
        "openai",
        _credential("openai"),
        transport=httpx.MockTransport(lambda _: httpx.Response(200, text="not-json")),
    )
    unavailable = probe_api_key(
        "openai",
        _credential("openai"),
        transport=httpx.MockTransport(
            lambda request: (_ for _ in ()).throw(
                httpx.ConnectError("offline", request=request)
            )
        ),
    )

    assert malformed.status == "malformed"
    assert unavailable.status == "unavailable"


@pytest.mark.parametrize("provider", ["openai", "anthropic"])
def test_probe_accepts_the_matching_provider_contract(provider: str) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.host == f"api.{provider}.com"
        if provider == "openai":
            assert request.headers["authorization"] == "Bearer sentinel-key"
        else:
            assert request.headers["x-api-key"] == "sentinel-key"
            assert request.headers["anthropic-version"] == "2023-06-01"
        return httpx.Response(200, json={"data": []})

    assert (
        probe_api_key(
            provider, _credential(provider), transport=httpx.MockTransport(handler)
        ).status
        == "success"
    )


def test_probe_rejects_cross_provider_credentials_before_any_request() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        pytest.fail("A mismatched credential must never leave its provider boundary.")

    with pytest.raises(CredentialError):
        probe_api_key(
            "anthropic", _credential("openai"), transport=httpx.MockTransport(handler)
        )


def test_unsupported_probe_provider_raises_a_typed_error() -> None:
    with pytest.raises(CredentialError):
        probe_api_key("unsupported", _credential("unsupported"))


@pytest.mark.parametrize("payload", [None, [], {"error": "failed"}, {"data": {}}])
def test_probe_rejects_json_that_is_not_a_model_list(payload: object) -> None:
    result = probe_api_key(
        "openai",
        _credential("openai"),
        transport=httpx.MockTransport(lambda _: httpx.Response(200, json=payload)),
    )
    assert result.status == "malformed"


def test_probe_does_not_treat_a_redirect_as_authenticated_success() -> None:
    result = probe_api_key(
        "openai",
        _credential("openai"),
        transport=httpx.MockTransport(lambda _: httpx.Response(302, json={"data": []})),
    )
    assert result.status == "unavailable"


def test_probe_redacts_a_key_from_transport_error_output() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        raise httpx.ReadTimeout("timeout for sentinel-key", request=request)

    result = probe_api_key(
        "openai", _credential("openai"), transport=httpx.MockTransport(handler)
    )
    assert result.status == "unavailable" and "sentinel-key" not in repr(result)
