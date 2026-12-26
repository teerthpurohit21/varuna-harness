//! Credentials are a set of `{id, provider, value}`. Secrets live in the OS keyring or the environment.

use serde::{Deserialize, Serialize};

use crate::Result;

/// A usable secret. `Debug` never prints it.
#[derive(Clone)]
pub enum Secret {
    Key(String),
    OAuth {
        access: String,
        refresh: Option<String>,
        expires_at: Option<chrono::DateTime<chrono::Utc>>,
    },
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret([REDACTED])")
    }
}

impl Secret {
    /// The value to send to the provider.
    pub fn bearer(&self) -> &str {
        match self {
            Self::Key(key) => key,
            Self::OAuth { access, .. } => access,
        }
    }
}

/// Safe to print and persist.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CredentialSummary {
    pub id: String,
    pub provider: String,
    /// "key" or "oauth".
    pub kind: String,
    pub label: String,
    /// "keyring" or "env:NAME".
    pub source: String,
}

#[derive(Debug, Clone)]
pub struct Credential {
    pub summary: CredentialSummary,
    pub secret: Secret,
}

/// Provider ids that have a well-known environment variable.
pub const ENV_KEYS: &[(&str, &str)] = &[
    ("anthropic", "ANTHROPIC_API_KEY"),
    ("openai", "OPENAI_API_KEY"),
    ("gemini", "GEMINI_API_KEY"),
    ("deepseek", "DEEPSEEK_API_KEY"),
    ("openrouter", "OPENROUTER_API_KEY"),
];

/// Every stored and environment credential, without secrets. Sorted, deterministic.
pub fn list() -> Result<Vec<CredentialSummary>> {
    todo!("group B")
}

/// Usable credentials for a provider in the order to try them: `selector` first when given,
/// then environment, then keyring by label. Refreshes an expired OAuth value; a revoked one is skipped.
/// Empty result is `Error::Credential` naming the exact command that fixes it.
pub async fn resolve(_provider: &str, _selector: Option<&str>) -> Result<Vec<Credential>> {
    todo!("group B")
}

/// Exact secret values currently reachable, for redaction. Never fails.
pub fn known_secrets() -> Vec<String> {
    todo!("group B")
}

/// Save to the OS keyring and the non-secret catalog.
pub fn save(_provider: &str, _label: &str, _secret: Secret) -> Result<CredentialSummary> {
    todo!("group B")
}

pub fn remove(_id: &str) -> Result<()> {
    todo!("group B")
}

/// Cheapest authenticated call that proves the key works.
pub async fn probe(_credential: &Credential) -> Result<()> {
    todo!("group B")
}

/// Browser login where the provider offers a public flow for third-party apps (OpenRouter PKCE).
/// `announce` receives the URL to open.
pub async fn login(_provider: &str, _announce: &(dyn Fn(&str) + Sync)) -> Result<CredentialSummary> {
    todo!("group B")
}
