//! Credentials are a set of `{id, provider, value}`. Secrets live in the OS keyring or the environment.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

mod login;
mod probe;
mod store;

use store::Store;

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

/// How long the user has to finish a browser login. OpenRouter's code lasts ten minutes.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);

fn env_key(provider: &str) -> Option<&'static str> {
    ENV_KEYS
        .iter()
        .find(|(id, _)| *id == provider)
        .map(|(_, name)| *name)
}

/// The end of a credential error: the exact next step.
fn fix(provider: &str) -> String {
    match env_key(provider) {
        Some(name) => format!("run `varuna auth add {provider}` or set {name}"),
        None => format!("run `varuna auth add {provider}`"),
    }
}

/// Every stored and environment credential, without secrets. Sorted, deterministic.
pub fn list() -> Result<Vec<CredentialSummary>> {
    Store::system().list()
}

/// Usable credentials for a provider in the order to try them: `selector` (an id or a label) first
/// when given, then environment, then keyring by label. Refreshes an expired OAuth value; a revoked
/// one is skipped. Empty result is `Error::Credential` naming the exact command that fixes it.
pub async fn resolve(provider: &str, selector: Option<&str>) -> Result<Vec<Credential>> {
    Store::system().resolve(provider, selector).await
}

/// Exact secret values currently reachable, for redaction. Never fails.
pub fn known_secrets() -> Vec<String> {
    Store::system().known_secrets()
}

/// Save to the OS keyring and the non-secret catalog. Replaces the same provider and label.
/// May wait for the user to unlock the keyring.
pub fn save(provider: &str, label: &str, secret: Secret) -> Result<CredentialSummary> {
    Store::system().save(provider, label, secret)
}

pub fn remove(id: &str) -> Result<()> {
    Store::system().remove(id)
}

/// Cheapest authenticated call that proves the key works.
pub async fn probe(credential: &Credential) -> Result<()> {
    probe::probe(credential, None).await
}

/// `probe` against a configured `base_url`: an OpenAI-compatible endpoint or a proxy.
pub async fn probe_at(credential: &Credential, base_url: &str) -> Result<()> {
    probe::probe(credential, Some(base_url)).await
}

/// Browser login where the provider offers a public flow for third-party apps (OpenRouter PKCE).
/// `announce` receives the URL to open.
pub async fn login(provider: &str, announce: &(dyn Fn(&str) + Sync)) -> Result<CredentialSummary> {
    let provider = provider.trim().to_lowercase();
    let agent = match provider.as_str() {
        "openrouter" => {
            return login::openrouter(Store::system(), login::SITE, LOGIN_TIMEOUT, announce).await;
        }
        "anthropic" => ", or use the signed-in `claude` agent",
        "openai" => ", or use the signed-in `codex` agent",
        _ => "",
    };
    Err(Error::Credential(format!(
        "{provider} has no browser login for other apps; {}{agent}",
        fix(&provider)
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_prints_a_secret() {
        let secret = Secret::OAuth {
            access: "sentinel-access".into(),
            refresh: Some("sentinel-refresh".into()),
            expires_at: None,
        };
        assert!(!format!("{secret:?}").contains("sentinel"));
    }

    #[tokio::test]
    async fn subscription_providers_are_sent_to_a_key_or_their_own_agent() {
        let nothing = |_: &str| panic!("no URL may be opened");
        for (provider, agent) in [("anthropic", "`claude`"), ("OpenAI", "`codex`")] {
            let error = login(provider, &nothing).await.unwrap_err();
            assert!(matches!(error, Error::Credential(_)));
            let text = error.to_string();
            assert!(
                text.contains(agent) && text.contains("varuna auth add"),
                "{text}"
            );
        }
        let error = login("groq", &nothing).await.unwrap_err();
        assert!(error.to_string().contains("run `varuna auth add groq`"));
    }
}
