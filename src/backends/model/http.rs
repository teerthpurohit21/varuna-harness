//! One request, credential fallback, typed failures, and the bytes-to-events loop.

use std::collections::VecDeque;
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use reqwest::header::{HeaderMap, HeaderValue};
use reqwest::{Client, Response, Url, redirect};
use serde_json::Value;
use tokio::time::{Instant, timeout, timeout_at};

use super::sse::Sse;
use super::{phrases, responses};
use crate::auth::{Candidate, Credential, CredentialSummary, Secret};
use crate::protocol::{BackendEvent, EventStream, StopReason};
use crate::redaction::MARKER;
use crate::{BackendErrorKind, Error, Result};

const CONNECT: Duration = Duration::from_secs(10);
const MINUTE: Duration = Duration::from_secs(60);
const MAX_ERROR_BODY: usize = 64 * 1024;
const MAX_MESSAGE: usize = 500;
/// In the codes OpenAI uses for a ChatGPT plan, such as `subscription_sharing_usage_limit_exceeded`.
const PLAN: &str = "subscription_sharing";
const LIMIT: &str = "limit_exceeded";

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

/// Turns every way a provider can fail into a typed error that never contains a credential.
pub(super) struct Failures {
    provider: String,
    secrets: Mutex<Vec<String>>,
    local: bool,
}

/// The parts of a provider's error object that decide what happens next.
#[derive(Default)]
struct Detail {
    message: String,
    /// Error type, code and status, whichever the provider sends.
    tags: Vec<String>,
    retry_after: Option<Duration>,
}

impl Detail {
    fn parse(body: &Value) -> Option<Self> {
        // Gemini wraps the error in a one-element array. OpenAI's Responses API puts it inside the
        // response, or sends it as the whole event.
        let body = body.get(0).unwrap_or(body);
        let error = [&body["error"], &body["response"]["error"]]
            .into_iter()
            .find(|error| !error.is_null())
            .or_else(|| (body["type"] == "error").then_some(body))?;
        if let Some(message) = error.as_str() {
            return Some(Self {
                message: message.into(),
                ..Self::default()
            });
        }
        let tags = [
            &error["type"],
            &error["code"],
            &error["status"],
            &error["details"]["error_code"],
            &error["metadata"]["error_type"],
        ]
        .into_iter()
        .filter_map(|tag| {
            tag.as_str()
                .map(str::to_owned)
                .or_else(|| Some(tag.as_u64()?.to_string()))
        })
        .chain(
            error
                .to_string()
                .contains("API_KEY_INVALID")
                .then(|| "invalid_api_key".into()),
        )
        // OpenRouter's moderation answers 403, like a bad key, and gives its reasons only here.
        .chain(
            error["metadata"]["reasons"]
                .is_array()
                .then(|| "content_filter".into()),
        )
        // Gemini also sends a retry time of seconds when a whole day's allowance is gone.
        .chain(
            error["details"]
                .to_string()
                .contains("PerDay")
                .then(|| "insufficient_quota".into()),
        )
        .collect();
        let text = |value: &Value| value.as_str().map(str::to_owned);
        let retry_after = error["details"]
            .as_array()
            .into_iter()
            .flatten()
            .find_map(|detail| detail["retryDelay"].as_str())
            .and_then(|delay| seconds(delay.trim_end_matches('s')))
            .or_else(|| Duration::try_from_secs_f64(error["resets_in_seconds"].as_f64()?).ok())
            .or_else(|| {
                let at = text(&error["metadata"]["headers"]["X-RateLimit-Reset"])?;
                until(&at, Utc::now())
            });
        let mut message = text(&error["message"]).unwrap_or_else(|| error.to_string());
        // OpenRouter says only "Provider returned error" and puts the reason here.
        if let Some(raw) = error["metadata"]["raw"].as_str() {
            message = format!("{message}: {raw}");
        }
        // The code, and which part of the request a plan does not allow.
        if let Some(code) = error["code"].as_str().filter(|code| code.starts_with(PLAN)) {
            let part = error["param"].as_str().unwrap_or_default();
            message = format!("{message} ({code} {part}").trim_end().to_owned() + ")";
        }
        Some(Self {
            message,
            tags,
            retry_after,
        })
    }

    fn has(&self, tags: &[&str]) -> bool {
        self.tags.iter().any(|tag| tags.contains(&tag.as_str()))
    }

