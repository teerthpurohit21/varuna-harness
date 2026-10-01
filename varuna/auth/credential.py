"""Secret-free credential records and adapter-bound resolved values."""

from __future__ import annotations

from typing import Literal

from pydantic import BaseModel, ConfigDict, Field, SecretStr

CredentialKind = Literal["api_key"]


class CredentialSummary(BaseModel):
    """Persistent credential metadata that is safe to serialize and display."""

    model_config = ConfigDict(frozen=True, hide_input_in_errors=True)

    id: str = Field(min_length=1)
    provider: str = Field(min_length=1)
    kind: CredentialKind = "api_key"
    label: str | None = None
    persistent: bool = True


class CredentialInput(BaseModel):
    """Secret-bearing input accepted only at the credential-store boundary."""

    model_config = ConfigDict(frozen=True, hide_input_in_errors=True)

    id: str = Field(min_length=1)
    provider: str = Field(min_length=1)
    secret: SecretStr
    label: str | None = None
    kind: CredentialKind = "api_key"

    def summary(self, *, persistent: bool = True) -> CredentialSummary:
        """Create the durable, secret-free metadata record."""
        return CredentialSummary(
            id=self.id,
            provider=self.provider,
            kind=self.kind,
            label=self.label,
            persistent=persistent,
        )


class ResolvedCredential(BaseModel):
    """A credential value released only to an authenticated provider adapter."""

    model_config = ConfigDict(frozen=True, hide_input_in_errors=True)

    summary: CredentialSummary
    secret: SecretStr


class CredentialSelector(BaseModel):
    """A backend's non-secret selection request."""

    model_config = ConfigDict(frozen=True, hide_input_in_errors=True)

    provider: str = Field(min_length=1)
    credential_id: str | None = None
    label: str | None = None
