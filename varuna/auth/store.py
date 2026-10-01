"""Secret-free credential catalog backed by the operating-system keyring."""

from __future__ import annotations

import os
import tempfile
from collections.abc import Iterator, Mapping
from pathlib import Path
from typing import Protocol

import keyring
from pydantic import BaseModel, ConfigDict, ValidationError

from varuna.auth.credential import (
    CredentialInput,
    CredentialSelector,
    CredentialSummary,
    ResolvedCredential,
)
from varuna.errors import CredentialAmbiguityError, CredentialError

KEYRING_SERVICE = "varuna"
ENVIRONMENT_CREDENTIALS = (
    ("OPENAI_API_KEY", "openai"),
    ("ANTHROPIC_API_KEY", "anthropic"),
)


class SecretBackend(Protocol):
    """The narrow secret-storage interface Varuna needs from an OS keyring."""

    def get(self, service: str, username: str) -> str | None:
        """Return one secret without enumerating any keyring entries."""

    def set(self, service: str, username: str, secret: str) -> None:
        """Persist one secret under an opaque credential identifier."""

    def delete(self, service: str, username: str) -> None:
        """Remove one secret without touching unrelated credentials."""


class KeyringSecretBackend:
    """The production adapter around the platform keyring package."""

    def get(self, service: str, username: str) -> str | None:
        try:
            return keyring.get_password(service, username)
        except keyring.errors.KeyringError as error:
            raise CredentialError(
                "The OS keyring could not read this credential."
            ) from error

    def set(self, service: str, username: str, secret: str) -> None:
        try:
            keyring.set_password(service, username, secret)
        except keyring.errors.KeyringError as error:
            raise CredentialError(
                "The OS keyring could not store this credential."
            ) from error

    def delete(self, service: str, username: str) -> None:
        try:
            keyring.delete_password(service, username)
        except keyring.errors.KeyringError as error:
            raise CredentialError(
                "The OS keyring could not remove this credential."
            ) from error


class CredentialCatalog(BaseModel):
    """The complete durable catalog, which intentionally contains no secrets."""

    model_config = ConfigDict(frozen=True, hide_input_in_errors=True)

    credentials: tuple[CredentialSummary, ...] = ()


