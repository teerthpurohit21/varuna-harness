//! One cheap authenticated GET per provider.

use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::AUTHORIZATION;

use super::{Credential, Secret, fix};
use crate::backends::model::{
    self,
    failure::{CLOCK, blocked},
};
use crate::error::sentences;
use crate::{BackendErrorKind, Error, Result};

const TIMEOUT: Duration = Duration::from_secs(15);

/// Cheapest authenticated call that proves a credential works. `configured` is the provider's `base_url`
/// from the config, if it has one.
pub async fn probe(credential: &Credential, configured: Option<&str>) -> Result<()> {
    ask(credential, address(credential, configured)).await
}

/// A login belongs to the provider's own service. Only a key goes to another address, such as a proxy.
fn address<'a>(credential: &Credential, configured: Option<&'a str>) -> Option<&'a str> {
    configured.filter(|_| matches!(credential.secret, Secret::Key(_)))
}

pub(super) async fn ask(credential: &Credential, base_url: Option<&str>) -> Result<()> {
    let provider = credential.summary.provider.as_str();
    let Some(base) = model::address(provider, base_url) else {
        let message = "cannot test this key: the provider has no base_url in varuna.toml";
        return Err(Error::backend(
            provider,
            BackendErrorKind::InvalidRequest,
            message,
        ));
    };
    let base = base.trim_end_matches('/');
    let path = match provider {
        "anthropic" => "/models?limit=1",
        // The model lists of these three are public and would accept any key.
        "openrouter" => "/key",
        "vercel-ai-gateway" => "/credits",
        "venice" => "/api_keys/rate_limits",
        _ => "/models",
    };
    // Its list is only in the older version.
    let base = match base.strip_suffix("/v2") {
        Some(root) if provider == "cohere" => format!("{root}/v1"),
        _ => base.to_owned(),
    };
    let request = client(provider)?.get(format!("{base}{path}"));
    let request = match provider {
        "anthropic" => request.header("anthropic-version", "2026-10-21"),
        _ => request,
    };
    let send = async |request: reqwest::RequestBuilder| {
        let sent = request.send().await;
        sent.map_err(|error| failed(provider, error))
    };
    let with_key = request.try_clone().expect("no body");
    let name = model::key_header(provider, base_url);
    let with_key = match &credential.secret {
        Secret::Key(key) if name != AUTHORIZATION => with_key.header(name, key),
        secret => with_key.bearer_auth(secret.bearer()),
    };
    let known = ["anthropic", "openai", "gemini", "deepseek"].contains(&provider);
    let response = if known || path != "/models" || !model::providers().any(|id| id == provider) {
        send(with_key).await?
    } else {
        // Without a key the list must be refused, or it proves nothing about one.
        let open = send(request).await?;
        match open.status().as_u16() {
            400 | 401 | 403 => send(with_key).await?,
            200 | 404 => {
                let message =
                    "this provider has no free way to test a key, so its first answer will tell";
                return Err(Error::backend(
                    provider,
                    BackendErrorKind::InvalidRequest,
                    message,
                ));
            }
            _ => open,
        }
    };

    let status = response.status();
    let retry_after = response.headers().get("retry-after");
    let retry_after = retry_after.and_then(|v| v.to_str().ok()?.trim().parse().ok());
    let kind = match status {
        StatusCode::OK => {
            let body: serde_json::Value = response
                .json()
                .await
                .map_err(|error| failed(provider, error))?;
            // OpenAI answers a ChatGPT login with `models`, and Together with a bare list.
            let proof = ["data", "models", "balance"].iter().any(|key| {
                let part = body.get(key);
                part.is_some_and(|part| part.is_array() || part.is_object() || part.is_string())
            });
            if proof || body.is_array() {
                return Ok(());
            }
            BackendErrorKind::Malformed
        }
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            return Err(rejected(credential, status));
        }
        // Gemini answers 400 to a bad key and Anthropic to a disabled account, and our fixed request
        // has nothing else to get wrong. A custom endpoint might mean something different.
        StatusCode::BAD_REQUEST if base_url.is_none() => return Err(rejected(credential, status)),
        StatusCode::TOO_MANY_REQUESTS => BackendErrorKind::RateLimit,
        StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => BackendErrorKind::Timeout,
        status if status.is_server_error() => BackendErrorKind::Transport,
        status if status.is_client_error() => BackendErrorKind::InvalidRequest,
        _ => BackendErrorKind::Malformed,
    };
    let message = match kind {
        BackendErrorKind::Malformed => {
            format!(
                "unexpected answer (HTTP {}); check the base_url",
                status.as_u16()
            )
        }
        _ => format!(
            "the key could not be tested (HTTP {}); try again later",
            status.as_u16()
        ),
    };
    Err(Error::Backend {
        provider: provider.into(),
        kind,
        message,
        retry_after: retry_after.map(Duration::from_secs),
    })
}

