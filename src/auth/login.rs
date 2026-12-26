//! The local page a browser login comes back to, and OpenRouter's PKCE login for third-party apps:
//! https://openrouter.ai/docs/guides/overview/auth/oauth

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::Url;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;

use super::probe::{client, failed};
use super::store::{Store, blocking};
use super::{CredentialSummary, Secret};
use crate::{BackendErrorKind, Error, Result};

pub(super) const SITE: &str = "https://openrouter.ai";
const PROVIDER: &str = "openrouter";
const CALLBACK: &str = "/callback";
/// Its own label, so signing in again replaces the last login and never a key the user added.
const LABEL: &str = "login";
const MAX_REQUEST: usize = 16 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) async fn openrouter(
    store: &Arc<Store>,
    site: &str,
    wait: Duration,
    announce: &(dyn Fn(&str) + Sync),
) -> Result<CredentialSummary> {
    // Before the user approves anything: a key we cannot keep would be left behind in their account.
    let keyring = store.clone();
    blocking(move || keyring.keyring_ready(PROVIDER, &format!("{PROVIDER}/{LABEL}"))).await?;

    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    // The documented loopback form is `localhost`, on any port.
    let port = listener.local_addr()?.port();
    let callback = format!("http://localhost:{port}{CALLBACK}");
    let (verifier, state) = (random(), random());
    let mut url = Url::parse(&format!("{site}/auth"))
        .map_err(|error| Error::Other(format!("bad login address: {error}")))?;
    url.query_pairs_mut()
        .append_pair("callback_url", &callback)
        .append_pair("code_challenge", &challenge(&verifier))
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &state);
    announce(url.as_str());

    let answer = answered(&listener, CALLBACK, move |query| judge(query, &state));
    let code = tokio::time::timeout(wait, answer).await.map_err(|_| {
        again(
            "no answer came back from the browser. If the browser is on another machine, use a key",
        )
    })??;
    let key = exchange(site, &code, &verifier).await?;
    let store = store.clone();
    blocking(move || store.save(PROVIDER, LABEL, Secret::Key(key))).await
}

fn again(problem: &str) -> Error {
    Error::Credential(format!(
        "OpenRouter login: {problem}; sign in again, or run `varuna auth add openrouter`"
    ))
}

/// 244 random bits from the OS, in characters PKCE allows.
pub(super) fn random() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// PKCE's S256 form of a verifier.
pub(super) fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier))
}

/// The HTTP status and text to show in the browser, and how the login ended. `None` when the
/// request was not the answer we wait for, so a stray page cannot end the login.
pub(super) type Page<T> = (&'static str, &'static str, Option<Result<T>>);

/// Waits for the browser to come back to `path`. `judge` reads the query it brings.
/// Connections are served side by side: browsers open spare ones that never send anything.
pub(super) async fn answered<T: Send + 'static>(
    listener: &TcpListener,
    path: &'static str,
    judge: impl Fn(&HashMap<String, String>) -> Page<T> + Clone + Send + 'static,
) -> Result<T> {
    let mut open = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                let answer = answer(stream, path, judge.clone());
                open.spawn(async move {
                    tokio::time::timeout(REQUEST_TIMEOUT, answer).await.ok().flatten()
                });
            }
            Some(done) = open.join_next() => {
                if let Ok(Some(outcome)) = done {
                    return outcome;
                }
            }
        }
    }
}

async fn answer<T>(
    mut stream: TcpStream,
    path: &str,
    judge: impl Fn(&HashMap<String, String>) -> Page<T>,
) -> Option<Result<T>> {
    let mut request = Vec::new();
    while !request.windows(4).any(|end| end == b"\r\n\r\n") {
        if request.len() > MAX_REQUEST || stream.read_buf(&mut request).await.ok()? == 0 {
            return None;
        }
    }
    let (status, text, outcome) = match query(&request, path) {
        Some(query) => judge(&query),
        None => ("404 Not Found", "Nothing here.", None),
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{text}",
        text.len()
    );
    // The code counts even if the browser is already gone.
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
    outcome
}

/// What a GET of `path` asks for.
fn query(request: &[u8], path: &str) -> Option<HashMap<String, String>> {
    let line = String::from_utf8_lossy(request);
    let target = line.strip_prefix("GET ")?.split(' ').next()?;
    let url = Url::parse(&format!("http://localhost{target}")).ok()?;
    (url.path() == path).then(|| url.query_pairs().into_owned().collect())
}

pub(super) const REFUSED: &str = "Access was not given. Go back to Varuna; you can close this tab.";
pub(super) const NOT_OURS: &str = "This is not the login Varuna started.";

fn judge(query: &HashMap<String, String>, state: &str) -> Page<String> {
    match (query.get("code"), query.get("error")) {
        (Some(code), _) if query.get("state").is_some_and(|sent| sent == state) => (
            "200 OK",
            "Signed in. Go back to Varuna; you can close this tab.",
            Some(Ok(code.clone())),
        ),
        // OpenRouter sends no state with a refusal, so it cannot be checked. It can only end the login.
        (None, Some(_)) => (
            "200 OK",
            REFUSED,
            Some(Err(again("access was refused in the browser"))),
        ),
        _ => ("400 Bad Request", NOT_OURS, None),
    }
}

