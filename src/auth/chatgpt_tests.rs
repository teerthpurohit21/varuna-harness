//! The whole sign-in against a local fake of OpenAI's four addresses.

use ring::rand::SystemRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::auth::remove_from;
use crate::auth::store::tests::{Memory, build};

const LONG: Duration = Duration::from_secs(20);
const TOKEN: &str = "/api/accounts/oauth/token";
const REVOKE: &str = "/api/accounts/oauth/revoke";
const CLIENT: &str = "oaiapp_1";

type Query = HashMap<String, String>;

/// Made for these tests only. It opens nothing.
fn test_key() -> RsaKeyPair {
    RsaKeyPair::from_pkcs8(include_bytes!("chatgpt_test_key.der")).unwrap()
}

fn signed(claims: &Value) -> String {
    let part = |value: &Value| URL_SAFE_NO_PAD.encode(value.to_string());
    let header = json!({"alg": "RS256", "kid": "test", "typ": "JWT"});
    let text = format!("{}.{}", part(&header), part(claims));
    let key = test_key();
    let mut signature = vec![0; key.public().modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        text.as_bytes(),
        &mut signature,
    )
    .unwrap();
    format!("{text}.{}", URL_SAFE_NO_PAD.encode(signature))
}

struct OpenAi {
    server: MockServer,
    store: Arc<Store>,
    _dir: tempfile::TempDir,
}