    /// For an error inside a 200 stream, where only the error object says what went wrong.
    fn status(&self) -> u16 {
        if let Some(status) = self
            .tags
            .iter()
            .find_map(|tag| tag.parse().ok().filter(|code| *code >= 400))
        {
            return status;
        }
        let known = |tag: &String| {
            Some(match tag.as_str() {
                "authentication_error" | "invalid_api_key" => 401,
                "billing_error" => 402,
                "permission_error" | "permission_denied" => 403,
                "not_found_error" => 404,
                "request_too_large" => 413,
                "rate_limit_error" | "rate_limit_exceeded" => 429,
                "invalid_request_error" => 400,
                "timeout_error" => 504,
                _ => return None,
            })
        };
        self.tags.iter().find_map(known).unwrap_or(500)
    }

    /// Refused by the provider's rules. That is an answer, and asking again changes nothing.
    fn refuses(&self, status: u16) -> bool {
        self.has(phrases::POLICY_CODES) || (status != 429 && phrases::policy(&self.message))
    }

    fn kind(&self, status: u16) -> BackendErrorKind {
        use BackendErrorKind::*;
        // Neither waiting nor reconnecting helps until somebody pays; another provider does.
        let unpaid = status == 402
            || self.has(&[
                "insufficient_quota",
                "billing_error",
                "payment_required",
                "usage_not_included",
            ])
            || self
                .tags
                .iter()
                .any(|tag| tag.contains("spend_limit") || tag == "credit_balance_exhausted")
            // One that says when it resets is a limit to wait for, however far away.
            || (status == 429 && self.retry_after.is_none() && phrases::quota(&self.message));
        // A ChatGPT plan that is used up, or not offered to this account.
        let plan_closed = self.tags.iter().any(|tag| {
            tag.starts_with(PLAN) && (tag.contains(LIMIT) || tag.contains("not_eligible"))
        });
        let bad_key = self.has(&["invalid_api_key"])
            || self
                .message
                .to_lowercase()
                .contains("incorrect api key provided");
        match status {
            _ if unpaid || plan_closed => Unavailable,
            _ if self.has(&["subscription_sharing_route_not_supported"]) => InvalidRequest,
            401 | 403 => Auth,
            400 if bad_key => Auth,
            _ if self.has(&["context_length_exceeded", "model_context_window_exceeded"]) => {
                ContextOverflow
            }
            429 => RateLimit,
            _ if status == 413 || phrases::overflow(&self.message) => ContextOverflow,
            _ if self.tags.iter().any(|tag| tag.contains("rate_limit"))
                || phrases::rate_limit(&self.message) =>
            {
                RateLimit
            }
            // Groq, when the model wrote a call that does not parse.
            _ if self.has(&["tool_use_failed"]) => Malformed,
            408 | 504 => Timeout,
            _ if self.has(&["timeout_error"]) => Timeout,
            500.. => Transport,
            _ => InvalidRequest,
        }
    }
}

impl Failures {
    /// Never shows this one in an error. As it is sent: a stray newline is not echoed.
    fn hide(&self, secret: &Secret) {
        let secret = secret.bearer().trim();
        if !secret.is_empty() {
            lock(&self.secrets).push(secret.into());
        }
    }

    /// Without credentials, and short.
    fn clean(&self, message: &str) -> String {
        let mut message = message.to_owned();
        for secret in lock(&self.secrets).iter() {
            message = message.replace(secret.as_str(), MARKER);
        }
        if message.chars().count() > MAX_MESSAGE {
            message = message.chars().take(MAX_MESSAGE).chain(['…']).collect();
        }
        message
    }

    fn error(&self, kind: BackendErrorKind, message: &str, retry_after: Option<Duration>) -> Error {
        use BackendErrorKind::*;
        let message = self.clean(message);
        let next = match kind {
            _ if message.contains("v1/responses") => {
                "Varuna uses the Responses API only for OpenAI's newer models and without a \
                 base_url: use openai/gpt-6-sol, or the same model through openrouter/openai/."
            }
            Auth => "Reconnect this account with `varuna auth`.",
            RateLimit => "Wait and retry.",
            ContextOverflow => "Compact the conversation and retry.",
            Transport | Timeout => "Retry.",
            Malformed => {
                "Retry. If it keeps happening, check the model and the provider's base_url."
            }
            InvalidRequest => "Check the model name and the provider's settings.",
            _ if message.contains(PLAN) && message.contains(LIMIT) => {
                "See https://chatgpt.com/settings/usage, or use another provider."
            }
            Unavailable if self.local => "Start the local server (for Ollama: `ollama serve`).",
            Unavailable => "Check this account's credit and limits, or use another provider.",
        };
        let gap = if message.ends_with(['.', '!', '?', '…']) {
            " "
        } else {
            ". "
        };
        Error::Backend {
            provider: self.provider.clone(),
            kind,
            message: format!("{message}{gap}{next}"),
            retry_after,
        }
    }