async fn exchange(site: &str, code: &str, verifier: &str) -> Result<String> {
    #[derive(serde::Deserialize)]
    struct Issued {
        key: String,
    }
    let body = serde_json::json!({
        "code": code,
        "code_verifier": verifier,
        "code_challenge_method": "S256",
    });
    let request = client(PROVIDER)?
        .post(format!("{site}/api/v1/auth/keys"))
        .json(&body);
    let response = request
        .send()
        .await
        .map_err(|error| failed(PROVIDER, error))?;
    let status = response.status();
    if status.is_client_error() {
        return Err(again(&format!(
            "the sign-in code was refused (HTTP {})",
            status.as_u16()
        )));
    }
    if !status.is_success() {
        let message = format!("login failed (HTTP {}); try again later", status.as_u16());
        return Err(Error::backend(
            PROVIDER,
            BackendErrorKind::Transport,
            message,
        ));
    }
    let issued: Issued = response
        .json()
        .await
        .map_err(|error| failed(PROVIDER, error))?;
    Ok(issued.key)
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::unbounded_channel;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::auth::store::tests::{Memory, store};

    const LONG: Duration = Duration::from_secs(20);

    /// Runs a login against a fake OpenRouter; `browser` gets the announced query and callback.
    async fn login<F, B>(response: ResponseTemplate, browser: B) -> (Result<String>, MockServer)
    where
        F: Future<Output = ()>,
        B: FnOnce(std::collections::HashMap<String, String>, String) -> F,
    {
        let site = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/auth/keys"))
            .respond_with(response)
            .mount(&site)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path(), &Memory::default(), &[]);
        let (send, mut urls) = unbounded_channel();
        let announce = move |url: &str| send.send(url.to_owned()).unwrap();
        let uri = site.uri();
        let browse = async {
            let url = Url::parse(&urls.recv().await.unwrap()).unwrap();
            assert_eq!(url.path(), "/auth");
            let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
            assert!(query["callback_url"].starts_with("http://localhost:"));
            // Straight to the listener: resolving `localhost` is the browser's job.
            let callback = query["callback_url"].replace("localhost", "127.0.0.1");
            browser(query, callback).await;
        };
        let (saved, ()) = tokio::join!(openrouter(&store, &uri, LONG, &announce), browse);
        let result = match saved {
            Ok(summary) => {
                let found = store.resolve(PROVIDER, None).await.unwrap();
                assert_eq!(found[0].summary, summary);
                Ok(found[0].secret.bearer().to_owned())
            }
            Err(error) => Err(error),
        };
        (result, site)
    }

    async fn get(url: String) -> u16 {
        reqwest::get(url).await.unwrap().status().as_u16()
    }

    fn issued() -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(serde_json::json!({"key": "sentinel-issued"}))
    }

    #[tokio::test]
    async fn a_login_stores_the_key_and_ignores_everything_that_is_not_its_callback() {
        let (sent, mut challenge) = unbounded_channel();
        let (result, site) = login(issued(), |query, callback| async move {
            assert_eq!(query["code_challenge_method"], "S256");
            sent.send(query["code_challenge"].clone()).unwrap();
            let port = Url::parse(&callback).unwrap().port().unwrap();
            // A browser's spare connection, open for the whole login.
            let _idle = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            assert_eq!(
                get(callback.replace("/callback", "/favicon.ico")).await,
                404
            );
            assert_eq!(get(callback.clone()).await, 400);
            assert_eq!(get(format!("{callback}?code=forged")).await, 400);
            assert_eq!(
                get(format!("{callback}?code=forged&state=wrong")).await,
                400
            );
            assert_eq!(
                get(format!("{callback}?code=a%2Bb&state={}", query["state"])).await,
                200
            );
        })
        .await;
        assert_eq!(result.unwrap(), "sentinel-issued");

        let requests = site.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let body: serde_json::Value = requests[0].body_json().unwrap();
        assert_eq!(body["code"], "a+b");
        assert_eq!(body["code_challenge_method"], "S256");
        let verifier = body["code_verifier"].as_str().unwrap();
        assert!((43..=128).contains(&verifier.len()));
        assert_eq!(
            URL_SAFE_NO_PAD.encode(Sha256::digest(verifier)),
            challenge.recv().await.unwrap()
        );
    }

    #[tokio::test]
    async fn a_refusal_in_the_browser_ends_the_login() {
        let (result, site) = login(issued(), |_, callback| async move {
            assert_eq!(get(format!("{callback}?error=access_denied")).await, 200);
        })
        .await;
        let error = result.unwrap_err();
        assert!(matches!(error, Error::Credential(_)), "{error}");
        assert!(site.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_refused_code_is_a_credential_error_without_the_code() {
        let (result, _site) = login(ResponseTemplate::new(403), |query, callback| async move {
            get(format!(
                "{callback}?code=sentinel-code&state={}",
                query["state"]
            ))
            .await;
        })
        .await;
        let error = result.unwrap_err();
        assert!(matches!(error, Error::Credential(_)), "{error}");
        assert!(!error.to_string().contains("sentinel"));
    }

    #[tokio::test]
    async fn no_browser_answer_times_out_with_another_way_in() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path(), &Memory::default(), &[]);
        let error = openrouter(&store, SITE, Duration::ZERO, &|_| ())
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("varuna auth add openrouter"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn without_a_keyring_the_browser_is_never_opened() {
        let dir = tempfile::tempdir().unwrap();
        let memory = Memory::default();
        memory.break_all();
        let store = store(dir.path(), &memory, &[]);
        let announce = |_: &str| panic!("a key that cannot be kept must not be created");
        let error = openrouter(&store, SITE, LONG, &announce).await.unwrap_err();
        assert!(error.to_string().contains("OPENROUTER_API_KEY"), "{error}");
    }
}
