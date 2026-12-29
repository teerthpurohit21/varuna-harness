//! The credential set: a secret-free catalog on disk, values in the OS keyring or the environment.

use std::collections::{BTreeSet, HashMap};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

use super::parts::Parts;
use super::providers::PROVIDERS;
use super::{
    Candidate, Candidates, Credential, CredentialSummary, Registration, Secret, chatgpt, fix,
};
use crate::{BackendErrorKind, Error, Result};

const SERVICE: &str = "varuna";
const CATALOG: &str = "credentials.json";
const LOCK: &str = "credentials.lock";
const HOST: &str = "host-id";
/// Long enough to type an unlock password.
const KEYRING_TIMEOUT: Duration = Duration::from_secs(60);
const KNOWN_SECRETS_WAIT: Duration = Duration::from_secs(2);
const REFRESH_TIMEOUT: Duration = Duration::from_secs(30);
/// Placeholder keys such as `none` or `dummy` would redact ordinary words.
const MIN_REDACTED_LEN: usize = 8;

/// Secret storage by credential id. `get` is `None` when nothing is stored; `delete` of nothing is fine.
pub(super) trait SecretBackend: Send + Sync {
    fn get(&self, id: &str) -> Result<Option<String>>;
    fn set(&self, id: &str, value: &str) -> Result<()>;
    fn delete(&self, id: &str) -> Result<()>;
}

struct Keyring;

/// The keychain, the Credential Manager or the Secret Service. All three name an entry by service and
/// user, as `keyring` 3 did, so what older versions of Varuna saved is still found.
fn os_store() -> keyring_core::Result<Arc<keyring_core::CredentialStore>> {
    #[cfg(target_os = "macos")]
    return Ok(apple_native_keyring_store::keychain::Store::new()?);
    #[cfg(windows)]
    return Ok(windows_native_keyring_store::Store::new()?);
    #[cfg(not(any(target_os = "macos", windows)))]
    Ok(zbus_secret_service_keyring_store::Store::new()?)
}

impl Keyring {
    /// On its own thread: the crate blocks on a private tokio runtime, which panics inside ours,
    /// and an unlock prompt nobody answers would block for ever.
    fn run<T: Send + 'static>(
        id: &str,
        call: impl FnOnce(keyring_core::Entry) -> keyring_core::Result<T> + Send + 'static,
    ) -> Result<Option<T>> {
        let id = id.to_owned();
        let (send, receive) = mpsc::channel();
        std::thread::Builder::new().spawn(move || {
            let entry = os_store().and_then(|store| store.build(SERVICE, &id, None));
            let _ = send.send(entry.and_then(call));
        })?;
        match receive.recv_timeout(KEYRING_TIMEOUT) {
            Ok(Ok(value)) => Ok(Some(value)),
            Ok(Err(keyring_core::Error::NoEntry)) => Ok(None),
            Ok(Err(error)) => Err(Error::Credential(format!("the OS keyring failed: {error}"))),
            Err(_) => Err(Error::Credential(
                "the OS keyring did not answer; unlock it".into(),
            )),
        }
    }
}

impl SecretBackend for Keyring {
    fn get(&self, id: &str) -> Result<Option<String>> {
        Self::run(id, |entry| entry.get_password())
    }

    fn set(&self, id: &str, value: &str) -> Result<()> {
        let value = value.to_owned();
        Self::run(id, move |entry| entry.set_password(&value)).map(drop)
    }

    fn delete(&self, id: &str) -> Result<()> {
        Self::run(id, |entry| entry.delete_credential()).map(drop)
    }
}

type Env = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;
/// `(provider, expired value)` to the next `Secret::OAuth`, which must carry the next refresh token.
/// `Error::Credential` means the provider will never renew this one again.
type Refresh = Box<dyn Fn(String, Secret) -> BoxFuture<'static, Result<Secret>> + Send + Sync>;

pub(super) struct Store {
    dir: PathBuf,
    secrets: Box<dyn SecretBackend>,
    env: Env,
    refresh: Refresh,
    /// Every value this process has read or written, by credential id. An id is present once a read
    /// was tried, so redaction asks the keyring for each credential at most once.
    seen: Mutex<HashMap<String, BTreeSet<String>>>,
    /// A second caller waits for the first read instead of returning a list without its values.
    reading: Mutex<()>,
}

