//! "Continue with ChatGPT": OpenAI's sign-in that lets open-source and local apps use a person's
//! ChatGPT plan. https://developers.openai.com/siwc/token-sharing-open-source

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Utc;
use reqwest::{StatusCode, Url};
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
use serde::Deserialize;
use serde_json::Value;
use tokio::net::TcpListener;

use super::login::{NOT_OURS, Page, REFUSED, answered, challenge, random};
use super::probe::{client, failed};
use super::store::{Store, blocking};
use super::{CredentialSummary, Registration, Secret};
use crate::{BackendErrorKind, Error, Result};

/// Also the issuer named in what it signs.
pub(super) const SITE: &str = "https://auth.openai.com";
pub(super) const PROVIDER: &str = "openai";
/// Its own label, so signing in again replaces the last login and never a key the user added.
const LABEL: &str = "chatgpt";
pub(super) const ID: &str = "openai/chatgpt";
/// Documented for every app: asks for a client id of this user's own, which is used from then on.
const REGISTER: &str = "dynamic_agent_client";
const APP: &str = "Varuna";
/// OpenAI lets only the port change between sign-ins.
const CALLBACK: &str = "/auth/callback";
const RESOURCE: &str = "https://api.openai.com/v1";
const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const USE_PLAN: &str = "chatgpt.tokens.use.direct";
/// What OpenAI answers when a refresh token will never work again.
const ENDED: &[&str] = &[
    "invalid_grant",
    "invalid_refresh_token",
    "token_expired",
    "refresh_token_expired",
    "refresh_token_invalidated",
    "refresh_token_reused",
];
const HOUR: i64 = 3600;

pub(super) async fn login(
    store: &Arc<Store>,
    site: &str,
    wait: Duration,
    announce: &(dyn Fn(&str) + Sync),
) -> Result<CredentialSummary> {
    // Before the user approves anything: tokens we cannot keep would stay valid in nobody's hands.
    let keyring = store.clone();
    let (saved, host) =
        blocking(move || Ok((keyring.login(PROVIDER, ID)?, keyring.host_id()?))).await?;
    let known = match saved {
        Some(Secret::OAuth { registration, .. }) => registration,
        _ => None,
    };

    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let callback = format!(
        "http://127.0.0.1:{}{CALLBACK}",
        listener.local_addr()?.port()
    );
    let (verifier, state, nonce) = (random(), random(), random());
    let mut url = Url::parse(&format!("{site}/api/accounts/authorize"))
        .map_err(|error| Error::Other(format!("bad login address: {error}")))?;
    let mut query = url.query_pairs_mut();
    query
        .append_pair("response_type", "code")
        .append_pair("redirect_uri", &callback)
        .append_pair("scope", SCOPES)
        .append_pair("resource", RESOURCE)
        .append_pair("ext_agent_host_id", &host)
        .append_pair("state", &state)
        .append_pair("nonce", &nonce)
        .append_pair("code_challenge_method", "S256")
        .append_pair("code_challenge", &challenge(&verifier));
    match &known {
        None => {
            query.append_pair("client_id", REGISTER);
            query.append_pair("agent_name_hint", APP);
        }
        // `id_token_hint` would also skip the account choice, but this address is shown on screen.
        Some(known) => {
            query.append_pair("client_id", &known.client_id);
            query.extend_pairs(known.email.iter().map(|email| ("login_hint", email)));
        }
    }
    drop(query);
    announce(url.as_str());

    let answer = answered(&listener, CALLBACK, move |query| judge(query, &state));
    let approved = tokio::time::timeout(wait, answer).await.map_err(|_| {
        again(
            "no answer came back from the browser. If OpenAI no longer knows this login, run \
             `varuna auth remove openai/chatgpt` first",
        )
    })??;
    let client_id = issued(known.as_ref(), approved.client_id)?;
    let form = [
        ("grant_type", "authorization_code"),
        ("client_id", &client_id),
        ("code", &approved.code),
        ("code_verifier", &verifier),
        ("redirect_uri", &callback),
        ("resource", RESOURCE),
    ];
    let tokens = token(site, &form).await?.map_err(|code| {
        let problem = format!("the sign-in code was refused ({code})");
        again(&problem)
    })?;

    let id_token = tokens.id_token.as_deref().unwrap_or_default();
    let registration = identity(site, id_token, client_id, &nonce).await?;
    if known.is_some_and(|known| known.subject != registration.subject) {
        return Err(again(
            "that is a different ChatGPT account. To change accounts, run \
             `varuna auth remove openai/chatgpt` first",
        ));
    }
    if !tokens.scope.as_deref().is_some_and(may_use_plan) {
        return Err(again(
            "Varuna was not allowed to use the ChatGPT plan. Allow it in the browser",
        ));
    }
    let secret = tokens.secret(registration);
    let store = store.clone();
    blocking(move || store.save(PROVIDER, LABEL, secret)).await
}

