"""Credential storage and resolution (plan section 09).

Secret material lives in the OS keyring; only non-secret metadata reaches
disk. Resolution order for a selector is the preferred credential, then
any other usable credential for that provider, then the backend is
reported unavailable - so a revoked grant degrades one backend rather
than the run.
"""

from __future__ import annotations

from collections.abc import Iterator

from harness.auth.credential import Credential, CredentialSelector


class CredentialStore:
    """The set of connected credentials."""

    def resolve(self, selector: CredentialSelector) -> Credential:
        """Return the credential a backend should use.

        Raises:
            CredentialError: No usable credential exists for the provider.
        """
        raise NotImplementedError("phase 1.5")

    def add(self, credential: Credential) -> None:
        """Store a credential, secret material going to the keyring."""
        raise NotImplementedError("phase 1.5")

    def remove(self, credential_id: str) -> None:
        """Forget a credential and delete its keyring entry."""
        raise NotImplementedError("phase 1.5")

    def __iter__(self) -> Iterator[Credential]:
        """Iterate stored credentials without materialising secret fields."""
        raise NotImplementedError("phase 1.5")
