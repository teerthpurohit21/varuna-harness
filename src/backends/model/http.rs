//! One request and its credential, carried by our own HTTP client under `opencode-ai`.
//!
//! The library builds the request and reads the answer. It never holds a key, and it cannot send
//! anything twice: retries, fallback and escalation belong to the engine.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use opencode_ai as ai;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_ENCODING, HeaderName, HeaderValue};
use reqwest::{Client, Response, Url, redirect};
use tokio::time::{Instant, timeout};

use super::answer::{self, Answer};
use super::failure::{Detail, Failures, bounded_body, lock};
use super::wire::{self, End, Seen};
use crate::auth::{Candidate, Credential, CredentialSummary, Secret};
use crate::protocol::EventStream;
use crate::{BackendErrorKind, Error, Result};

const CONNECT: Duration = Duration::from_secs(10);
const MINUTE: Duration = Duration::from_secs(60);
/// The ChatGPT endpoint refuses a plain request of more than about 1 MiB. opencode packs these too:
/// `packages/core/src/plugin/provider/chatgpt.ts`.
const ZSTD_LEVEL: i32 = 3;

/// Where the user knows that a key travels unprotected. For the whole program, so that a new chat, another
/// model or a helper does not say it again.
static EXPOSED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// How long to wait, so that a dead provider is noticed and a slow one is not cut off.
#[derive(Clone, Copy)]
pub(super) struct Limits {
    /// Until the answer begins.
    pub(super) first: Duration,
    /// Between bytes once it has begun.
    pub(super) stall: Duration,
    /// For the whole answer. Keep-alive bytes hold off the other two, but not this one.
    pub(super) whole: Duration,
}

impl Limits {
    fn of(url: &str) -> Self {
        // A model on this network may first load from disk, then read a long prompt slowly.
        let (first, whole) = if self_hosted(url) { (30, 240) } else { (5, 60) };
        Self {
            first: first * MINUTE,
            stall: 5 * MINUTE,
            whole: whole * MINUTE,
        }
    }
}