impl Store {
    pub fn system() -> &'static Arc<Store> {
        static STORE: LazyLock<Arc<Store>> = LazyLock::new(|| {
            Arc::new(Store {
                dir: crate::config::user_data_dir(),
                secrets: if cfg!(windows) {
                    Box::new(Parts(Keyring))
                } else {
                    Box::new(Keyring)
                },
                env: Box::new(|name| std::env::var(name).ok()),
                // OpenRouter's login returns a plain key, so only OpenAI's has anything to renew.
                refresh: Box::new(|provider, old| {
                    Box::pin(async move {
                        match provider.as_str() {
                            chatgpt::PROVIDER => chatgpt::refresh(chatgpt::SITE, old).await,
                            _ => Err(Error::Credential("the sign-in expired".into())),
                        }
                    })
                }),
                seen: Mutex::default(),
                reading: Mutex::default(),
            })
        });
        &STORE
    }

    pub fn list(&self) -> Result<Vec<CredentialSummary>> {
        let mut all = self.catalog()?;
        all.extend(
            self.environment()
                .into_iter()
                .map(|credential| credential.summary),
        );
        all.sort_by(|a, b| (&a.provider, &a.id).cmp(&(&b.provider, &b.id)));
        Ok(all)
    }

    pub async fn resolve(
        self: &Arc<Self>,
        provider: &str,
        selector: Option<&str>,
    ) -> Result<Vec<Credential>> {
        let found = self.candidates(provider, selector).await?;
        let mut usable = Vec::new();
        let unrenewed = usize::from(found.unrenewed.is_some());
        for candidate in found.usable.into_iter().skip(unrenewed) {
            // At least one is told about, so another that is not usable can be left out.
            if let Ok(secret) = self.secret(&candidate).await {
                let summary = candidate.summary;
                usable.push(Credential { summary, secret });
            }
        }
        match found.unrenewed {
            Some(error) if usable.is_empty() => Err(error),
            _ => Ok(usable),
        }
    }

    pub async fn candidates(
        self: &Arc<Self>,
        provider: &str,
        selector: Option<&str>,
    ) -> Result<Candidates> {
        let provider = provider.trim().to_lowercase();
        let environment = self.environment();
        let stored = match self.catalog() {
            // A damaged catalog must not take a working environment key down with it.
            Err(error) if !environment.iter().any(|c| c.summary.provider == provider) => {
                return Err(error);
            }
            catalog => catalog.unwrap_or_default(),
        };
        let mut order: Vec<Candidate> = environment
            .into_iter()
            .map(|credential| Candidate {
                summary: credential.summary,
                secret: Some(credential.secret),
            })
            .chain(stored.into_iter().map(|summary| Candidate {
                summary,
                secret: None,
            }))
            .filter(|candidate| candidate.summary.provider == provider)
            .collect();
        order.sort_by_key(|Candidate { summary, secret }| {
            let selected = selector.is_some_and(|s| s == summary.id || s == summary.label);
            (!selected, secret.is_none(), summary.label.clone())
        });

        let mut order = order.into_iter();
        let mut problems = Vec::new();
        let mut lost_login = None;
        while let Some(mut first) = order.next() {
            match self.secret(&first).await {
                Ok(secret) => {
                    first.secret = Some(secret);
                    return Ok(Candidates {
                        usable: std::iter::once(first).chain(order).collect(),
                        unrenewed: None,
                        lost_login,
                    });
                }
                // This passes, and says nothing against the login itself.
                Err(
                    error @ Error::Backend {
                        kind:
                            BackendErrorKind::Offline
                            | BackendErrorKind::Transport
                            | BackendErrorKind::Timeout
                            | BackendErrorKind::RateLimit,
                        ..
                    },
                ) => {
                    return Ok(Candidates {
                        usable: std::iter::once(first).chain(order).collect(),
                        unrenewed: Some(error),
                        lost_login,
                    });
                }
                Err(error) => {
                    let reason = match error {
                        Error::Credential(reason) => reason,
                        error => error.to_string(),
                    };
                    let problem = format!("{}: {reason}", first.summary.id);
                    if first.summary.is_login() {
                        lost_login.get_or_insert_with(|| problem.clone());
                    }
                    problems.push(problem);
                }
            }
        }
        let detail = match problems.is_empty() {
            true => String::new(),
            false => format!(" ({})", problems.join("; ")),
        };
        Err(Error::Credential(format!(
            "no usable {provider} credential{detail}; {}",
            fix(&provider)
        )))
    }

    async fn secret(self: &Arc<Self>, candidate: &Candidate) -> Result<Secret> {
        match &candidate.secret {
            Some(secret) => Ok(secret.clone()),
            None => self.load(&candidate.summary).await,
        }
    }

    pub fn known_secrets(self: &Arc<Self>) -> Vec<String> {
        let _reading = self.reading.lock().unwrap_or_else(PoisonError::into_inner);
        let unread: Vec<_> = {
            let mut seen = self.seen();
            let mut stored = self.catalog().unwrap_or_default();
            stored.retain(|summary| !seen.contains_key(&summary.id));
            seen.extend(
                stored
                    .iter()
                    .map(|summary| (summary.id.clone(), BTreeSet::new())),
            );
            stored
        };
        if !unread.is_empty() {
            let store = self.clone();
            let (done, wait) = mpsc::channel::<()>();
            // A locked keyring may prompt. Do not wait for the user; a late answer counts next time.
            let reader = std::thread::Builder::new().spawn(move || {
                for summary in &unread {
                    let _ = store.read(summary);
                }
                drop(done);
            });
            if reader.is_ok() {
                let _ = wait.recv_timeout(KNOWN_SECRETS_WAIT);
            }
        }
        let mut all: BTreeSet<String> = self.seen().values().flatten().cloned().collect();
        all.extend(
            self.environment()
                .iter()
                .map(|credential| credential.secret.bearer().into()),
        );
        all.into_iter()
            .filter(|value| value.len() >= MIN_REDACTED_LEN)
            .collect()
    }

    /// Adds the credential, or replaces the one with the same provider and label.
    pub fn save(&self, provider: &str, label: &str, secret: Secret) -> Result<CredentialSummary> {
        let provider = provider.trim().to_lowercase();
        let label = match label.trim() {
            "" => "default",
            label => label,
        };
        let plain = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
        if provider.is_empty() || !provider.chars().all(plain) {
            return Err(Error::Other(
                "a provider id has only letters, digits, `-`, `_` and `.`, such as `openai`".into(),
            ));
        }
        let secret = tidy(secret)?;
        if label.chars().any(char::is_control) || label.contains(secret.bearer()) {
            return Err(Error::Other(
                "the label must be a short name such as `work`, never the key itself".into(),
            ));
        }
        let summary = CredentialSummary {
            id: format!("{provider}/{label}"),
            kind: match secret {
                Secret::Key(_) => "key".into(),
                Secret::OAuth { .. } => "oauth".into(),
            },
            label: label.into(),
            source: "keyring".into(),
            provider,
        };

        let _lock = self.lock()?;
        let mut entries = self.catalog()?;
        let not_saved = |error| not_saved(&summary.provider, summary.is_login(), &error);
        let previous = self.secrets.get(&summary.id).map_err(not_saved)?;
        self.secrets
            .set(&summary.id, &encode(&secret)?)
            .map_err(not_saved)?;
        entries.retain(|entry| entry.id != summary.id);
        entries.push(summary.clone());
        if let Err(error) = self.write_catalog(&entries) {
            // Best effort: the write error is the one the user has to fix.
            let _ = match previous {
                Some(value) => self.secrets.set(&summary.id, &value),
                None => self.secrets.delete(&summary.id),
            };
            return Err(error);
        }
        self.note(&summary.id, &secret);
        Ok(summary)
    }

    /// An error that says how to go on when no key could be saved under this id.
    pub fn keyring_ready(&self, provider: &str, id: &str) -> Result<()> {
        let value = self.secrets.get(id);
        value.map_err(|error| not_saved(provider, false, &error))?;
        Ok(())
    }

    /// The value of a saved login as it is, expired or not. `None` when there is none.
    pub fn login(&self, provider: &str, id: &str) -> Result<Option<Secret>> {
        let value = self.secrets.get(id);
        let value = value.map_err(|error| not_saved(provider, true, &error))?;
        // One that cannot be read is as good as none: signing in again replaces it.
        Ok(value.and_then(|value| decode("oauth", value).ok()))
    }

    /// An opaque name for this installation, made once and kept.
    pub fn host_id(&self) -> Result<String> {
        let _lock = self.lock()?;
        let path = self.dir.join(HOST);
        match std::fs::read_to_string(&path) {
            Ok(id) if !id.trim().is_empty() => return Ok(id.trim().into()),
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        let id = format!("urn:uuid:{}", uuid::Uuid::new_v4());
        self.write(HOST, id.as_bytes())?;
        Ok(id)
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        if let Some(name) = id.strip_prefix("env:") {
            return Err(Error::Other(format!(
                "{id} comes from the environment; unset {name} in your shell to remove it"
            )));
        }
        let _lock = self.lock()?;
        let mut entries = self.catalog()?;
        let before = entries.len();
        entries.retain(|entry| entry.id != id);
        if entries.len() == before {
            return Err(Error::Other(format!(
                "there is no saved credential `{id}`; `varuna auth list` shows the ids"
            )));
        }
        // Secret first: a failure leaves the entry visible, so the user can try again.
        self.secrets.delete(id)?;
        self.write_catalog(&entries)
    }

    fn environment(&self) -> Vec<Credential> {
        let names = PROVIDERS
            .iter()
            .flat_map(|provider| provider.env.iter().map(|name| (provider.id, *name)));
        let found = names.filter_map(|(provider, name)| {
            let value = (self.env)(name)?.trim().to_owned();
            (!value.is_empty()).then(|| Credential {
                summary: CredentialSummary {
                    id: format!("env:{name}"),
                    provider: provider.into(),
                    kind: "key".into(),
                    label: name.into(),
                    source: format!("env:{name}"),
                },
                secret: Secret::Key(value),
            })
        });
        found.collect()
    }

    fn catalog(&self) -> Result<Vec<CredentialSummary>> {
        let path = self.dir.join(CATALOG);
        let text = match std::fs::read(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            text => text.map_err(|error| {
                Error::Other(format!("cannot read {}: {error}", path.display()))
            })?,
        };
        serde_json::from_slice(&text).map_err(|_| {
            Error::Credential(format!(
                "the credential list {} is damaged; delete it and add your credentials again",
                path.display()
            ))
        })
    }

    fn write_catalog(&self, entries: &[CredentialSummary]) -> Result<()> {
        self.write(CATALOG, &serde_json::to_vec_pretty(entries)?)
    }

    fn write(&self, name: &str, content: &[u8]) -> Result<()> {
        // Created 0600, in the same directory so the rename is atomic.
        let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
        file.write_all(content)?;
        file.as_file().sync_all()?;
        file.persist(self.dir.join(name))
            .map_err(|error| error.error)?;
        Ok(())
    }

    /// Held until the file is dropped. Excludes other processes and other callers in this one.
    fn lock(&self) -> Result<std::fs::File> {
        let open = || {
            std::fs::create_dir_all(&self.dir)?;
            let file = std::fs::File::create(self.dir.join(LOCK))?;
            file.lock()?;
            Ok(file)
        };
        open().map_err(|error: std::io::Error| {
            Error::Other(format!("cannot write to {}: {error}", self.dir.display()))
        })
    }

    fn read(&self, summary: &CredentialSummary) -> Result<Secret> {
        let value = self
            .secrets
            .get(&summary.id)?
            .ok_or_else(|| Error::Credential("its secret is no longer in the OS keyring".into()))?;
        let secret = decode(&summary.kind, value)?;
        self.note(&summary.id, &secret);
        Ok(secret)
    }

    /// The value of a saved credential, renewed first if it expired.
    pub async fn load(self: &Arc<Self>, summary: &CredentialSummary) -> Result<Secret> {
        let secret = self.current(summary).await?;
        if !secret.expired() {
            return Ok(secret);
        }
        let (store, summary) = (self.clone(), summary.clone());
        // Its own task: a caller that gives up now must not lose the refresh token about to replace
        // the used one.
        let renewal = tokio::spawn(async move { store.renew(&summary).await });
        let stopped = |error| Error::Other(format!("renewing the sign-in stopped early: {error}"));
        renewal.await.map_err(stopped)?
    }

    async fn current(self: &Arc<Self>, summary: &CredentialSummary) -> Result<Secret> {
        let (store, summary) = (self.clone(), summary.clone());
        blocking(move || store.read(&summary)).await
    }

    async fn renew(self: &Arc<Self>, summary: &CredentialSummary) -> Result<Secret> {
        let store = self.clone();
        let _lock = blocking(move || store.lock()).await?;
        // Whoever held the lock before us may have refreshed it already.
        let secret = self.current(summary).await?;
        if !secret.expired() {
            return Ok(secret);
        }
        if !matches!(&secret, Secret::OAuth { refresh, .. } if refresh.is_some()) {
            return Err(Error::Credential("the sign-in expired".into()));
        }
        let keep = |secret: &Secret| {
            let (store, id, value) = (self.clone(), summary.id.clone(), encode(secret));
            blocking(move || store.secrets.set(&id, &value?))
        };
        let renewed = (self.refresh)(summary.provider.clone(), secret.clone());
        let renewed = tokio::time::timeout(REFRESH_TIMEOUT, renewed).await;
        let fresh = match renewed {
            Err(_) => {
                let message = "renewing the sign-in timed out; try again";
                let kind = BackendErrorKind::Timeout;
                return Err(Error::backend(&summary.provider, kind, message));
            }
            Ok(Err(error @ Error::Credential(_))) => {
                // Not asked again with a dead token. The rest is what signing in again needs.
                let mut ended = secret;
                if let Secret::OAuth { refresh, .. } = &mut ended {
                    *refresh = None;
                }
                keep(&ended).await?;
                return Err(error);
            }
            Ok(renewed) => renewed?,
        };
        self.note(&summary.id, &fresh);
        keep(&fresh).await?;
        Ok(fresh)
    }

    fn note(&self, id: &str, secret: &Secret) {
        let mut seen = self.seen();
        let values = seen.entry(id.into()).or_default();
        values.insert(secret.bearer().into());
        if let Secret::OAuth {
            refresh: Some(refresh),
            ..
        } = secret
        {
            values.insert(refresh.clone());
        }
    }

    fn seen(&self) -> MutexGuard<'_, HashMap<String, BTreeSet<String>>> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(super) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result,
        Err(error) => Err(Error::Other(format!(
            "credential work stopped early: {error}"
        ))),
    }
}