    pub(super) fn malformed(&self, message: &str) -> Error {
        self.error(BackendErrorKind::Malformed, message, None)
    }

    fn cut_off(&self, why: &str) -> Error {
        self.error(BackendErrorKind::Transport, why, None)
    }

    fn transport(&self, error: reqwest::Error) -> Error {
        let kind = match () {
            () if error.is_timeout() => BackendErrorKind::Timeout,
            () if error.is_builder() => BackendErrorKind::InvalidRequest,
            () if error.is_connect() && self.local => BackendErrorKind::Unavailable,
            () => BackendErrorKind::Transport,
        };
        let what = match () {
            () if error.is_connect() => "could not connect",
            () if error.is_timeout() => "stopped responding",
            () if error.is_builder() => "the request could not be built",
            () => "the connection broke",
        };
        // The outer text only repeats the URL; the cause is at the end of the chain.
        let error = error.without_url();
        let mut cause: &dyn std::error::Error = &error;
        while let Some(inner) = cause.source() {
            cause = inner;
        }
        self.error(kind, &format!("{what}: {cause}"), None)
    }

    /// Still waiting at `limit`.
    fn late(&self, what: &str, limit: Duration) -> Error {
        let message = format!("{what} {} seconds", limit.as_secs());
        self.error(BackendErrorKind::Timeout, &message, None)
    }

    /// `Ok` is a refusal, in the provider's words.
    fn verdict(&self, detail: &Detail, status: u16, message: &str) -> Result<String> {
        if detail.refuses(status) {
            return Ok(self.clean(&detail.message));
        }
        Err(self.error(detail.kind(status), message, detail.retry_after))
    }

    async fn response(&self, response: Response) -> Result<String> {
        let status = response.status().as_u16();
        let after = retry_after(response.headers(), Utc::now());
        let body = bounded_body(response).await;
        let mut detail = serde_json::from_str(&body)
            .ok()
            .and_then(|body| Detail::parse(&body))
            .unwrap_or_else(|| Detail {
                message: body.trim().into(),
                ..Detail::default()
            });
        detail.retry_after = after.or(detail.retry_after);
        let message = if detail.message.is_empty() {
            format!("HTTP {status}")
        } else {
            format!("HTTP {status}: {}", detail.message)
        };
        self.verdict(&detail, status, &message)
    }

    fn event(&self, detail: &Detail) -> Result<String> {
        self.verdict(detail, detail.status(), &detail.message)
    }
}

async fn bounded_body(response: Response) -> String {
    let mut stream = response.bytes_stream();
    let mut body = Vec::new();
    while let Some(Ok(chunk)) = stream.next().await {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_ERROR_BODY {
            body.truncate(MAX_ERROR_BODY);
            break;
        }
    }
    String::from_utf8_lossy(&body).into_owned()
}

fn seconds(text: &str) -> Option<Duration> {
    Duration::try_from_secs_f64(text.trim().parse().ok()?).ok()
}

/// A reset time as seconds from now, or as a Unix time in seconds or milliseconds.
fn until(text: &str, now: DateTime<Utc>) -> Option<Duration> {
    const UNIX_SECONDS: f64 = 1e9;
    const UNIX_MILLIS: f64 = 1e12;
    let at = seconds(text)?.as_secs_f64();
    #[allow(clippy::cast_precision_loss)] // Exact for any date this century.
    let now = now.timestamp() as f64;
    let left = match at {
        _ if at >= UNIX_MILLIS => at / 1000.0 - now,
        _ if at >= UNIX_SECONDS => at - now,
        _ => at,
    };
    Duration::try_from_secs_f64(left.max(0.0)).ok()
}

