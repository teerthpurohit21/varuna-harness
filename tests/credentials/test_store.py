"""Behavioural tests for the credential catalog and secret-store boundary."""

from __future__ import annotations

from pathlib import Path

import pytest
from pydantic import ValidationError
from varuna.auth.credential import (
    CredentialInput,
    CredentialSelector,
    ResolvedCredential,
)
from varuna.auth.store import CredentialStore, environment_credentials
from varuna.errors import CredentialAmbiguityError, CredentialError


class FakeSecretBackend:
    """An in-memory keyring substitute with observable boundary calls."""

    def __init__(self, *, fail_on_set: bool = False) -> None:
        self.fail_on_set = fail_on_set
        self.values: dict[tuple[str, str], str] = {}

    def get(self, service: str, username: str) -> str | None:
        return self.values.get((service, username))

    def set(self, service: str, username: str, secret: str) -> None:
        if self.fail_on_set:
            raise CredentialError("keyring unavailable")
        self.values[(service, username)] = secret

    def delete(self, service: str, username: str) -> None:
        self.values.pop((service, username), None)


def _input(credential_id: str = "openai-primary") -> CredentialInput:
    return CredentialInput(
        id=credential_id,
        provider="openai",
        label="primary",
        secret="sentinel-never-persisted",
    )


def _store(tmp_path: Path, backend: FakeSecretBackend) -> CredentialStore:
    return CredentialStore(tmp_path / "credentials.json", secret_backend=backend)


def test_add_persists_only_a_secret_free_catalog(tmp_path: Path) -> None:
    backend = FakeSecretBackend()
    store = _store(tmp_path, backend)

    summary = store.add(_input())

    catalog = (tmp_path / "credentials.json").read_text()
    assert summary.id == "openai-primary"
    assert "sentinel-never-persisted" not in catalog
    assert backend.values


def test_resolve_materialises_a_secret_only_at_the_adapter_boundary(
    tmp_path: Path,
) -> None:
    backend = FakeSecretBackend()
    store = _store(tmp_path, backend)
    store.add(_input())

    resolved = store.resolve(CredentialSelector(provider="openai"))

    assert resolved.summary.id == "openai-primary"
    assert resolved.secret.get_secret_value() == "sentinel-never-persisted"
    assert "sentinel-never-persisted" not in repr(resolved)


def test_resolve_rejects_ambiguous_noninteractive_credentials(tmp_path: Path) -> None:
    backend = FakeSecretBackend()
    store = _store(tmp_path, backend)
    store.add(_input("openai-primary"))
    store.add(
        CredentialInput(
            id="openai-secondary",
            provider="openai",
            label="secondary",
            secret="different-secret",
        )
    )

    with pytest.raises(CredentialAmbiguityError):
        store.resolve(CredentialSelector(provider="openai"))


def test_resumed_session_binding_wins_over_an_ambiguous_candidate_set(
    tmp_path: Path,
) -> None:
    backend = FakeSecretBackend()
    store = _store(tmp_path, backend)
    store.add(_input("openai-primary"))
    store.add(
        CredentialInput(
            id="openai-secondary",
            provider="openai",
            label="secondary",
            secret="different-secret",
        )
    )

    resolved = store.resolve(
        CredentialSelector(provider="openai"), resumed_credential_id="openai-secondary"
    )

    assert resolved.summary.id == "openai-secondary"


def test_missing_resumed_credential_recovers_to_one_usable_candidate(
    tmp_path: Path,
) -> None:
    backend = FakeSecretBackend()
    store = _store(tmp_path, backend)
    store.add(_input("openai-primary"))

    resolved = store.resolve(
        CredentialSelector(provider="openai"), resumed_credential_id="removed-account"
    )

    assert resolved.summary.id == "openai-primary"


def test_failed_keyring_write_leaves_no_catalog_entry(tmp_path: Path) -> None:
    backend = FakeSecretBackend(fail_on_set=True)
    store = _store(tmp_path, backend)

    with pytest.raises(CredentialError):
        store.add(_input())

    assert not (tmp_path / "credentials.json").exists()


def test_remove_deletes_the_catalog_entry_and_keyring_value(tmp_path: Path) -> None:
    backend = FakeSecretBackend()
    store = _store(tmp_path, backend)
    store.add(_input())

    store.remove("openai-primary")

    assert tuple(store) == ()
    assert not backend.values


def test_environment_credentials_are_ephemeral_and_provider_specific() -> None:
    credentials = tuple(
        environment_credentials(
            {"OPENAI_API_KEY": "openai-secret", "ANTHROPIC_API_KEY": "anthropic-secret"}
        )
    )

    assert {credential.summary.provider for credential in credentials} == {
        "openai",
        "anthropic",
    }
    assert all(not credential.summary.persistent for credential in credentials)
    assert all("openai-secret" not in repr(credential) for credential in credentials)
    assert all("anthropic-secret" not in repr(credential) for credential in credentials)


@pytest.mark.parametrize(
    "model,values",
    [
        (CredentialInput, {"provider": "openai", "secret": "validation-sentinel"}),
        (
            CredentialInput,
            {
                "id": "a",
                "provider": "openai",
                "secret": {"value": "validation-sentinel"},
            },
        ),
        (ResolvedCredential, {"secret": "validation-sentinel"}),
    ],
)
def test_credential_validation_diagnostics_never_expose_secret_input(
    model: type, values: dict[str, object]
) -> None:
    with pytest.raises(ValidationError) as caught:
        model.model_validate(values)
    assert "validation-sentinel" not in str(caught.value)
    assert "validation-sentinel" not in repr(caught.value)