#[cfg(target_os = "macos")]
const KEYRING_HELP: &str = "Unlock your login keychain in Keychain Access";
#[cfg(windows)]
const KEYRING_HELP: &str = "Look whether the Credential Manager of Windows opens";
#[cfg(not(any(target_os = "macos", windows)))]
const KEYRING_HELP: &str = "Install GNOME Keyring or KWallet if you have neither, and unlock it";

/// What is missing and what helps. `login` when it was for a plan, and not for a key.
fn not_saved(provider: &str, login: bool, error: &Error) -> Error {
    let reason = match error {
        Error::Credential(reason) => reason.clone(),
        other => other.to_string(),
    };
    let instead = match super::env_key(provider) {
        // Whoever wants to use a plan does not want to pay for a key as well without knowing.
        Some(name) if login => format!(
            ". Without it only an API key in {name} works, which is billed by use and is not part of \
             your plan"
        ),
        Some(name) => format!(". Or set {name} in your environment, which needs none of this"),
        None => String::new(),
    };
    Error::Unsaved(format!(
        "nothing was saved: {reason}. Varuna keeps keys and sign-ins only there, never in a file. \
         {KEYRING_HELP}, then try again{instead}"
    ))
}

/// Trims pasted whitespace and refuses what cannot travel in a header.
fn tidy(secret: Secret) -> Result<Secret> {
    let token = |value: String| {
        let value = value.trim();
        if value.is_empty() || !value.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(Error::Other(
                "the key is empty or has spaces or other characters a key cannot have; copy it again"
                    .into(),
            ));
        }
        Ok(value.to_owned())
    };
    Ok(match secret {
        Secret::Key(key) => Secret::Key(token(key)?),
        Secret::OAuth {
            access,
            refresh,
            expires_at,
            registration,
        } => Secret::OAuth {
            access: token(access)?,
            refresh: refresh.map(token).transpose()?,
            expires_at,
            registration,
        },
    })
}

/// How an OAuth value is kept in the keyring. A key is kept as it is.
#[derive(Serialize, Deserialize)]
struct StoredOAuth {
    access: String,
    refresh: Option<String>,
    expires_at: Option<DateTime<Utc>>,
    #[serde(default)]
    registration: Option<Registration>,
}

fn encode(secret: &Secret) -> Result<String> {
    match secret.clone() {
        Secret::Key(key) => Ok(key),
        Secret::OAuth {
            access,
            refresh,
            expires_at,
            registration,
        } => Ok(serde_json::to_string(&StoredOAuth {
            access,
            refresh,
            expires_at,
            registration,
        })?),
    }
}

fn decode(kind: &str, value: String) -> Result<Secret> {
    if kind != "oauth" {
        return Ok(Secret::Key(value));
    }
    // The parser's own message could quote the secret.
    let StoredOAuth {
        access,
        refresh,
        expires_at,
        registration,
    } = serde_json::from_str(&value)
        .map_err(|_| Error::Credential("its stored value is damaged".into()))?;
    Ok(Secret::OAuth {
        access,
        refresh,
        expires_at,
        registration,
    })
}

#[cfg(test)]
#[path = "store_tests.rs"]
pub(super) mod tests;