/// `retry-after-ms`, or `retry-after` as seconds or as an HTTP date, or else the limit's reset time.
fn retry_after(headers: &HeaderMap, now: DateTime<Utc>) -> Option<Duration> {
    let header = |name: &str| headers.get(name)?.to_str().ok();
    if let Some(ms) = header("retry-after-ms").and_then(seconds) {
        return Some(ms / 1000);
    }
    let Some(value) = header("retry-after") else {
        return until(header("x-ratelimit-reset")?, now);
    };
    seconds(value).or_else(|| {
        let at = DateTime::parse_from_rfc2822(value).ok()?;
        Some((at.with_timezone(&Utc) - now).to_std().unwrap_or_default())
    })
}

fn lock<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) type Load = fn(CredentialSummary) -> BoxFuture<'static, Result<Secret>>;

pub(super) struct Endpoint {
    client: Client,
    pub(super) url: String,
    pub(super) limits: Limits,
    credentials: Vec<Mutex<Candidate>>,
    /// Reads a secret, or gets a login's new access token. One lasts an hour, less than a session can.
    pub(super) load: Load,
    /// Why a login could not be used. Told once, when a key answers in its place.
    pub(super) lost_login: Mutex<Option<String>>,
    /// The credential that worked last, so a dead one costs one extra round trip, not one per step.
    preferred: AtomicUsize,
    failures: Arc<Failures>,
}

