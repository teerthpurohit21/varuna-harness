//! Turns every way a provider can fail into a typed error that never contains a credential.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use chrono::{DateTime, Local, Utc};
use futures::StreamExt;
use opencode_ai::{AiError, AiErrorReason, ProviderProblem};
use reqwest::Response;
use reqwest::header::HeaderMap;
use serde_json::Value;

use super::phrases;
use crate::auth::Secret;
use crate::error::{sentences, spell};
use crate::redaction::MARKER;
use crate::{BackendErrorKind, Error, Result};

const MAX_ERROR_BODY: usize = 64 * 1024;
const MAX_MESSAGE: usize = 500;
/// In the codes OpenAI uses for a ChatGPT plan, such as `subscription_sharing_usage_limit_exceeded`.
const PLAN: &str = "subscription_sharing";
const LIMIT: &str = "limit_exceeded";
const CERTIFICATE: &str = "the certificate of";
const NOT_THERE: &str = "could not connect";
/// What usually is behind a certificate that is not accepted.
pub(crate) const CLOCK: &str = "Check this computer's clock, and whether a proxy or the login page of a \
                                public network is in between.";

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
            &error["metadata"]["limit_source"],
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

    /// The model is the problem, not the credential.
    fn closes_model(&self) -> bool {
        self.has(&["model_not_found"])
            || self
                .tags
                .iter()
                .any(|tag| tag.starts_with("model_permission"))
            || phrases::no_access(&self.message)
    }

    fn kind(&self, status: u16) -> BackendErrorKind {
        use BackendErrorKind::*;
        // OpenRouter reserves the price of the longest answer. What it says in prose is what it sends
        // for a balance or a key that is nearly used up.
        let too_dear =
            self.has(&["openrouter_credits"]) || self.message.contains("fewer max_tokens");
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
        let opens_again = plan_closed && self.retry_after.is_some();
        let bad_key = self.has(&["invalid_api_key"])
            || self
                .message
                .to_lowercase()
                .contains("incorrect api key provided");
        match status {
            _ if opens_again => RateLimit,
            402 if too_dear => TooDear,
            // Earlier requests are still being settled, and `retry-after` says for how long.
            402 if self.has(&["openrouter_in_flight_budget"]) => RateLimit,
            _ if unpaid || plan_closed => Unavailable,
            _ if self.has(&["subscription_sharing_route_not_supported"]) => InvalidRequest,
            403 if self.has(&[
                "openrouter_key_limit",
                "openrouter_guardrail_budget",
                "openrouter_workspace_budget",
            ]) =>
            {
                Spent
            }
            403 if self.closes_model() => NoAccess,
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
            // Two requests at once got in each other's way. The makers' own libraries ask again too.
            409 | 500.. => Transport,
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
        // A shorter wait is counted down on the screen.
        let long = retry_after.filter(|wait| *wait > Duration::from_secs(60));
        let opens = long.map(|wait| opens_again(wait, Local::now()));
        let opens = opens.unwrap_or_default();
        let next = match kind {
            _ if message.contains("v1/responses") => {
                "Varuna uses the Responses API for OpenAI itself, not behind a base_url: remove \
                 it, or use an older model or the same one through openrouter/openai/."
            }
            Auth => "Reconnect this account with `varuna auth`.",
            _ if message.contains(PLAN) && message.contains(LIMIT) => &sentences(
                &opens,
                "See https://chatgpt.com/settings/usage, or use another provider.",
            ),
            RateLimit => &opens,
            ContextOverflow => "Compact the conversation and retry.",
            // The engine asks again by itself.
            Transport | Timeout => "",
            Offline => "Check your network, and the address if you set one.",
            Malformed => {
                "Retry. If it keeps happening, check the model and the provider's base_url."
            }
            InvalidRequest => "Check the model name and the provider's settings.",
            Unavailable if message.contains(CERTIFICATE) => CLOCK,
            Unavailable if self.local && message.starts_with(NOT_THERE) => {
                "Start the local server (for Ollama: `ollama serve`)."
            }
            Spent => {
                "The budget of this key is spent. A limit of the key itself is changed at \
                 https://openrouter.ai/settings/keys, any other budget by an admin on the pages of the workspace."
            }
            NoAccess => "Use another model, or ask the provider for access to this one.",
            Unavailable | TooDear => {
                "Check this account's credit and limits, or use another provider."
            }
        };
        Error::Backend {
            provider: self.provider.clone(),
            kind,
            message: sentences(&message, next),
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
        let (kind, what) = match blocked(&error) {
            Some(blocked) => blocked,
            None if error.is_builder() => (
                BackendErrorKind::InvalidRequest,
                "the request could not be built".into(),
            ),
            None if error.is_connect() && self.local => {
                (BackendErrorKind::Unavailable, NOT_THERE.into())
            }
            // Also one that timed out: no answer was lost, so it is worth more tries than a slow one.
            None if error.is_connect() => (BackendErrorKind::Transport, NOT_THERE.into()),
            None if error.is_timeout() => (BackendErrorKind::Timeout, "stopped responding".into()),
            None => (BackendErrorKind::Transport, "the connection broke".into()),
        };
        // The outer text only repeats the URL; the cause is at the end of the chain.
        let error = error.without_url();
        let cause = causes(&error).last().map(ToString::to_string);
        self.error(
            kind,
            &format!("{what}: {}", cause.unwrap_or_default()),
            None,
        )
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
        detail.retry_after = after.max(detail.retry_after);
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

/// A connection that this computer or its network does not let through, and what to say about it.
pub(crate) fn blocked(error: &reqwest::Error) -> Option<(BackendErrorKind, String)> {
    let host = error.url().and_then(reqwest::Url::host_str);
    let host = host.unwrap_or("the server");
    if no_way_out(error) {
        let what = format!("no connection to {host}");
        return Some((BackendErrorKind::Offline, what));
    }
    // Trying again gives the same certificate.
    bad_certificate(error).then(|| {
        let what = format!("{CERTIFICATE} {host} was not accepted");
        (BackendErrorKind::Unavailable, what)
    })
}

/// The name is not found, or no route leads there. As opencode has it in
/// `packages/core/src/model-retry.ts`, a refused connection is not one of these: something answered.
fn no_way_out(error: &(dyn std::error::Error + 'static)) -> bool {
    use std::io::ErrorKind::{HostUnreachable, NetworkDown, NetworkUnreachable};
    causes(error).any(|cause| {
        let io = cause.downcast_ref::<std::io::Error>();
        io.is_some_and(|io| [HostUnreachable, NetworkDown, NetworkUnreachable].contains(&io.kind()))
            || cause.to_string().starts_with("dns error")
    })
}

fn bad_certificate(error: &(dyn std::error::Error + 'static)) -> bool {
    causes(error).any(|cause| cause.to_string().starts_with("invalid peer certificate"))
}

/// The error and everything that caused it, the first cause last.
fn causes<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> impl Iterator<Item = &'a (dyn std::error::Error + 'static)> {
    std::iter::successors(Some(error), |error| error.source())
}

fn opens_again(wait: Duration, now: DateTime<Local>) -> String {
    let at = chrono::Duration::from_std(wait).ok();
    let at = at.and_then(|wait| now.checked_add_signed(wait));
    let at = at.map(|at| match at.date_naive() == now.date_naive() {
        true => at.format(", at %H:%M").to_string(),
        false => at.format(", on %-d %b at %H:%M").to_string(),
    });
    let at = at.unwrap_or_default();
    format!("It opens again in {}{at}.", spell(wait))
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
            // OpenAI, for a key whose project may not use the model.
            (
                403,
                json!({"error": {"code": "model_not_found", "type": "invalid_request_error",
                    "message": "Project `p` does not have access to model `gpt-6-sol`"}}),
                NoAccess,
            ),
            // Groq, when an administrator has switched the model off.
            (
                403,
                json!({"error": {"code": "model_permission_blocked_org", "message": "x"}}),
                NoAccess,
            ),
            (409, error("conflict", "x"), Transport),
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
            (
                403,
                "The model m does not exist or your team t does not have access to it.",
                NoAccess,
            ),
            (403, "You do not have access to this model.", NoAccess),
            (403, "This model is not available in your region.", NoAccess),
            (
                403,
                "You are not allowed to sample from this model",
                NoAccess,
            ),
            // About the key, although it names a model.
            (
                403,
                "You have insufficient permissions for this operation. Missing scopes: model.request.",
                Auth,
            ),
            (401, "This key has no access to model m", Auth),
            (409, "The request was aborted, please try again.", Transport),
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

    /// As https://openrouter.ai/docs/api/reference/limits describes them, and the prose that its users
    /// report.
    #[test]
    fn openrouter_says_what_would_help_when_credit_is_low() {
        use BackendErrorKind::*;
        let from = |source: &str| json!({"error": {"code": 402, "message": "x", "metadata": {"limit_source": source}}});
        let prose = "This request requires more credits, or fewer max_tokens. You requested up to \
                     65536 tokens, but can only afford 51722.";
        for (body, want) in [
            (from("openrouter_credits"), TooDear),
            (json!({"error": {"code": 402, "message": prose}}), TooDear),
            // Earlier requests are still being counted. It says when to come back.
            (from("openrouter_in_flight_budget"), RateLimit),
            (from("openrouter_key_limit"), Unavailable),
            (
                json!({"error": {"code": 402, "message": "Insufficient credits."}}),
                Unavailable,
            ),
        ] {
            assert_eq!(kind(402, body.clone()), want, "{body}");
        }
    }

    #[test]
    fn a_spent_budget_of_openrouter_is_no_bad_key() {
        use BackendErrorKind::*;
        let from = |source: &str| json!({"error": {"code": 403, "message": "x", "metadata": {"limit_source": source}}});
        for (source, want) in [
            ("openrouter_key_limit", Spent),
            ("openrouter_guardrail_budget", Spent),
            ("openrouter_workspace_budget", Spent),
            ("openrouter_something_else", Auth),
        ] {
            assert_eq!(kind(403, from(source)), want, "{source}");
        }
    }

    #[test]
    fn the_advice_fits_the_failure() {
        use BackendErrorKind::*;
        let certificate = format!("{CERTIFICATE} localhost was not accepted");
        for (local, kind, message, want) in [
            (
                true,
                Unavailable,
                "could not connect: refused",
                "ollama serve",
            ),
            (
                true,
                Unavailable,
                "HTTP 402: no credit",
                "credit and limits",
            ),
            (true, Unavailable, certificate.as_str(), "clock"),
            (false, Unavailable, certificate.as_str(), "clock"),
            (false, TooDear, "HTTP 402: x", "credit and limits"),
            (false, NoAccess, "HTTP 403: x", "another model"),
            (false, Spent, "HTTP 403: x", "budget of this key is spent"),
            (false, Transport, "HTTP 409: x", "HTTP 409: x"),
        ] {
            let error = Failures::new("p", local).error(kind, message, None);
            let error = error.to_string();
            assert!(error.contains(want), "{error}");
            assert_eq!(error.contains("ollama serve"), want == "ollama serve");
            assert!(!error.contains("Reconnect") && !error.contains("model name"));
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

    /// Asks under a name that is not found, without asking the network for it.
    async fn nameless(provider: &str) -> Error {
        struct NoNames;
        impl reqwest::dns::Resolve for NoNames {
            fn resolve(&self, _: reqwest::dns::Name) -> reqwest::dns::Resolving {
                let error = std::io::Error::other("Temporary failure in name resolution");
                Box::pin(async { Err(error.into()) })
            }
        }
        let client = reqwest::Client::builder()
            .dns_resolver(std::sync::Arc::new(NoNames))
            .no_proxy()
            .build()
            .unwrap();
        let sent = client.get("http://api.example.com/v1/x?key=k").send().await;
        Failures::new(provider, false).transport(sent.unwrap_err())
    }

    #[tokio::test]
    async fn a_name_that_is_not_found_means_no_network() {
        let error = nameless("groq").await;
        assert!(
            matches!(
                &error,
                Error::Backend {
                    kind: BackendErrorKind::Offline,
                    ..
                }
            ),
            "{error:?}"
        );
        assert_eq!(
            error.to_string(),
            "groq: no connection to api.example.com: Temporary failure in name resolution. \
             Check your network, and the address if you set one."
        );
    }

    #[test]
    fn no_way_out_of_this_computer_is_told_from_a_server_that_is_down() {
        use std::io::{Error as Io, ErrorKind};
        #[derive(Debug, thiserror::Error)]
        #[error("tcp connect error")]
        struct Outer(#[source] Io);
        for (kind, offline) in [
            (ErrorKind::NetworkUnreachable, true),
            (ErrorKind::HostUnreachable, true),
            (ErrorKind::NetworkDown, true),
            (ErrorKind::ConnectionRefused, false),
            (ErrorKind::ConnectionReset, false),
            (ErrorKind::TimedOut, false),
        ] {
            assert_eq!(no_way_out(&Outer(kind.into())), offline, "{kind:?}");
        }
        let tls = Outer(Io::other("invalid peer certificate: UnknownIssuer"));
        assert!(bad_certificate(&tls) && !no_way_out(&tls));
        assert!(!bad_certificate(&Outer(ErrorKind::ConnectionReset.into())));
    }

    #[test]
    fn a_limit_says_when_it_opens_again() {
        use chrono::TimeZone;
        let now = Local.with_ymd_and_hms(2026, 12, 29, 11, 10, 0).unwrap();
        let opens = |secs| opens_again(Duration::from_secs(secs), now);
        assert_eq!(opens(12_000), "It opens again in 3 h 20 min, at 14:30.");
        assert_eq!(
            opens(86_400),
            "It opens again in 1 day, on 30 Dec at 11:10."
        );
        assert_eq!(
            opens(600_000),
            "It opens again in 6 days 22 h, on 5 Jan at 09:50."
        );
        assert!(opens(u64::MAX).starts_with("It opens again in "));

        let limit = |secs| {
            let after = Some(Duration::from_secs(secs));
            let error = Failures::new("x", false).error(BackendErrorKind::RateLimit, "Full", after);
            error.to_string()
        };
        assert_eq!(limit(20), "x: Full", "the countdown says the rest");
        assert!(limit(12_000).starts_with("x: Full. It opens again in 3 h 20 min, "));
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
