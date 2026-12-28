//! Credentials are a set of `{id, provider, value}`. Secrets live in the OS keyring or the environment.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

mod chatgpt;
mod login;
mod parts;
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
        registration: Option<Registration>,
    },
}

/// What a login needs besides its tokens to be renewed, ended or repeated.
#[derive(Clone, Serialize, Deserialize)]
pub struct Registration {
    /// Issued by the provider to this user's copy of Varuna.
    pub client_id: String,
    /// The provider's own id for the account.
    pub subject: String,
    pub email: Option<String>,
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

    /// With a minute of margin, so a value does not expire on its way to the provider.
    pub fn expired(&self) -> bool {
        matches!(self, Self::OAuth { expires_at: Some(at), .. }
            if *at <= chrono::Utc::now() + chrono::Duration::seconds(60))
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

impl CredentialSummary {
    /// A plan the user signed in to, not a key.
    pub fn is_login(&self) -> bool {
        self.kind == "oauth"
    }
}

#[derive(Debug, Clone)]
pub struct Credential {
    pub summary: CredentialSummary,
    pub secret: Secret,
}

/// A credential whose turn may never come. Its secret is read only then, because that can mean waiting
/// for the user to unlock the keyring.
#[derive(Clone)]
pub struct Candidate {
    pub summary: CredentialSummary,
    /// `None` until it is read with [`load`].
    pub secret: Option<Secret>,
}

/// A provider's credentials in the order to try them.
#[derive(Default)]
pub struct Candidates {
    /// The first one is read and usable.
    pub usable: Vec<Candidate>,
    /// Why a login that came before the first one is left out.
    pub lost_login: Option<String>,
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
        Some(name) if provider == chatgpt::PROVIDER => format!(
            "run `varuna auth login {provider}` for a ChatGPT plan, or `varuna auth add {provider}` \
             for an API key, or set {name}"
        ),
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

/// The same, but only the first one is read and known to be usable.
pub async fn candidates(provider: &str, selector: Option<&str>) -> Result<Candidates> {
    Store::system().candidates(provider, selector).await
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

/// The secret of a saved credential, renewed first if it is a login whose access ran out.
pub async fn load(summary: CredentialSummary) -> Result<Secret> {
    let loaded = Store::system().load(&summary).await;
    loaded.map_err(|error| match error {
        Error::Credential(reason) => Error::Credential(format!(
            "{}: {reason}; {}",
            summary.id,
            fix(&summary.provider)
        )),
        other => other,
    })
}

/// Forgets a credential, after signing a ChatGPT login out at OpenAI. Returns what is left for the
/// user to do when OpenAI did not confirm that.
pub async fn remove(id: &str) -> Result<Option<&'static str>> {
    remove_from(Store::system(), chatgpt::SITE, id).await
}

async fn remove_from(store: &Arc<Store>, site: &str, id: &str) -> Result<Option<&'static str>> {
    let signed_out = id != chatgpt::ID || chatgpt::sign_out(store, site).await;
    let (store, id) = (store.clone(), id.to_owned());
    store::blocking(move || store.remove(&id)).await?;
    Ok((!signed_out).then_some(
        "OpenAI did not confirm the sign-out. To be sure, disconnect Varuna in ChatGPT's settings.",
    ))
}

/// Cheapest authenticated call that proves the key works.
pub async fn probe(credential: &Credential) -> Result<()> {
    probe::probe(credential, None).await
}

/// `probe` against a configured `base_url`: an OpenAI-compatible endpoint or a proxy.
pub async fn probe_at(credential: &Credential, base_url: &str) -> Result<()> {
    probe::probe(credential, Some(base_url)).await
}

/// Browser login where the provider offers a public flow for third-party apps: OpenRouter, and
/// OpenAI for using a ChatGPT plan.
/// `announce` receives the URL to open.
pub async fn login(provider: &str, announce: &(dyn Fn(&str) + Sync)) -> Result<CredentialSummary> {
    let provider = provider.trim().to_lowercase();
    let agent = match provider.as_str() {
        "openrouter" => {
            return login::openrouter(Store::system(), login::SITE, LOGIN_TIMEOUT, announce).await;
        }
        chatgpt::PROVIDER => {
            return chatgpt::login(Store::system(), chatgpt::SITE, LOGIN_TIMEOUT, announce).await;
        }
        "anthropic" => ", or use the signed-in `claude` agent",
        _ => "",
    };
    Err(Error::Credential(format!(
        "Varuna has no browser login for {provider}; {}{agent}",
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
            registration: None,
        };
        assert!(!format!("{secret:?}").contains("sentinel"));
    }

    #[tokio::test]
    async fn a_provider_without_a_login_is_sent_to_a_key_or_its_own_agent() {
        let nothing = |_: &str| panic!("no URL may be opened");
        let error = login("Anthropic", &nothing).await.unwrap_err();
        assert!(matches!(error, Error::Credential(_)));
        let text = error.to_string();
        assert!(
            text.contains("`claude`") && text.contains("varuna auth add"),
            "{text}"
        );
        let error = login("groq", &nothing).await.unwrap_err();
        assert!(error.to_string().contains("run `varuna auth add groq`"));
    }
}