class CredentialStore:
    """Persist metadata atomically while resolving secret values only on demand."""

    def __init__(
        self,
        catalog_path: Path,
        *,
        secret_backend: SecretBackend | None = None,
    ) -> None:
        self._catalog_path = catalog_path
        self._secret_backend = secret_backend or KeyringSecretBackend()

    def add(self, credential: CredentialInput) -> CredentialSummary:
        """Add a credential without ever writing its secret to the catalog."""
        catalog = self._read_catalog()
        summary = credential.summary()
        if any(item.id == summary.id for item in catalog.credentials):
            raise CredentialError(f"Credential '{summary.id}' already exists.")
        self._secret_backend.set(
            KEYRING_SERVICE, summary.id, credential.secret.get_secret_value()
        )
        try:
            self._write_catalog(
                CredentialCatalog(credentials=(*catalog.credentials, summary))
            )
        except OSError as error:
            self._secret_backend.delete(KEYRING_SERVICE, summary.id)
            raise CredentialError("Credential catalog could not be updated.") from error
        return summary

    def resolve(
        self,
        selector: CredentialSelector,
        *,
        resumed_credential_id: str | None = None,
        backend_selector: CredentialSelector | None = None,
    ) -> ResolvedCredential:
        """Resolve exactly one matching stored credential for a provider adapter."""
        summary = self._select_summary(
            selector,
            resumed_credential_id=resumed_credential_id,
            backend_selector=backend_selector,
        )
        secret = self._secret_backend.get(KEYRING_SERVICE, summary.id)
        if secret is None:
            raise CredentialError(f"Credential '{summary.id}' needs reconnection.")
        return ResolvedCredential(summary=summary, secret=secret)

    def remove(self, credential_id: str) -> None:
        """Remove both the catalog reference and its matching keyring value."""
        catalog = self._read_catalog()
        remaining = tuple(
            summary for summary in catalog.credentials if summary.id != credential_id
        )
        if len(remaining) == len(catalog.credentials):
            raise CredentialError(f"Credential '{credential_id}' does not exist.")
        self._write_catalog(CredentialCatalog(credentials=remaining))
        try:
            self._secret_backend.delete(KEYRING_SERVICE, credential_id)
        except CredentialError:
            self._write_catalog(catalog)
            raise

    def __iter__(self) -> Iterator[CredentialSummary]:
        """Iterate only durable secret-free credential summaries."""
        return iter(self._read_catalog().credentials)

    def _select_summary(
        self,
        selector: CredentialSelector,
        *,
        resumed_credential_id: str | None,
        backend_selector: CredentialSelector | None,
    ) -> CredentialSummary:
        candidates = self._usable_candidates(selector.provider)
        explicit = self._filter_candidates(candidates, selector)
        if selector.credential_id is not None or selector.label is not None:
            return self._one_candidate(explicit, selector.provider)
        resumed = self._by_id(candidates, resumed_credential_id)
        if resumed is not None:
            return resumed
        if backend_selector is not None:
            self._validate_backend_selector(selector.provider, backend_selector)
            selected = self._filter_candidates(candidates, backend_selector)
            if selected:
                return self._one_candidate(selected, selector.provider)
        return self._one_candidate(candidates, selector.provider)

    def _usable_candidates(self, provider: str) -> list[CredentialSummary]:
        return [
            summary
            for summary in self._read_catalog().credentials
            if summary.provider == provider
            and self._secret_backend.get(KEYRING_SERVICE, summary.id) is not None
        ]

    @staticmethod
    def _filter_candidates(
        candidates: list[CredentialSummary], selector: CredentialSelector
    ) -> list[CredentialSummary]:
        if selector.credential_id is not None:
            return [item for item in candidates if item.id == selector.credential_id]
        if selector.label is not None:
            return [item for item in candidates if item.label == selector.label]
        return candidates

    @staticmethod
    def _by_id(
        candidates: list[CredentialSummary], credential_id: str | None
    ) -> CredentialSummary | None:
        return next((item for item in candidates if item.id == credential_id), None)

    @staticmethod
    def _validate_backend_selector(provider: str, selector: CredentialSelector) -> None:
        if selector.provider != provider:
            raise CredentialError("A backend selector cannot change provider.")

    @staticmethod
    def _one_candidate(
        candidates: list[CredentialSummary], provider: str
    ) -> CredentialSummary:
        if not candidates:
            raise CredentialError(f"No usable credential exists for '{provider}'.")
        if len(candidates) > 1:
            raise CredentialAmbiguityError(
                f"More than one credential matches '{provider}'; choose one explicitly."
            )
        return candidates[0]

    def _read_catalog(self) -> CredentialCatalog:
        if not self._catalog_path.is_file():
            return CredentialCatalog()
        try:
            return CredentialCatalog.model_validate_json(self._catalog_path.read_text())
        except (OSError, ValidationError, ValueError) as error:
            raise CredentialError(
                "Credential catalog is unreadable or invalid."
            ) from error

    def _write_catalog(self, catalog: CredentialCatalog) -> None:
        self._catalog_path.parent.mkdir(parents=True, exist_ok=True)
        temporary_path = self._write_temporary_catalog(catalog)
        os.replace(temporary_path, self._catalog_path)

    def _write_temporary_catalog(self, catalog: CredentialCatalog) -> Path:
        with tempfile.NamedTemporaryFile(
            mode="w",
            encoding="utf-8",
            dir=self._catalog_path.parent,
            prefix=".credentials-",
            suffix=".json",
            delete=False,
        ) as temporary_file:
            temporary_file.write(catalog.model_dump_json(indent=2))
            temporary_file.flush()
            os.fsync(temporary_file.fileno())
            return Path(temporary_file.name)


def environment_credentials(
    environment: Mapping[str, str],
) -> Iterator[ResolvedCredential]:
    """Yield provider API keys from the environment without persisting them."""
    for variable, provider in ENVIRONMENT_CREDENTIALS:
        secret = environment.get(variable)
        if secret:
            summary = CredentialSummary(
                id=f"environment:{variable}",
                provider=provider,
                label=variable,
                persistent=False,
            )
            yield ResolvedCredential(summary=summary, secret=secret)
