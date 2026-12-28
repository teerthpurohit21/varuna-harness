//! One cheap authenticated GET per provider.

use std::time::Duration;

use reqwest::StatusCode;

use super::{Credential, Secret, fix};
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
    let (default_base, path) = match provider {
        "anthropic" => ("https://api.anthropic.com", "/v1/models?limit=1"),
        "openai" => ("https://api.openai.com/v1", "/models"),
        "gemini" => (
            "https://generativelanguage.googleapis.com/v1beta/openai",
            "/models",
        ),
        "deepseek" => ("https://api.deepseek.com", "/models"),
        // Its model list is public and would accept any key.
        "openrouter" => ("https://openrouter.ai/api/v1", "/key"),
        _ => ("", "/models"),
    };
    let base = base_url.unwrap_or(default_base).trim_end_matches('/');
    if base.is_empty() {
        let message = "cannot test this key: the provider has no base_url in varuna.toml";
        return Err(Error::backend(
            provider,
            BackendErrorKind::InvalidRequest,
            message,
        ));
    }

    let request = client(provider)?.get(format!("{base}{path}"));
    let request = match (provider, &credential.secret) {
        ("anthropic", Secret::Key(key)) => request.header("x-api-key", key),
        (_, secret) => request.bearer_auth(secret.bearer()),
    };
    let request = match provider {
        "anthropic" => request.header("anthropic-version", "2026-10-21"),
        _ => request,
    };
    let response = request
        .send()
        .await
        .map_err(|error| failed(provider, error))?;

    let status = response.status();
    let retry_after = response.headers().get("retry-after");
    let retry_after = retry_after.and_then(|v| v.to_str().ok()?.trim().parse().ok());
    let kind = match status {
        StatusCode::OK => {
            let body: serde_json::Value = response
                .json()
                .await
                .map_err(|error| failed(provider, error))?;
            // OpenAI answers a ChatGPT login with `models`.
            let mut lists = ["data", "models"].iter().filter_map(|key| body.get(key));
            if lists.any(|list| list.is_array() || list.is_object()) {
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
            ("groq", "/models"),
            ("openrouter", "/key"),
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

        let error = probe(&credential("groq"), None).await.unwrap_err();
        assert!(matches!(
            error,
            Error::Backend {
                kind: BackendErrorKind::InvalidRequest,
                ..
            }
        ));
    }
}