fn again(problem: &str) -> Error {
    Error::Credential(format!(
        "ChatGPT login: {problem}; run `varuna auth login openai` again, or use an API key with \
         `varuna auth add openai`"
    ))
}

fn may_use_plan(scope: &str) -> bool {
    scope.split_whitespace().any(|granted| granted == USE_PLAN)
}

struct Approved {
    code: String,
    client_id: Option<String>,
}

fn judge(query: &HashMap<String, String>, state: &str) -> Page<Approved> {
    const OK: &str = "200 OK";
    if query.get("state").is_none_or(|sent| sent != state) {
        return ("400 Bad Request", NOT_OURS, None);
    }
    match (query.get("error"), query.get("code")) {
        (Some(error), _) if error == "access_denied" => {
            let refused = again("access was refused in the browser");
            (OK, REFUSED, Some(Err(refused)))
        }
        (Some(error), _) => {
            let problem = format!("OpenAI could not sign you in ({})", word(error));
            (OK, REFUSED, Some(Err(again(&problem))))
        }
        (None, Some(code)) => (
            OK,
            // Not "signed in": the code still has to be checked.
            "Thank you. Go back to Varuna to finish; you can close this tab.",
            Some(Ok(Approved {
                code: code.clone(),
                client_id: query.get("client_id").cloned(),
            })),
        ),
        (None, None) => ("400 Bad Request", NOT_OURS, None),
    }
}

/// The client id to use from now on. Coming back to a known one, OpenAI may leave it out.
fn issued(known: Option<&Registration>, sent: Option<String>) -> Result<String> {
    match (known, sent) {
        (Some(known), Some(sent)) if sent != known.client_id => {
            Err(again("OpenAI answered for a different registration"))
        }
        (Some(known), _) => Ok(known.client_id.clone()),
        (None, Some(sent)) if !sent.is_empty() && sent != REGISTER => Ok(sent),
        (None, _) => Err(again("OpenAI did not finish registering Varuna")),
    }
}

/// An error code from outside, safe to print.
fn word(code: &str) -> String {
    let plain = |c: &char| c.is_ascii_alphanumeric() || "_-.".contains(*c);
    code.chars().filter(plain).take(60).collect()
}

#[derive(Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: Option<String>,
    id_token: Option<String>,
    expires_in: Option<i64>,
    scope: Option<String>,
}

impl Tokens {
    fn secret(self, registration: Registration) -> Secret {
        let valid = self.expires_in.unwrap_or(HOUR).clamp(0, 24 * HOUR);
        Secret::OAuth {
            access: self.access_token,
            refresh: self.refresh_token,
            expires_at: Some(Utc::now() + chrono::Duration::seconds(valid)),
            registration: Some(registration),
        }
    }
}

/// The inner error is OpenAI's code for a refusal, as opposed to a failure that may pass.
async fn token(site: &str, form: &[(&str, &str)]) -> Result<std::result::Result<Tokens, String>> {
    let request = client(PROVIDER)?.post(format!("{site}/api/accounts/oauth/token"));
    let response = request
        .form(form)
        .send()
        .await
        .map_err(|error| failed(PROVIDER, error))?;
    let status = response.status();
    if status.is_success() {
        let tokens = response.json().await;
        return tokens.map(Ok).map_err(|error| failed(PROVIDER, error));
    }
    let passing = [StatusCode::REQUEST_TIMEOUT, StatusCode::TOO_MANY_REQUESTS];
    if !status.is_client_error() || passing.contains(&status) {
        let message = format!(
            "OpenAI's sign-in service failed (HTTP {}); try again later",
            status.as_u16()
        );
        return Err(Error::backend(
            PROVIDER,
            BackendErrorKind::Transport,
            message,
        ));
    }
    let body: Value = response.json().await.unwrap_or_default();
    let code = [&body["error"], &body["error"]["code"], &body["code"]];
    let code = code.into_iter().find_map(Value::as_str).map(word);
    Ok(Err(
        code.unwrap_or_else(|| format!("HTTP {}", status.as_u16()))
    ))
}