impl OpenAi {
    async fn start() -> Self {
        let server = MockServer::start().await;
        let public: RsaPublicKeyComponents<Vec<u8>> = test_key().public().into();
        let number = |bytes: Vec<u8>| URL_SAFE_NO_PAD.encode(bytes);
        let keys = json!({"keys": [{"kty": "RSA", "kid": "test", "use": "sig", "alg": "RS256",
            "n": number(public.n), "e": number(public.e)}]});
        Mock::given(path("/.well-known/jwks.json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(keys))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let site = server.uri();
        let renew = Box::new(move |_, old| -> futures::future::BoxFuture<'static, _> {
            let site = site.clone();
            Box::pin(async move { refresh(&site, old).await })
        });
        let store = build(dir.path(), &Memory::default(), &[], renew);
        Self {
            server,
            store,
            _dir: dir,
        }
    }

    async fn answers(&self, route: &str, response: ResponseTemplate) {
        Mock::given(method("POST"))
            .and(path(route))
            .respond_with(response)
            .up_to_n_times(1)
            .mount(&self.server)
            .await;
    }

    /// `account` finishes the browser's part: it changes the claims and the token answer, and says
    /// what the browser brings back besides the state.
    async fn sign_in(
        &self,
        account: impl FnOnce(&mut Value, &mut Value) -> &'static str,
    ) -> (Result<CredentialSummary>, Query) {
        let (send, mut urls) = unbounded_channel();
        let announce = move |url: &str| send.send(url.to_owned()).unwrap();
        let site = self.server.uri();
        let browser = async {
            let url = Url::parse(&urls.recv().await.unwrap()).unwrap();
            assert_eq!(url.path(), "/api/accounts/authorize");
            let query: Query = url.query_pairs().into_owned().collect();
            let mut claims = json!({"iss": site, "aud": CLIENT, "sub": "user-1",
                "email": "someone@example.com", "nonce": query["nonce"],
                "exp": Utc::now().timestamp() + HOUR});
            let mut tokens = json!({"access_token": "sentinel-access-1", "expires_in": HOUR,
                "refresh_token": "sentinel-refresh-1", "token_type": "Bearer", "scope": SCOPES});
            let back = account(&mut claims, &mut tokens);
            if tokens.get("id_token").is_none() {
                tokens["id_token"] = json!(signed(&claims));
            }
            self.answers(TOKEN, ResponseTemplate::new(200).set_body_json(tokens))
                .await;
            let callback = &query["redirect_uri"];
            // Someone else's page, even one that says no, does not end the login.
            for stray in ["code=forged&state=wrong", "error=access_denied&state=wrong"] {
                assert_eq!(get(&format!("{callback}?{stray}")).await, 400);
            }
            let back = format!("{callback}?{back}&state={}", query["state"]);
            assert_eq!(get(&back).await, 200);
            query
        };
        tokio::join!(login(&self.store, &site, LONG, &announce), browser)
    }

    /// The forms posted to `route`, oldest first.
    async fn posted(&self, route: &str) -> Vec<Query> {
        let requests = self.server.received_requests().await.unwrap();
        let posts = requests.iter().filter(|sent| sent.url.path() == route);
        posts
            .map(|sent| {
                let mut form = Url::parse("http://form").unwrap();
                form.set_query(Some(std::str::from_utf8(&sent.body).unwrap()));
                form.query_pairs().into_owned().collect()
            })
            .collect()
    }

    fn saved(&self) -> Option<Secret> {
        self.store.login(PROVIDER, ID).unwrap()
    }

    /// Makes the saved login look an hour old.
    fn expire(&self) {
        let mut secret = self.saved().unwrap();
        if let Secret::OAuth { expires_at, .. } = &mut secret {
            *expires_at = Some(Utc::now());
        }
        self.store.save(PROVIDER, LABEL, secret).unwrap();
    }
}

async fn get(url: &str) -> u16 {
    reqwest::get(url).await.unwrap().status().as_u16()
}

const BACK: &str = "code=a%2Bb&client_id=oaiapp_1";

#[tokio::test]
async fn a_first_sign_in_registers_this_installation_and_keeps_the_login() {
    let openai = OpenAi::start().await;
    let (saved, asked) = openai.sign_in(|_, _| BACK).await;
    assert_eq!(saved.unwrap().id, ID);

    assert_eq!(asked["client_id"], "dynamic_agent_client");
    assert_eq!(asked["agent_name_hint"], "Varuna");
    assert_eq!(asked["ext_agent_host_id"], openai.store.host_id().unwrap());
    assert_eq!(asked["response_type"], "code");
    assert_eq!(asked["scope"], SCOPES);
    assert_eq!(asked["resource"], "https://api.openai.com/v1");
    assert_eq!(asked["code_challenge_method"], "S256");
    assert!(asked["redirect_uri"].starts_with("http://127.0.0.1:"));
    assert!(asked["redirect_uri"].ends_with("/auth/callback"));

    let form = &openai.posted(TOKEN).await[0];
    assert_eq!(form["grant_type"], "authorization_code");
    assert_eq!(form["code"], "a+b");
    assert_eq!(form["client_id"], CLIENT);
    assert_eq!(form["redirect_uri"], asked["redirect_uri"]);
    assert_eq!(form["resource"], "https://api.openai.com/v1");
    assert_eq!(challenge(&form["code_verifier"]), asked["code_challenge"]);

    let found = openai.store.resolve(PROVIDER, None).await.unwrap();
    assert_eq!(found[0].secret.bearer(), "sentinel-access-1");
    let Secret::OAuth { registration, .. } = &found[0].secret else {
        panic!("not a login")
    };
    let registration = registration.as_ref().unwrap();
    assert_eq!(registration.client_id, CLIENT);
    assert_eq!(registration.subject, "user-1");
}

#[tokio::test]
async fn a_sign_in_that_proves_too_little_saves_nothing() {
    type Account = fn(&mut Value, &mut Value) -> &'static str;
    let cases: [(&str, Account); 11] = [
        ("refused in the browser", |_, _| "error=access_denied"),
        ("server_error", |_, _| "error=server_error"),
        ("registering", |_, _| "code=c"),
        (
            "registering",
            |_, _| "code=c&client_id=dynamic_agent_client",
        ),
        ("another login", |claims, _| {
            claims["nonce"] = json!("other");
            BACK
        }),
        ("another app", |claims, _| {
            claims["aud"] = json!(["oaiapp_2"]);
            BACK
        }),
        ("wrong issuer", |claims, _| {
            claims["iss"] = json!("https://auth.example.com");
            BACK
        }),
        ("expired", |claims, _| {
            claims["exp"] = json!(Utc::now().timestamp() - 1);
            BACK
        }),
        ("signature", |claims, tokens| {
            let real = signed(claims);
            claims["sub"] = json!("somebody-else");
            let forged = signed(claims);
            let (text, _) = forged.rsplit_once('.').unwrap();
            let (_, signature) = real.rsplit_once('.').unwrap();
            tokens["id_token"] = json!(format!("{text}.{signature}"));
            BACK
        }),
        ("signature", |claims, tokens| {
            let part = |value: &Value| URL_SAFE_NO_PAD.encode(value.to_string());
            let header = json!({"alg": "none", "kid": "test"});
            tokens["id_token"] = json!(format!("{}.{}.", part(&header), part(claims)));
            BACK
        }),
        ("not allowed to use the ChatGPT plan", |_, tokens| {
            tokens["scope"] = json!("openid profile email offline_access");
            BACK
        }),
    ];
    for (reason, account) in cases {
        let openai = OpenAi::start().await;
        let error = openai.sign_in(account).await.0.unwrap_err();
        assert!(matches!(error, Error::Credential(_)), "{error}");
        let text = error.to_string();
        assert!(text.contains(reason), "{reason} is missing from: {text}");
        assert!(text.contains("varuna auth login openai"), "{text}");
        assert!(!text.contains("sentinel"), "{text}");
        assert!(openai.saved().is_none(), "{reason}");
    }
}

#[tokio::test]
async fn a_refused_code_says_why() {
    let openai = OpenAi::start().await;
    let refused = json!({"error": "invalid_grant", "error_description": "sentinel"});
    openai
        .answers(TOKEN, ResponseTemplate::new(400).set_body_json(refused))
        .await;
    let error = openai.sign_in(|_, _| BACK).await.0.unwrap_err();
    assert!(matches!(error, Error::Credential(_)), "{error}");
    let text = error.to_string();
    assert!(
        text.contains("invalid_grant") && !text.contains("sentinel"),
        "{text}"
    );
}

#[tokio::test]
async fn signing_in_again_comes_back_as_the_same_registration() {
    let openai = OpenAi::start().await;
    let (_, first) = openai.sign_in(|_, _| BACK).await;
    let again = |_: &mut Value, tokens: &mut Value| {
        tokens["access_token"] = json!("sentinel-access-2");
        "code=c"
    };
    let (saved, asked) = openai.sign_in(again).await;
    saved.unwrap();
    assert_eq!(asked["client_id"], CLIENT);
    assert_eq!(asked["login_hint"], "someone@example.com");
    assert!(!asked.contains_key("agent_name_hint"));
    assert_eq!(asked["ext_agent_host_id"], first["ext_agent_host_id"]);
    assert_ne!(asked["nonce"], first["nonce"]);
    assert_eq!(openai.posted(TOKEN).await[1]["client_id"], CLIENT);
    assert_eq!(openai.saved().unwrap().bearer(), "sentinel-access-2");
}

#[tokio::test]
async fn another_account_or_registration_does_not_replace_the_saved_one() {
    let openai = OpenAi::start().await;
    openai.sign_in(|_, _| BACK).await.0.unwrap();
    let other_user = openai.sign_in(|claims, tokens| {
        claims["sub"] = json!("user-2");
        tokens["access_token"] = json!("sentinel-access-2");
        BACK
    });
    let text = other_user.await.0.unwrap_err().to_string();
    assert!(text.contains("varuna auth remove openai/chatgpt"), "{text}");
    let other_client = openai.sign_in(|_, _| "code=c&client_id=oaiapp_2");
    let text = other_client.await.0.unwrap_err().to_string();
    assert!(text.contains("different registration"), "{text}");
    assert_eq!(openai.saved().unwrap().bearer(), "sentinel-access-1");
}

#[tokio::test]
async fn an_expired_login_is_renewed_with_a_new_refresh_token_each_time() {
    let openai = OpenAi::start().await;
    openai.sign_in(|_, _| BACK).await.0.unwrap();
    for turn in 2..4 {
        openai.expire();
        let next = json!({"access_token": format!("sentinel-access-{turn}"), "expires_in": HOUR,
            "refresh_token": format!("sentinel-refresh-{turn}"), "scope": SCOPES});
        openai
            .answers(TOKEN, ResponseTemplate::new(200).set_body_json(next))
            .await;
        let found = openai.store.resolve(PROVIDER, None).await.unwrap();
        assert_eq!(found[0].secret.bearer(), format!("sentinel-access-{turn}"));
        let forms = openai.posted(TOKEN).await;
        let form = forms.last().unwrap();
        assert_eq!(form["grant_type"], "refresh_token");
        assert_eq!(form["client_id"], CLIENT);
        assert_eq!(
            form["refresh_token"],
            format!("sentinel-refresh-{}", turn - 1)
        );
        assert_eq!(form["resource"], "https://api.openai.com/v1");
        assert!(!form.contains_key("scope"));
    }
}

#[tokio::test]
async fn a_revoked_login_asks_to_sign_in_again_as_the_same_registration() {
    let openai = OpenAi::start().await;
    openai.sign_in(|_, _| BACK).await.0.unwrap();
    openai.expire();
    let revoked = json!({"error": {"code": "refresh_token_invalidated", "message": "sentinel"}});
    openai
        .answers(TOKEN, ResponseTemplate::new(401).set_body_json(revoked))
        .await;
    let error = openai.store.resolve(PROVIDER, None).await.unwrap_err();
    assert!(matches!(error, Error::Credential(_)), "{error}");
    let text = error.to_string();
    assert!(
        text.contains("sign-in has ended") && text.contains("run `varuna auth login openai`"),
        "{text}"
    );
    let (saved, asked) = openai.sign_in(|_, _| BACK).await;
    saved.unwrap();
    assert_eq!(asked["client_id"], CLIENT);
}

#[tokio::test]
async fn a_failing_sign_in_service_does_not_cost_the_login() {
    let openai = OpenAi::start().await;
    openai.sign_in(|_, _| BACK).await.0.unwrap();
    for (status, body) in [(503, json!({})), (401, json!({"error": "invalid_client"}))] {
        openai.expire();
        let response = ResponseTemplate::new(status).set_body_json(body);
        openai.answers(TOKEN, response).await;
        openai.store.resolve(PROVIDER, None).await.unwrap_err();
        assert!(matches!(
            openai.saved(),
            Some(Secret::OAuth {
                refresh: Some(_),
                ..
            })
        ));
    }
}

#[tokio::test]
async fn removing_the_login_ends_it_at_openai_first() {
    let openai = OpenAi::start().await;
    for (status, confirmed) in [(200, true), (503, false)] {
        openai.sign_in(|_, _| BACK).await.0.unwrap();
        openai.answers(REVOKE, ResponseTemplate::new(status)).await;
        let left = remove_from(&openai.store, &openai.server.uri(), ID).await;
        assert_eq!(left.unwrap().is_none(), confirmed);
        assert!(openai.saved().is_none());
    }
    let form = &openai.posted(REVOKE).await[0];
    assert_eq!(form["token"], "sentinel-refresh-1");
    assert_eq!(form["token_type_hint"], "refresh_token");
    assert_eq!(form["client_id"], CLIENT);
}

#[tokio::test]
async fn removing_a_key_asks_openai_nothing() {
    let openai = OpenAi::start().await;
    let key = Secret::Key("sentinel-key".into());
    openai.store.save(PROVIDER, "work", key).unwrap();
    let left = remove_from(&openai.store, &openai.server.uri(), "openai/work").await;
    assert_eq!(left.unwrap(), None);
    assert!(openai.server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn without_a_keyring_the_browser_is_never_opened() {
    let dir = tempfile::tempdir().unwrap();
    let memory = Memory::default();
    memory.break_all();
    let store = crate::auth::store::tests::store(dir.path(), &memory, &[]);
    let announce = |_: &str| panic!("a login that cannot be kept must not start");
    let error = login(&store, SITE, LONG, &announce).await.unwrap_err();
    let text = error.to_string();
    let (helps, key) = (text.find("then try again"), text.find("OPENAI_API_KEY"));
    assert!(helps.is_some() && helps < key, "{text}");
    assert!(text.contains("not part of your plan"), "{text}");
}

#[tokio::test]
async fn the_model_list_of_a_login_passes_the_test() {
    let server = MockServer::start().await;
    let models = json!({"models": [{"slug": "gpt-6.2-sol", "visibility": "list"}]});
    Mock::given(path("/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(models))
        .mount(&server)
        .await;
    let credential = crate::auth::Credential {
        summary: CredentialSummary {
            id: ID.into(),
            provider: PROVIDER.into(),
            kind: "oauth".into(),
            label: LABEL.into(),
            source: "keyring".into(),
        },
        secret: Secret::OAuth {
            access: "sentinel-access".into(),
            refresh: None,
            expires_at: None,
            registration: None,
        },
    };
    let tested = crate::auth::probe::ask(&credential, Some(&server.uri())).await;
    tested.unwrap();
}
