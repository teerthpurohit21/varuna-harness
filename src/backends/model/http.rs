//! One request, credential fallback, typed failures, and the bytes-to-events loop.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::StreamExt;
use futures::stream::{self, BoxStream};
use reqwest::header::{HeaderMap, HeaderValue};
use reqwest::{Client, Response, Url, redirect};
use serde_json::Value;

use super::sse::Sse;
use crate::auth::{Credential, Secret};
use crate::protocol::{BackendEvent, EventStream};
use crate::redaction::MARKER;
use crate::{BackendErrorKind, Error, Result};

const CONNECT: Duration = Duration::from_secs(10);
/// Longest silence allowed. Loading a local model or thinking hard sends nothing for minutes.
pub(super) const STALL: Duration = Duration::from_secs(300);
const MAX_ERROR_BODY: usize = 64 * 1024;
const MAX_MESSAGE: usize = 500;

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

/// Turns every way a provider can fail into a typed error that never contains a credential.
pub(super) struct Failures {
    provider: String,
    secrets: Vec<String>,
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
        // Gemini wraps the error in a one-element array.
        let error = body
            .get(0)
            .unwrap_or(body)
            .get("error")
            .filter(|error| !error.is_null())?;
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
        .collect();
        let retry_after = error["details"]
            .as_array()
            .into_iter()
            .flatten()
            .find_map(|detail| detail["retryDelay"].as_str())
            .and_then(|delay| seconds(delay.trim_end_matches('s')));
        let message = error["message"]
            .as_str()
            .map_or_else(|| error.to_string(), str::to_owned);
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
                "permission_error" => 403,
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

    fn kind(&self, status: u16) -> BackendErrorKind {
        use BackendErrorKind::*;
        // Neither waiting nor reconnecting helps until somebody pays; another provider does.
        let unpaid = status == 402
            || self.has(&["insufficient_quota", "billing_error", "payment_required"])
            || self
                .tags
                .iter()
                .any(|tag| tag.contains("spend_limit") || tag == "credit_balance_exhausted");
        match status {
            _ if unpaid => Unavailable,
            401 | 403 => Auth,
            400 if self.has(&["invalid_api_key"]) => Auth,
            429 => RateLimit,
            _ if status == 413 || self.has(&["context_length_exceeded"]) || self.overflows() => {
                ContextOverflow
            }
            408 | 504 => Timeout,
            _ if self.has(&["timeout_error"]) => Timeout,
            500.. => Transport,
            _ => InvalidRequest,
        }
    }

    /// Only OpenAI has a code for this. Everyone else says it in prose.
    fn overflows(&self) -> bool {
        let message = self.message.to_lowercase();
        [
            "prompt is too long",
            "maximum context length",
            "context length exceeded",
            "exceeds the context",
            "exceeds the available context",
            "input token count",
            "context window",
        ]
        .iter()
        .any(|phrase| message.contains(phrase))
    }
}