/// Who signed in, from the ID token, once everything the token must prove has been checked.
async fn identity(
    site: &str,
    id_token: &str,
    client_id: String,
    nonce: &str,
) -> Result<Registration> {
    let request = client(PROVIDER)?.get(format!("{site}/.well-known/jwks.json"));
    let answer = async { request.send().await?.error_for_status()?.json().await };
    let keys: Value = answer.await.map_err(|error| failed(PROVIDER, error))?;
    let claims = verified(id_token, &keys)
        .ok_or_else(|| again("the answer does not carry OpenAI's signature"))?;

    let audience = &claims["aud"];
    let ours = |audience: &Value| *audience == client_id;
    let subject = claims["sub"].as_str().unwrap_or_default();
    for (proved, what) in [
        (claims["iss"] == site, "comes from the wrong issuer"),
        (
            ours(audience) || audience.as_array().is_some_and(|all| all.iter().any(ours)),
            "is for another app",
        ),
        (claims["nonce"] == nonce, "belongs to another login"),
        (
            claims["exp"].as_i64() > Some(Utc::now().timestamp()),
            "has expired; check this computer's clock",
        ),
        (!subject.is_empty(), "names nobody"),
    ] {
        if !proved {
            return Err(again(&format!("the identity OpenAI sent {what}")));
        }
    }
    Ok(Registration {
        subject: subject.into(),
        email: claims["email"].as_str().map(Into::into),
        client_id,
    })
}

/// The claims of a token that one of `keys` signed.
fn verified(token: &str, keys: &Value) -> Option<Value> {
    let bytes = |part: &str| URL_SAFE_NO_PAD.decode(part).ok();
    let json = |part: &str| serde_json::from_slice::<Value>(&bytes(part)?).ok();
    let (signed, signature) = token.rsplit_once('.')?;
    let (header, claims) = signed.split_once('.')?;
    let header = json(header)?;
    let id = header["kid"].as_str()?;
    let mut keys = keys["keys"].as_array()?.iter();
    let key = keys.find(|key| key["kid"] == id && key["kty"] == "RSA")?;
    let key = RsaPublicKeyComponents {
        n: bytes(key["n"].as_str()?)?,
        e: bytes(key["e"].as_str()?)?,
    };
    let signature = bytes(signature)?;
    // RS256, the only algorithm OpenAI lists, whatever the token's own header asks for.
    key.verify(&RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &signature)
        .ok()?;
    json(claims)
}

/// `Error::Credential` only when the user has to sign in again.
pub(super) async fn refresh(site: &str, old: Secret) -> Result<Secret> {
    let ended = |why: &str| Error::Credential(format!("the ChatGPT sign-in {why}"));
    let Secret::OAuth {
        refresh: Some(token),
        registration: Some(registration),
        ..
    } = old
    else {
        return Err(ended("cannot be renewed"));
    };
    let form = [
        ("grant_type", "refresh_token"),
        ("client_id", &registration.client_id),
        ("refresh_token", &token),
        ("resource", RESOURCE),
    ];
    match self::token(site, &form).await? {
        Err(code) if ENDED.contains(&code.as_str()) => Err(ended("has ended")),
        Err(code) => {
            let message = format!(
                "OpenAI did not renew the ChatGPT sign-in ({code}); run `varuna auth login openai`"
            );
            Err(Error::backend(PROVIDER, BackendErrorKind::Auth, message))
        }
        // Left out, it means unchanged.
        Ok(tokens) if tokens.scope.as_deref().is_some_and(|s| !may_use_plan(s)) => {
            Err(ended("no longer allows using the plan"))
        }
        Ok(mut tokens) => {
            tokens.refresh_token = tokens.refresh_token.or(Some(token));
            Ok(tokens.secret(registration))
        }
    }
}

/// Ends the login at OpenAI. True when it confirmed that, or when there was nothing to end.
pub(super) async fn sign_out(store: &Arc<Store>, site: &str) -> bool {
    let keyring = store.clone();
    let (token, client_id) = match blocking(move || keyring.login(PROVIDER, ID)).await {
        Ok(Some(Secret::OAuth {
            refresh: Some(token),
            registration: Some(registration),
            ..
        })) => (token, registration.client_id),
        Ok(_) => return true,
        Err(_) => return false,
    };
    let form = [
        ("token", token.as_str()),
        ("token_type_hint", "refresh_token"),
        ("client_id", &client_id),
    ];
    let Ok(client) = client(PROVIDER) else {
        return false;
    };
    let request = client.post(format!("{site}/api/accounts/oauth/revoke"));
    let answer = request.form(&form).send().await;
    answer.is_ok_and(|answer| answer.status().is_success())
}

#[cfg(test)]
#[path = "chatgpt_tests.rs"]
mod tests;