pub(super) fn client(stall: Duration, local: bool) -> Result<Client> {
    let builder = Client::builder()
        .user_agent(concat!("varuna/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(CONNECT)
        .read_timeout(stall)
        // Following a redirect would forward `x-api-key` to another host.
        .redirect(redirect::Policy::none());
    let builder = if local { builder.no_proxy() } else { builder };
    builder
        .build()
        .map_err(|error| Error::Other(format!("Could not start the HTTP client: {error}")))
}

pub(super) fn is_loopback(url: &str) -> bool {
    Url::parse(url)
        .is_ok_and(|url| matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
}

/// What the user hears, once for each address, before a key goes to one where others can read it.
pub(crate) fn exposed(key: &str, base: &str) -> Option<String> {
    let url = Url::parse(base).ok()?;
    if url.scheme() != "http" || is_loopback(base) {
        return None;
    }
    // Without a name and a password that the address may hold.
    let port = url.port().map(|port| format!(":{port}"));
    let place = format!("{}{}", url.host_str()?, port.unwrap_or_default());
    lock(&EXPOSED).insert(place.clone()).then(|| {
        format!(
            "Your key {key} goes to {place} without encryption, so others on the way can read it. If that \
             server also has an https:// address, use that one as its base_url."
        )
    })
}

fn self_hosted(url: &str) -> bool {
    let Ok(url) = Url::parse(url) else {
        return false;
    };
    let host = url
        .host_str()
        .unwrap_or_default()
        .trim_matches(['[', ']'].as_slice());
    match host.parse() {
        Ok(IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private(),
        Ok(IpAddr::V6(ip)) => ip.is_loopback() || ip.is_unique_local(),
        Err(_) => !host.contains('.') || host.ends_with(".local"),
    }
}

pub(super) type Load = fn(CredentialSummary) -> BoxFuture<'static, Result<Secret>>;

pub(super) struct Endpoint {
    client: Client,
    /// Where the credentials belong. Nothing is sent anywhere else.
    pub(super) base: String,
    /// Where a key goes. A login always goes into `authorization`.
    key_header: HeaderName,
    pub(super) limits: Limits,
    credentials: Vec<Mutex<Candidate>>,
    /// Reads a secret, or gets a login's new access token. One lasts an hour, less than a session can.
    pub(super) load: Load,
    /// Why a login could not be used. Told once, when a key takes its place.
    pub(super) lost_login: Mutex<Option<String>>,
    /// The credential that worked last, so a dead one costs one extra round trip, not one per step.
    preferred: AtomicUsize,
    /// The longest answers that credentials with little credit could pay for. `None` after a refusal, until
    /// a shorter one was accepted.
    affordable: Mutex<HashMap<usize, Option<u32>>>,
    failures: Arc<Failures>,
    /// Names this conversation to a ChatGPT plan, so that it finds what it cached.
    session: String,
}

impl Endpoint {
    pub(super) fn new(
        provider: &str,
        base: &str,
        key_header: HeaderName,
        credentials: Vec<Candidate>,
    ) -> Result<Self> {
        let base = base.trim_end_matches('/');
        let local = is_loopback(base);
        let limits = Limits::of(base);
        let failures = Failures::new(provider, local);
        for secret in credentials.iter().filter_map(|held| held.secret.as_ref()) {
            failures.hide(secret);
        }
        Ok(Self {
            client: client(limits.whole, local)?,
            base: base.into(),
            key_header,
            limits,
            credentials: credentials.into_iter().map(Mutex::new).collect(),
            load: |summary| Box::pin(crate::auth::load(summary)),
            lost_login: Mutex::default(),
            preferred: AtomicUsize::new(0),
            affordable: Mutex::default(),
            failures: Arc::new(failures),
            session: uuid::Uuid::new_v4().to_string(),
        })
    }

    /// The credential in use is a login, not a key.
    pub(super) fn on_login(&self) -> bool {
        self.used().is_some_and(|used| used.is_login())
    }

    fn used(&self) -> Option<CredentialSummary> {
        let held = self
            .credentials
            .get(self.preferred.load(Ordering::Relaxed))?;
        Some(lock(held).summary.clone())
    }

    /// The longest answer to ask for, if the credit of the credential in use does not cover every length.
    pub(super) fn affordable(&self) -> Option<u32> {
        let at = self.preferred.load(Ordering::Relaxed);
        *lock(&self.affordable).get(&at)?
    }

    pub(super) fn notice(&self) -> Option<String> {
        let exposed = self.used().and_then(|key| exposed(&key.id, &self.base));
        exposed.or_else(|| self.pays())
    }

    /// A key took over from a login, so from now on the user pays.
    fn pays(&self) -> Option<String> {
        let key = self.used().filter(|used| !used.is_login())?;
        let why = lock(&self.lost_login).take()?;
        Some(format!(
            "Your login could not be used, so {} pays from now on. Reason: {why}",
            key.id
        ))
    }

    async fn credential(&self, at: usize) -> Result<Option<Credential>> {
        let Some(held) = self.credentials.get(at) else {
            return Ok(None);
        };
        let Candidate { summary, secret } = lock(held).clone();
        let secret = match secret.filter(|secret| !secret.expired()) {
            Some(secret) => secret,
            None => {
                let secret = (self.load)(summary.clone()).await?;
                self.failures.hide(&secret);
                lock(held).secret = Some(secret.clone());
                secret
            }
        };
        Ok(Some(Credential { summary, secret }))
    }

    /// Sends the request, moving to the next credential when one is rejected. When all are, the error
    /// is that of the one in use. `ask` builds the request, for a login or for a key, and `max_tokens` is
    /// the length it asks for.
    pub(super) async fn stream(
        &self,
        ask: impl Fn(&str, bool) -> ai::Result<ai::Request>,
        max_tokens: u32,
        answer: Answer,
    ) -> Result<EventStream> {
        let deadline = Instant::now() + self.limits.whole;
        let count = self.credentials.len().max(1);
        let mut at = self.preferred.load(Ordering::Relaxed) % count;
        let mut tried = 0;
        let mut rejected = None;
        loop {
            let attempt = async {
                let credential = self.credential(at).await?;
                let login = credential
                    .as_ref()
                    .is_some_and(|used| used.summary.is_login());
                let request =
                    ask(&self.base, login).map_err(|error| self.failures.library(&error))?;
                self.attempt(request, credential, deadline).await
            };
            let result = timeout(self.limits.first, attempt).await;
            match result
                .unwrap_or_else(|_| Err(self.failures.late("did not answer in", self.limits.first)))
            {
                Err(
                    error @ (Error::Credential(_)
                    | Error::Backend {
                        kind:
                            BackendErrorKind::Auth
                            | BackendErrorKind::NoAccess
                            | BackendErrorKind::Spent,
                        ..
                    }),
                ) => {
                    self.note_lost(at, &error);
                    let first = rejected.take().unwrap_or(error);
                    tried += 1;
                    if tried == count {
                        return Err(first);
                    }
                    rejected = Some(first);
                    at = (at + 1) % count;
                }
                Err(
                    error @ Error::Backend {
                        kind: BackendErrorKind::TooDear,
                        ..
                    },
                ) => {
                    lock(&self.affordable).insert(at, None);
                    return Err(error);
                }
                Err(error) => return Err(error),
                Ok(opened) => {
                    self.preferred.store(at, Ordering::Relaxed);
                    if let Some(most) = lock(&self.affordable).get_mut(&at) {
                        most.get_or_insert(max_tokens);
                    }
                    return Ok(match opened {
                        Opened::Refused(why) => answer::refused(why),
                        Opened::Answer(events, seen) => {
                            answer::events(events, seen, self.failures.clone(), answer)
                        }
                    });
                }
            }
        }
    }

    fn note_lost(&self, at: usize, error: &Error) {
        let held = self.credentials.get(at);
        if held.is_some_and(|held| lock(held).summary.is_login()) {
            *lock(&self.lost_login) = Some(match error {
                Error::Credential(reason) => reason.clone(),
                error => error.to_string(),
            });
        }
    }

    async fn attempt(
        &self,
        request: ai::Request,
        credential: Option<Credential>,
        deadline: Instant,
    ) -> Result<Opened> {
        let seen = Arc::new(Mutex::new(Seen::default()));
        let session = credential
            .as_ref()
            .filter(|used| used.summary.is_login())
            .map(|_| self.session.clone());
        let courier = Courier {
            client: self.client.clone(),
            base: self.base.clone(),
            key_header: self.key_header.clone(),
            credential,
            session,
            limits: self.limits,
            deadline,
            failures: self.failures.clone(),
            seen: seen.clone(),
            sent: AtomicBool::new(false),
        };
        let client = ai::Client::builder().transport(Arc::new(courier)).build();
        let events = match client {
            Ok(client) => client.stream(request).await,
            Err(error) => Err(error),
        };
        let end = lock(&seen).end.take();
        match (events, end) {
            (_, Some(End::Refused(why))) => Ok(Opened::Refused(why)),
            (_, Some(End::Failed(error))) => Err(error),
            (Ok(events), None) => Ok(Opened::Answer(events, seen)),
            (Err(error), None) => Err(self.failures.library(&error)),
        }
    }
}

enum Opened {
    Answer(ai::EventStream, Arc<Mutex<Seen>>),
    Refused(String),
}

/// Carries one request of the library to the provider, and what the provider says back.
struct Courier {
    client: Client,
    base: String,
    key_header: HeaderName,
    credential: Option<Credential>,
    /// On a login: the name of this conversation.
    session: Option<String>,
    limits: Limits,
    deadline: Instant,
    failures: Arc<Failures>,
    seen: Arc<Mutex<Seen>>,
    sent: AtomicBool,
}

impl ai::Transport for Courier {
    fn send(
        &self,
        request: ai::HttpRequest,
    ) -> BoxFuture<'_, std::result::Result<ai::HttpResponse, ai::TransportError>> {
        Box::pin(async move {
            // The library also sends again to resume a broken answer. Only a provider that asked for
            // a second request gets one.
            if self.sent.swap(true, Ordering::Relaxed)
                && !std::mem::take(&mut lock(&self.seen).more)
            {
                return Err(ai::TransportError::new("the answer was not resumed"));
            }
            match self.carry(request).await {
                Ok(response) => Ok(ai::HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: wire::body(
                        response,
                        self.limits,
                        self.deadline,
                        self.failures.clone(),
                        self.seen.clone(),
                    ),
                }),
                Err(end) => {
                    lock(&self.seen).end = Some(end);
                    Err(ai::TransportError::new("the request failed"))
                }
            }
        })
    }
}

impl Courier {
    async fn carry(&self, request: ai::HttpRequest) -> std::result::Result<Response, End> {
        let inside = request.url.strip_prefix(&self.base);
        if !inside.is_some_and(|path| path.starts_with('/')) {
            let why = "the request would have left the provider's own address";
            let error = self
                .failures
                .error(BackendErrorKind::InvalidRequest, why, None);
            return Err(End::Failed(error));
        }
        let mut call = self
            .client
            .post(&request.url)
            .header(ACCEPT, "text/event-stream");
        for (name, value) in &request.headers {
            call = call.header(name, value);
        }
        if let Some(Credential { summary, secret }) = &self.credential {
            let (name, value) = match secret {
                Secret::Key(key) if self.key_header != AUTHORIZATION => {
                    (&self.key_header, key.trim().to_owned())
                }
                secret => (&AUTHORIZATION, format!("Bearer {}", secret.bearer().trim())),
            };
            let mut value = HeaderValue::try_from(value).map_err(|_| {
                let message = format!("credential {} has characters no key contains", summary.id);
                End::Failed(self.failures.error(BackendErrorKind::Auth, &message, None))
            })?;
            value.set_sensitive(true);
            call = call.header(name, value);
        }
        let mut body = request.body.unwrap_or_default();
        if let Some(session) = &self.session {
            for name in ["session-id", "thread-id", "x-client-request-id"] {
                call = call.header(name, session);
            }
            let plain = body.clone();
            let packed =
                tokio::task::spawn_blocking(move || zstd::encode_all(plain.as_ref(), ZSTD_LEVEL));
            // Unpacked, a short request is accepted too.
            if let Ok(Ok(packed)) = packed.await {
                call = call.header(CONTENT_ENCODING, "zstd");
                body = packed.into();
            }
        }
        let response = call
            .body(body)
            .send()
            .await
            .map_err(|error| End::Failed(self.failures.transport(error)))?;
        if !response.status().is_success() {
            return Err(self.failures.response(response).await.into());
        }
        let kind = response
            .headers()
            .get("content-type")
            .and_then(|kind| kind.to_str().ok());
        let kind = kind.unwrap_or_default().to_owned();
        if kind.starts_with("application/json") || kind.starts_with("text/html") {
            let body = bounded_body(response).await;
            let detail = serde_json::from_str(&body)
                .ok()
                .and_then(|body| Detail::parse(&body));
            return Err(match detail {
                Some(detail) => self.failures.event(&detail).into(),
                None => {
                    let why = format!("answered with {kind}, not a stream");
                    End::Failed(self.failures.malformed(&why))
                }
            });
        }
        Ok(response)
    }
}
