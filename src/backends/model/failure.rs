//! Turns every way a provider can fail into a typed error that never contains a credential.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::StreamExt;
use opencode_ai::{AiError, AiErrorReason, ProviderProblem};
use reqwest::Response;
use reqwest::header::HeaderMap;
use serde_json::Value;

use super::phrases;
use crate::auth::Secret;
use crate::redaction::MARKER;
use crate::{BackendErrorKind, Error, Result};

const MAX_ERROR_BODY: usize = 64 * 1024;
const MAX_MESSAGE: usize = 500;
/// In the codes OpenAI uses for a ChatGPT plan, such as `subscription_sharing_usage_limit_exceeded`.
const PLAN: &str = "subscription_sharing";
const LIMIT: &str = "limit_exceeded";

pub(super) struct Failures {
    provider: String,
    secrets: Mutex<Vec<String>>,
    local: bool,
}

/// The parts of a provider's error object that decide what happens next.
#[derive(Default)]
pub(super) struct Detail {
    message: String,
    /// Error type, code and status, whichever the provider sends.
    tags: Vec<String>,
    retry_after: Option<Duration>,
}

impl Detail {
    pub(super) fn parse(body: &Value) -> Option<Self> {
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
    pub(super) fn new(provider: &str, local: bool) -> Self {
        Self {
            provider: provider.into(),
            secrets: Mutex::default(),
            local,
        }
    }

    /// Never shows this one in an error. As it is sent: a stray newline is not echoed.
    pub(super) fn hide(&self, secret: &Secret) {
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

    pub(super) fn error(
        &self,
        kind: BackendErrorKind,
        message: &str,
        retry_after: Option<Duration>,
    ) -> Error {
        use BackendErrorKind::*;
        let message = self.clean(message);
        let next = match kind {
            _ if message.contains("v1/responses") => {
                "Varuna uses the Responses API for OpenAI itself, not behind a base_url: remove \
                 it, or use an older model or the same one through openrouter/openai/."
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

    pub(super) fn cut_off(&self, why: &str) -> Error {
        self.error(BackendErrorKind::Transport, why, None)
    }

    pub(super) fn transport(&self, error: reqwest::Error) -> Error {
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

    /// What `opencode-ai` could not build or read. The transport judges HTTP errors itself.
    pub(super) fn library(&self, error: &AiError) -> Error {
        use AiErrorReason::*;
        let kind = match error.reason() {
            RateLimit { .. } => BackendErrorKind::RateLimit,
            QuotaExceeded { .. } => BackendErrorKind::Unavailable,
            ContextOverflow | PayloadTooLarge => BackendErrorKind::ContextOverflow,
            Authentication => BackendErrorKind::Auth,
            // Gemini could not finish a call that its model wrote wrongly.
            Provider {
                problem: ProviderProblem::IncompleteStream,
                ..
            } => BackendErrorKind::Malformed,
            Network { .. } | Timeout { .. } | Provider { .. } => BackendErrorKind::Transport,
            InvalidRequest { .. } | Unsupported { .. } => BackendErrorKind::InvalidRequest,
            _ => BackendErrorKind::Malformed,
        };
        self.error(kind, error.message(), error.retry_after())
    }

    /// Still waiting at `limit`.
    pub(super) fn late(&self, what: &str, limit: Duration) -> Error {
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

    pub(super) async fn response(&self, response: Response) -> Result<String> {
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

    pub(super) fn event(&self, detail: &Detail) -> Result<String> {
        self.verdict(detail, detail.status(), &detail.message)
    }
}

pub(super) async fn bounded_body(response: Response) -> String {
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

pub(super) fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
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
        let failures = Failures::new("openai", false);
        failures.hide(&Secret::Key("sk-secret".into()));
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