/// No redirects: reqwest would carry `x-api-key` to the new host.
pub(super) fn client(provider: &str) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| failed(provider, error))
}

pub(super) fn failed(provider: &str, error: reqwest::Error) -> Error {
    if let Some((kind, what)) = blocked(&error) {
        let next = match kind {
            BackendErrorKind::Offline => "Check your network, and try again.",
            _ => CLOCK,
        };
        return Error::backend(provider, kind, sentences(&what, next));
    }
    let (kind, message) = if error.is_timeout() {
        (
            BackendErrorKind::Timeout,
            "no answer in time; check your connection and try again",
        )
    } else if error.is_builder() {
        (
            BackendErrorKind::InvalidRequest,
            "the key or base_url has characters that cannot be sent",
        )
    } else if error.is_decode() {
        (
            BackendErrorKind::Malformed,
            "the answer was not JSON; check the base_url",
        )
    } else {
        (
            BackendErrorKind::Transport,
            "could not connect; check your connection and try again",
        )
    };
    Error::backend(provider, kind, message)
}

fn rejected(credential: &Credential, status: StatusCode) -> Error {
    let summary = &credential.summary;
    Error::Credential(format!(
        "{} rejected {} (HTTP {}); {}",
        summary.provider,
        summary.id,
        status.as_u16(),
        fix(&summary.provider)
    ))
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::auth::CredentialSummary;

    const KEY: &str = "sentinel-key";

    fn credential(provider: &str) -> Credential {
        let summary = CredentialSummary {
            id: format!("{provider}/work"),
            provider: provider.into(),
            kind: "key".into(),
            label: "work".into(),
            source: "keyring".into(),
        };
        Credential {
            summary,
            secret: Secret::Key(KEY.into()),
        }
    }

    #[test]
    fn a_login_is_never_sent_to_a_configured_address() {
        let proxy = Some("http://proxy");
        let key = credential("openai");
        assert_eq!(address(&key, proxy), proxy);
        let login = Credential {
            secret: Secret::OAuth {
                access: "sentinel-access".into(),
                refresh: None,
                expires_at: None,
                registration: None,
            },
            ..key
        };
        assert_eq!(address(&login, proxy), None);
    }

    async fn answer(provider: &str, response: ResponseTemplate) -> Result<()> {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(response)
            .mount(&server)
            .await;
        probe(&credential(provider), Some(&server.uri())).await
    }

    #[tokio::test]
    async fn each_provider_gets_its_documented_request() {
        let bearer = || header("authorization", format!("Bearer {KEY}").as_str());
        let models = ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": []}));
        for (provider, route) in [
            ("openai", "/models"),
            ("gemini", "/models"),
            ("deepseek", "/models"),
            ("lan", "/models"),
            ("openrouter", "/key"),
            ("venice", "/api_keys/rate_limits"),
        ] {
            let server = MockServer::start().await;
            let mock = Mock::given(method("GET")).and(path(route)).and(bearer());
            mock.respond_with(models.clone())
                .expect(1)
                .mount(&server)
                .await;
            // A trailing slash in a configured base_url is harmless.
            probe(&credential(provider), Some(&format!("{}/", server.uri())))
                .await
                .unwrap();
        }

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .and(query_param("limit", "1"))
            .and(header("x-api-key", KEY))
            .and(header("anthropic-version", "2026-10-21"))
            .respond_with(models)
            .expect(1)
            .mount(&server)
            .await;
        probe(&credential("anthropic"), Some(&server.uri()))
            .await
            .unwrap();
        let sent = server.received_requests().await.unwrap();
        assert!(!sent[0].headers.contains_key("authorization"));
    }

    #[tokio::test]
    async fn a_rejected_key_is_a_credential_error_that_names_the_fix() {
        for status in [401, 403] {
            let error = answer("openai", ResponseTemplate::new(status))
                .await
                .unwrap_err();
            assert!(matches!(error, Error::Credential(_)), "{error}");
            let text = error.to_string();
            assert!(text.contains("openai/work") && text.contains("varuna auth add openai"));
            assert!(!text.contains(KEY));
        }
    }

    #[tokio::test]
    async fn other_failures_keep_their_kind_and_never_quote_the_key() {
        let html = ResponseTemplate::new(200).set_body_string("<html>sentinel-key</html>");
        let cases = [
            (ResponseTemplate::new(429), BackendErrorKind::RateLimit),
            (ResponseTemplate::new(400), BackendErrorKind::InvalidRequest),
            (ResponseTemplate::new(404), BackendErrorKind::InvalidRequest),
            (ResponseTemplate::new(503), BackendErrorKind::Transport),
            (ResponseTemplate::new(504), BackendErrorKind::Timeout),
            (
                ResponseTemplate::new(302).insert_header("location", "http://127.0.0.1:1/"),
                BackendErrorKind::Malformed,
            ),
            (html, BackendErrorKind::Malformed),
            (
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"error": KEY})),
                BackendErrorKind::Malformed,
            ),
        ];
        for (response, expected) in cases {
            let error = answer("openai", response).await.unwrap_err();
            assert!(!format!("{error} {error:?}").contains(KEY), "{error:?}");
            assert!(
                matches!(&error, Error::Backend { kind, .. } if *kind == expected),
                "{error:?} is not {expected:?}"
            );
        }
    }

    /// `open` answers a request without a key, `held` one with it.
    async fn list(open: ResponseTemplate, held: ResponseTemplate) -> (Result<()>, usize) {
        let server = MockServer::start().await;
        Mock::given(header("authorization", format!("Bearer {KEY}").as_str()))
            .respond_with(held)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(open)
            .mount(&server)
            .await;
        let result = probe(&credential("groq"), Some(&server.uri())).await;
        let sent = server.received_requests().await.unwrap();
        let held = |sent: &&wiremock::Request| sent.headers.contains_key("authorization");
        (result, sent.iter().filter(held).count())
    }

    #[tokio::test]
    async fn a_list_that_anyone_can_read_does_not_prove_a_key() {
        let models = || ResponseTemplate::new(200).set_body_json(serde_json::json!([{"id": "m"}]));
        let status = ResponseTemplate::new;
        let (works, sent) = list(status(401), models()).await;
        assert!(works.is_ok() && sent == 1, "{works:?}");
        let (wrong, _) = list(status(403), status(401)).await;
        assert!(matches!(wrong, Err(Error::Credential(_))), "{wrong:?}");
        // Public, or not there at all: the key is neither sent nor called good or bad.
        for open in [models(), status(404)] {
            let (unknown, sent) = list(open, models()).await;
            let text = unknown.unwrap_err().to_string();
            assert!(text.contains("first answer") && sent == 0, "{text}");
        }
        let (late, _) = list(status(503), models()).await;
        assert!(late.unwrap_err().to_string().contains("try again later"));
    }

    #[tokio::test]
    async fn a_balance_proves_a_key() {
        let balance =
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"balance": "95.50"}));
        answer("vercel-ai-gateway", balance).await.unwrap();
    }

    #[tokio::test]
    async fn a_rate_limit_says_when_to_retry() {
        let limited = ResponseTemplate::new(429).insert_header("retry-after", "7");
        let error = answer("openai", limited).await.unwrap_err();
        assert!(matches!(error, Error::Backend { retry_after: Some(d), .. } if d.as_secs() == 7));
    }

    #[tokio::test]
    async fn nothing_listening_and_unknown_providers_are_not_credential_errors() {
        // Bound then dropped, so nothing listens on it.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let base = format!("http://127.0.0.1:{port}");
        let error = probe(&credential("openai"), Some(&base)).await.unwrap_err();
        assert!(matches!(
            error,
            Error::Backend {
                kind: BackendErrorKind::Transport,
                ..
            }
        ));

        let error = probe(&credential("lan"), None).await.unwrap_err();
        assert!(matches!(
            error,
            Error::Backend {
                kind: BackendErrorKind::InvalidRequest,
                ..
            }
        ));
    }
}