impl Failures {
    fn error(&self, kind: BackendErrorKind, message: &str, retry_after: Option<Duration>) -> Error {
        use BackendErrorKind::*;
        let mut message = message.to_owned();
        for secret in &self.secrets {
            message = message.replace(secret.as_str(), MARKER);
        }
        if message.chars().count() > MAX_MESSAGE {
            message = message.chars().take(MAX_MESSAGE).chain(['…']).collect();
        }
        let next = match kind {
            _ if message.contains("v1/responses") => {
                "Varuna reaches OpenAI through Chat Completions, which has no tool calls for this \
                 model: use openai/gpt-6-sol, or the same model through openrouter/openai/."
            }
            Auth => "Reconnect this account with `varuna auth`.",
            RateLimit => "Wait and retry.",
            ContextOverflow => "Compact the conversation and retry.",
            Transport | Timeout => "Retry.",
            Malformed => "Check the provider's base_url, then retry.",
            InvalidRequest => "Check the model name and the provider's settings.",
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

    async fn response(&self, response: Response) -> Error {
        let status = response.status().as_u16();
        let after = retry_after(response.headers(), Utc::now());
        let body = bounded_body(response).await;
        let detail = serde_json::from_str(&body)
            .ok()
            .and_then(|body| Detail::parse(&body))
            .unwrap_or_else(|| Detail {
                message: body.trim().into(),
                ..Detail::default()
            });
        let message = if detail.message.is_empty() {
            format!("HTTP {status}")
        } else {
            format!("HTTP {status}: {}", detail.message)
        };
        self.error(detail.kind(status), &message, after.or(detail.retry_after))
    }

    fn event(&self, detail: &Detail) -> Error {
        self.error(
            detail.kind(detail.status()),
            &detail.message,
            detail.retry_after,
        )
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

/// `retry-after-ms`, or `retry-after` as seconds or as an HTTP date.
fn retry_after(headers: &HeaderMap, now: DateTime<Utc>) -> Option<Duration> {
    let header = |name: &str| headers.get(name)?.to_str().ok();
    if let Some(ms) = header("retry-after-ms").and_then(seconds) {
        return Some(ms / 1000);
    }
    let value = header("retry-after")?;
    seconds(value).or_else(|| {
        let at = DateTime::parse_from_rfc2822(value).ok()?;
        Some((at.with_timezone(&Utc) - now).to_std().unwrap_or_default())
    })
}

pub(super) struct Endpoint {
    client: Client,
    url: String,
    credentials: Vec<Credential>,
    /// The credential that worked last, so a dead one costs one extra round trip, not one per step.
    preferred: AtomicUsize,
    failures: Arc<Failures>,
}

impl Endpoint {
    pub(super) fn new(
        provider: &str,
        url: String,
        credentials: Vec<Credential>,
        stall: Duration,
    ) -> Result<Self> {
        let local = is_loopback(&url);
        let secrets = credentials
            .iter()
            .map(|credential| credential.secret.bearer().trim().to_owned())
            .filter(|secret| !secret.is_empty())
            .collect();
        Ok(Self {
            client: client(stall, local)?,
            url,
            credentials,
            preferred: AtomicUsize::new(0),
            failures: Arc::new(Failures {
                provider: provider.into(),
                secrets,
                local,
            }),
        })
    }

    /// Sends the request, moving to the next credential when one is rejected.
    pub(super) async fn stream(
        &self,
        body: &Value,
        headers: &[(&'static str, &'static str)],
        decoder: impl Decoder,
    ) -> Result<EventStream> {
        let payload = serde_json::to_vec(body)?;
        let count = self.credentials.len().max(1);
        let mut at = self.preferred.load(Ordering::Relaxed) % count;
        let mut tried = 1;
        loop {
            match self
                .attempt(payload.clone(), headers, self.credentials.get(at))
                .await
            {
                Err(Error::Backend {
                    kind: BackendErrorKind::Auth,
                    ..
                }) if tried < count => {
                    at = (at + 1) % count;
                    tried += 1;
                }
                Err(error) => return Err(error),
                Ok(response) => {
                    self.preferred.store(at, Ordering::Relaxed);
                    return Ok(events(response, self.failures.clone(), decoder));
                }
            }
        }
    }

    async fn attempt(
        &self,
        payload: Vec<u8>,
        headers: &[(&'static str, &'static str)],
        credential: Option<&Credential>,
    ) -> Result<Response> {
        let mut request = self
            .client
            .post(&self.url)
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .body(payload);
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
            return Err(self.failures.response(response).await);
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
                Some(detail) => self.failures.event(&detail),
                None => self
                    .failures
                    .malformed(&format!("answered with {kind}, not a stream")),
            });
        }
        Ok(response)
    }
}

/// Turns one provider's stream events into ours.
pub(super) trait Decoder: Send + 'static {
    /// Returns true when this event ended the answer. `Err` says why the provider gave up.
    fn event(&mut self, event: &Value, out: &mut Vec<BackendEvent>) -> Result<bool, String>;

    /// The body ended, or the provider said `[DONE]`. Returns false if the answer is incomplete.
    fn finish(&mut self, done: bool, out: &mut Vec<BackendEvent>) -> bool;
}

struct Reader<D> {
    /// `None` once the answer ended or failed.
    body: Option<BoxStream<'static, reqwest::Result<Vec<u8>>>>,
    sse: Sse,
    decoder: D,
    failures: Arc<Failures>,
    ready: VecDeque<Result<BackendEvent>>,
}

fn events(response: Response, failures: Arc<Failures>, decoder: impl Decoder) -> EventStream {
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
    };
    stream::unfold(reader, |mut reader| async move {
        loop {
            if let Some(event) = reader.ready.pop_front() {
                return Some((event, reader));
            }
            let chunk = reader.body.as_mut()?.next().await;
            reader.accept(chunk);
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
            let complete = self.finish(false);
            self.end((!complete).then_some(error));
        }
    }

    /// Returns true when nothing after this event matters.
    fn event(&mut self, data: &str) -> bool {
        if data.trim() == "[DONE]" {
            let complete = self.finish(true);
            let error = self
                .failures
                .cut_off("the answer stopped before it was complete");
            self.end((!complete).then_some(error));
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
        if let Some(detail) = Detail::parse(&event) {
            self.end(Some(self.failures.event(&detail)));
            return true;
        }
        let mut out = Vec::new();
        let result = self.decoder.event(&event, &mut out);
        self.ready.extend(out.into_iter().map(Ok));
        match result {
            Ok(false) => false,
            Ok(true) => {
                self.end(None);
                true
            }
            Err(why) => {
                self.end(Some(self.failures.cut_off(&why)));
                true
            }
        }
    }

    fn finish(&mut self, done: bool) -> bool {
        let mut out = Vec::new();
        let complete = self.decoder.finish(done, &mut out);
        self.ready.extend(out.into_iter().map(Ok));
        complete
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
    assert!(decoder.finish(false, &mut out), "the answer was incomplete");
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
            secrets: vec!["sk-secret".into()],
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