impl Endpoint {
    pub(super) fn new(provider: &str, url: String, credentials: Vec<Candidate>) -> Result<Self> {
        let local = is_loopback(&url);
        let limits = Limits::of(&url);
        let failures = Failures {
            provider: provider.into(),
            secrets: Mutex::default(),
            local,
        };
        for secret in credentials.iter().filter_map(|held| held.secret.as_ref()) {
            failures.hide(secret);
        }
        Ok(Self {
            client: client(limits.whole, local)?,
            url,
            limits,
            credentials: credentials.into_iter().map(Mutex::new).collect(),
            load: |summary| Box::pin(crate::auth::load(summary)),
            lost_login: Mutex::default(),
            preferred: AtomicUsize::new(0),
            failures: Arc::new(failures),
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

    /// A key took over from a login, so from now on the user pays.
    pub(super) fn notice(&self) -> Option<String> {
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
    /// is that of the one in use. A login sends `plan` instead of `body`, to the Responses API.
    pub(super) async fn stream(
        &self,
        body: &Value,
        headers: &[(&'static str, &'static str)],
        decoder: impl Decoder,
        plan: Option<Value>,
    ) -> Result<EventStream> {
        let plan_url = self.url.replace("/chat/completions", "/responses");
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
                let plan = plan.as_ref().filter(|_| login);
                let (url, body) = plan.map_or((&self.url, body), |plan| (&plan_url, plan));
                let answer = self
                    .attempt(url, body, headers, credential.as_ref())
                    .await?;
                Ok((answer, plan.is_some()))
            };
            let result = timeout(self.limits.first, attempt).await;
            match result
                .unwrap_or_else(|_| Err(self.failures.late("did not answer in", self.limits.first)))
            {
                Err(
                    error @ (Error::Credential(_)
                    | Error::Backend {
                        kind: BackendErrorKind::Auth,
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
                Err(error) => return Err(error),
                Ok((answer, planned)) => {
                    self.preferred.store(at, Ordering::Relaxed);
                    return Ok(match answer {
                        Answer::Refused(why) => stream::iter(refusal(why).map(Ok)).boxed(),
                        Answer::Stream(response) => {
                            let failures = self.failures.clone();
                            if planned {
                                let decoder = responses::Decoder::default();
                                events(response, failures, decoder, self.limits, deadline)
                            } else {
                                events(response, failures, decoder, self.limits, deadline)
                            }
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
        url: &str,
        body: &Value,
        headers: &[(&'static str, &'static str)],
        credential: Option<&Credential>,
    ) -> Result<Answer> {
        let mut request = self
            .client
            .post(url)
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .body(serde_json::to_vec(body)?);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        if let Some(Credential { summary, secret }) = credential {
            let (name, value) = match secret {
                Secret::Key(key) if self.failures.provider == "anthropic" => {
                    ("x-api-key", key.trim().to_owned())
                }
                secret => (
                    "authorization",
                    format!("Bearer {}", secret.bearer().trim()),
                ),
            };
            let mut value = HeaderValue::try_from(value).map_err(|_| {
                let message = format!("credential {} has characters no key contains", summary.id);
                self.failures.error(BackendErrorKind::Auth, &message, None)
            })?;
            value.set_sensitive(true);
            request = request.header(name, value);
        }
        let response = request
            .send()
            .await
            .map_err(|error| self.failures.transport(error))?;
        if !response.status().is_success() {
            return self.failures.response(response).await.map(Answer::Refused);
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
            return match detail {
                Some(detail) => self.failures.event(&detail).map(Answer::Refused),
                None => Err(self
                    .failures
                    .malformed(&format!("answered with {kind}, not a stream"))),
            };
        }
        Ok(Answer::Stream(response))
    }
}

enum Answer {
    Stream(Response),
    Refused(String),
}

fn refusal(why: String) -> [BackendEvent; 2] {
    [
        BackendEvent::Text(why),
        BackendEvent::Stop(StopReason::Refused),
    ]
}

/// Why an answer cannot be used although the connection was fine.
pub(super) type Fault = (BackendErrorKind, String);

/// Turns one provider's stream events into ours.
pub(super) trait Decoder: Send + 'static {
    /// Returns true when this event ended the answer.
    fn event(&mut self, event: &Value, out: &mut Vec<BackendEvent>) -> Result<bool, Fault>;

    /// The body ended, or the provider said `[DONE]`. Returns false if the answer is incomplete.
    fn finish(&mut self, done: bool, out: &mut Vec<BackendEvent>) -> Result<bool, Fault>;
}

struct Reader<D> {
    /// `None` once the answer ended or failed.
    body: Option<BoxStream<'static, reqwest::Result<Vec<u8>>>>,
    sse: Sse,
    decoder: D,
    failures: Arc<Failures>,
    ready: VecDeque<Result<BackendEvent>>,
    /// An event arrived, and not only headers or keep-alive bytes.
    begun: bool,
    thought: bool,
    answered: bool,
}

fn events(
    response: Response,
    failures: Arc<Failures>,
    decoder: impl Decoder,
    limits: Limits,
    deadline: Instant,
) -> EventStream {
    let body = response
        .bytes_stream()
        .map(|chunk| chunk.map(|bytes| bytes.to_vec()))
        .boxed();
    let reader = Reader {
        body: Some(body),
        sse: Sse::default(),
        decoder,
        failures,
        ready: VecDeque::new(),
        begun: false,
        thought: false,
        answered: false,
    };
    stream::unfold(reader, move |mut reader| async move {
        loop {
            if let Some(event) = reader.ready.pop_front() {
                return Some((event, reader));
            }
            let silence = if reader.begun {
                limits.stall
            } else {
                limits.first
            };
            let until = deadline.min(Instant::now() + silence);
            match timeout_at(until, reader.body.as_mut()?.next()).await {
                Ok(chunk) => reader.accept(chunk),
                Err(_) => {
                    let (what, limit) = if until == deadline {
                        ("the answer was not finished in", limits.whole)
                    } else {
                        ("sent nothing for", silence)
                    };
                    let error = reader.failures.late(what, limit);
                    reader.end(Some(error));
                }
            }
        }
    })
    .boxed()
}

impl<D: Decoder> Reader<D> {
    fn accept(&mut self, chunk: Option<reqwest::Result<Vec<u8>>>) {
        let (events, ended) = match chunk {
            Some(Ok(bytes)) => match self.sse.push(&bytes) {
                Some(events) => (events, None),
                None => {
                    let error = self
                        .failures
                        .malformed("sent an event too large to be an answer");
                    return self.end(Some(error));
                }
            },
            Some(Err(error)) => (Vec::new(), Some(self.failures.transport(error))),
            None => (
                self.sse.finish(),
                Some(
                    self.failures
                        .cut_off("the answer stopped before it was complete"),
                ),
            ),
        };
        for data in events {
            if self.event(&data) {
                return;
            }
        }
        if let Some(error) = ended {
            // A provider may close, or drop, the connection right after a complete answer.
            self.finish(false, error);
        }
    }

    /// Returns true when nothing after this event matters.
    fn event(&mut self, data: &str) -> bool {
        if data.trim() == "[DONE]" {
            let error = self
                .failures
                .cut_off("the answer stopped before it was complete");
            self.finish(true, error);
            return true;
        }
        if data.trim().is_empty() {
            return false;
        }
        let Ok(event) = serde_json::from_str::<Value>(data) else {
            self.end(Some(
                self.failures.malformed("sent an event that is not JSON"),
            ));
            return true;
        };
        self.begun = true;
        if let Some(detail) = Detail::parse(&event) {
            let error = match self.failures.event(&detail) {
                Ok(why) => self.deliver(refusal(why).into()),
                Err(error) => Some(error),
            };
            self.end(error);
            return true;
        }
        let mut out = Vec::new();
        let result = self.decoder.event(&event, &mut out);
        let empty = self.deliver(out);
        match result {
            Ok(false) => return false,
            Ok(true) => self.end(empty),
            Err((kind, why)) => self.end(Some(self.failures.error(kind, &why, None))),
        }
        true
    }

    /// Ends the answer, with `incomplete` if the decoder is still waiting for part of it.
    fn finish(&mut self, done: bool, incomplete: Error) {
        let mut out = Vec::new();
        let result = self.decoder.finish(done, &mut out);
        let empty = self.deliver(out);
        self.end(match result {
            Ok(true) => empty,
            Ok(false) => Some(incomplete),
            Err((kind, why)) => Some(self.failures.error(kind, &why, None)),
        });
    }

    /// Queues events. Returns an error in place of a normal end to an answer that said nothing.
    fn deliver(&mut self, events: Vec<BackendEvent>) -> Option<Error> {
        for event in events {
            match &event {
                BackendEvent::Text(text) => self.answered |= !text.trim().is_empty(),
                BackendEvent::ToolCall(_) => self.answered = true,
                BackendEvent::Thinking(_) => self.thought = true,
                BackendEvent::Stop(StopReason::EndTurn | StopReason::ToolUse) if !self.answered => {
                    let why = if self.thought {
                        "the model reasoned but gave no answer"
                    } else {
                        "the answer was empty"
                    };
                    return Some(self.failures.malformed(why));
                }
                _ => {}
            }
            self.ready.push_back(Ok(event));
        }
        None
    }

    fn end(&mut self, error: Option<Error>) {
        self.ready.extend(error.map(Err));
        self.body = None;
    }
}

/// Runs a decoder over hand-written event data.
#[cfg(test)]
pub(super) fn decode(mut decoder: impl Decoder, events: &[Value]) -> Vec<BackendEvent> {
    let mut out = Vec::new();
    for event in events {
        if decoder.event(event, &mut out).unwrap() {
            return out;
        }
    }
    assert!(
        decoder.finish(false, &mut out).unwrap(),
        "the answer was incomplete"
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn kind(status: u16, body: Value) -> BackendErrorKind {
        Detail::parse(&body).unwrap_or_default().kind(status)
    }

    #[test]
    fn http_errors_become_the_right_kind() {
        use BackendErrorKind::*;
        let error = |tag: &str, message: &str| json!({"error": {"type": tag, "message": message}});
        for (status, body, want) in [
            (
                401,
                error("authentication_error", "invalid x-api-key"),
                Auth,
            ),
            (403, error("permission_error", "no"), Auth),
            (
                400,
                error("invalid_request_error", "max_tokens: Field required"),
                InvalidRequest,
            ),
            (
                400,
                error("invalid_request_error", "prompt is too long: 9 > 8"),
                ContextOverflow,
            ),
            (
                400,
                json!({"error": {"code": "context_length_exceeded", "message": "x"}}),
                ContextOverflow,
            ),
            (413, error("request_too_large", "x"), ContextOverflow),
            (404, error("not_found_error", "model: x"), InvalidRequest),
            (402, error("billing_error", "x"), Unavailable),
            (
                429,
                error("rate_limit_error", "input token count per minute"),
                RateLimit,
            ),
            (429, error("insufficient_quota", "x"), Unavailable),
            (
                429,
                json!({"error": {"type": "rate_limit_error", "message": "x",
                    "details": {"error_code": "enforced_spend_limit_reached"}}}),
                Unavailable,
            ),
            (500, error("api_error", "x"), Transport),
            (500, error("timeout_error", "x"), Timeout),
            (529, error("overloaded_error", "x"), Transport),
            (504, Value::Null, Timeout),
            (302, Value::Null, InvalidRequest),
            (
                400,
                json!([{"error": {"code": 400, "message": "API key not valid.", "status": "INVALID_ARGUMENT",
                    "details": [{"reason": "API_KEY_INVALID"}]}}]),
                Auth,
            ),
        ] {
            assert_eq!(kind(status, body.clone()), want, "{status} {body}");
        }
    }

    #[test]
    fn prose_errors_become_the_right_kind() {
        use BackendErrorKind::*;
        for (status, message, want) in [
            (
                400,
                "This endpoint's maximum context length is 131072 tokens.",
                ContextOverflow,
            ),
            (
                400,
                "input length and `max_tokens` exceed context limit: 9 + 9 > 10",
                ContextOverflow,
            ),
            (
                400,
                "Input is too long for requested model.",
                ContextOverflow,
            ),
            (
                400,
                "The input token count (9) exceeds the maximum number of tokens allowed (8).",
                ContextOverflow,
            ),
            (
                400,
                "Please reduce the length of the messages or completion.",
                ContextOverflow,
            ),
            (
                400,
                "Your request exceeded model token limit: 262144",
                ContextOverflow,
            ),
            (400, "Prompt \u{8d85}\u{957f}", ContextOverflow),
            (
                400,
                "the request exceeds the available context size",
                ContextOverflow,
            ),
            (
                400,
                "max_tokens must be less than 8192, too many tokens requested",
                InvalidRequest,
            ),
            (400, "Unknown field `context window`", InvalidRequest),
            (
                503,
                "Too many tokens, please wait before trying again.",
                Transport,
            ),
            (429, "too many tokens processed", RateLimit),
            (400, "Request rate increased too quickly", RateLimit),
            (503, "Rate limit reached", RateLimit),
            (
                429,
                "Insufficient balance or no resource package.",
                Unavailable,
            ),
            (429, "Your account's usage limit was hit", Unavailable),
            (429, "token_quota_exceeded: tokens per minute", RateLimit),
            (429, "rate limit exhausted", RateLimit),
            (400, "Incorrect API key provided: xai-1", Auth),
        ] {
            let body = json!({"error": {"message": message}});
            assert_eq!(kind(status, body), want, "{status} {message}");
        }
        for (status, code, want) in [
            (429, "usage_not_included", Unavailable),
            (403, "insufficient_quota", Unavailable),
            (400, "rate_limit_exceeded", RateLimit),
            (400, "model_context_window_exceeded", ContextOverflow),
            (400, "tool_use_failed", Malformed),
        ] {
            let body = json!({"error": {"code": code, "message": "x"}});
            assert_eq!(kind(status, body), want, "{status} {code}");
        }
    }

    #[test]
    fn retry_after_in_every_form() {
        let now = DateTime::parse_from_rfc3339("2026-12-26T10:00:00Z")
            .unwrap()
            .to_utc();
        let read = |name: &'static str, value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(name, value.parse().unwrap());
            retry_after(&headers, now)
        };
        assert_eq!(read("retry-after", "7"), Some(Duration::from_secs(7)));
        assert_eq!(read("retry-after", "0.5"), Some(Duration::from_millis(500)));
        assert_eq!(
            read("retry-after-ms", "250"),
            Some(Duration::from_millis(250))
        );
        assert_eq!(
            read("retry-after", "Sat, 26 Dec 2026 10:00:30 GMT"),
            Some(Duration::from_secs(30))
        );
        assert_eq!(
            read("retry-after", "Sat, 26 Dec 2026 09:00:00 GMT"),
            Some(Duration::ZERO)
        );
        for bad in ["-3", "NaN", "inf", "soon"] {
            assert_eq!(read("retry-after", bad), None, "{bad}");
        }
        let gemini = json!({"error": {"code": 429, "message": "x",
            "details": [{"violations": []}, {"retryDelay": "34s"}]}});
        assert_eq!(
            Detail::parse(&gemini).unwrap().retry_after,
            Some(Duration::from_secs(34))
        );
    }

    #[test]
    fn messages_are_bounded_and_carry_no_key() {
        let failures = Failures {
            provider: "openai".into(),
            secrets: Mutex::new(vec!["sk-secret".into()]),
            local: false,
        };
        // The key straddles the cut, so it must go before the text is shortened.
        let text = format!(
            "{}sk-secret{}",
            "é".repeat(MAX_MESSAGE - 4),
            "y".repeat(5000)
        );
        let message = failures
            .error(BackendErrorKind::Auth, &text, None)
            .to_string();
        assert!(!message.contains("sk-s"), "{message}");
        assert!(message.chars().count() < MAX_MESSAGE + 100);
        assert!(message.ends_with("Reconnect this account with `varuna auth`."));
    }
}
