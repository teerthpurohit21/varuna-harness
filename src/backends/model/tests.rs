//! The adapters over real HTTP, against local servers only.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use futures::{StreamExt, TryStreamExt};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::BackendErrorKind;
use crate::auth::Secret;
use crate::protocol::{BackendEvent, Message, StopReason, ToolCall};

mod formats;
mod keys;

const STALL: Duration = Duration::from_secs(10);

fn key(secret: &str) -> Candidate {
    Candidate {
        summary: CredentialSummary {
            id: format!("id-{}", secret.len()),
            provider: "test".into(),
            kind: "key".into(),
            label: "test".into(),
            source: "env:TEST".into(),
        },
        secret: Some(Secret::Key(secret.into())),
    }
}

/// Still in the keyring.
fn unread() -> Candidate {
    Candidate {
        secret: None,
        ..key("")
    }
}

fn at(spec: &str, base_url: &str, keys: &[&str], stall: Duration) -> Adapter {
    let settings = ProviderConfig {
        base_url: Some(base_url.into()),
        ..ProviderConfig::default()
    };
    let keys = keys.iter().map(|secret| key(secret)).collect();
    let mut adapter = adapter(spec, &settings, keys, None, base_url).unwrap();
    adapter.endpoint.limits = http::Limits {
        first: stall,
        stall,
        whole: 4 * stall,
    };
    adapter
}

fn hello() -> Request {
    Request {
        messages: vec![Message::User { text: "hi".into() }],
        ..Request::default()
    }
}

fn sse(events: &[serde_json::Value]) -> ResponseTemplate {
    let body: String = events
        .iter()
        .map(|event| format!("data: {event}\r\n\r\n"))
        .collect();
    ResponseTemplate::new(200).set_body_raw(body, "text/event-stream; charset=utf-8")
}

async fn serve(response: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(response)
        .mount(&server)
        .await;
    server
}

async fn collect(adapter: &Adapter) -> Result<Vec<BackendEvent>> {
    adapter.stream(hello()).await?.try_collect().await
}

fn failure(result: Result<Vec<BackendEvent>>) -> (BackendErrorKind, String, Option<Duration>) {
    match result {
        Err(Error::Backend {
            kind,
            message,
            retry_after,
            ..
        }) => (kind, message, retry_after),
        other => panic!("expected a backend error, got {other:?}"),
    }
}

fn openai_answer() -> Vec<serde_json::Value> {
    vec![
        json!({"choices": [{"index": 0, "delta": {"content": "नमस्ते"}}]}),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
    ]
}

/// Sends `head` and then stays silent. Resolves once the client hangs up.
async fn silent_server(head: &'static str) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let closed = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buffer = [0; 4096];
        let _ = socket.read(&mut buffer).await.unwrap();
        socket.write_all(head.as_bytes()).await.unwrap();
        while !matches!(socket.read(&mut buffer).await, Ok(0) | Err(_)) {}
    });
    (url, closed)
}

const FIRST_CHUNK: &str = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n\
                           data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n";

#[tokio::test]
async fn both_wire_formats_give_the_same_tool_call() {
    let anthropic = serve(sse(&[
        json!({"type": "message_start", "message": {"usage": {"input_tokens": 3}}}),
        json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "tool_use", "id": "call_1", "name": "read", "input": {}}}),
        json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "input_json_delta", "partial_json": "{\"path\": \"src/नमस्ते"}}),
        json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "input_json_delta", "partial_json": ".rs\", \"limit\": 20}"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 9}}),
        json!({"type": "message_stop"}),
    ]))
    .await;
    let openai = serve(sse(&[
        json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
            "function": {"name": "read", "arguments": "{\"path\":\"src/नमस्ते"}}]}}]}),
        json!({"choices": [{"delta": {"tool_calls": [{"index": 0,
            "function": {"arguments": ".rs\",\"limit\":20}"}}]}}]}),
        json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]}),
        json!({"choices": [], "usage": {"prompt_tokens": 3, "completion_tokens": 9, "total_tokens": 12}}),
    ]))
    .await;

    let want = ToolCall {
        id: "call_1".into(),
        name: "read".into(),
        arguments: json!({"path": "src/नमस्ते.rs", "limit": 20}),
    };
    let usage = Usage {
        input_tokens: 3,
        output_tokens: 9,
        ..Usage::default()
    };
    for adapter in [
        at("anthropic/claude-opus-5-6", &anthropic.uri(), &["k"], STALL),
        at("openai/gpt-6-sol", &openai.uri(), &["k"], STALL),
        at("deepseek/deepseek-flash", &openai.uri(), &["k"], STALL),
        at("ollama/qwen3:8b", &openai.uri(), &[], STALL),
    ] {
        let events = collect(&adapter).await.unwrap();
        let tail = &events[events.len() - 3..];
        let expected = [
            BackendEvent::ToolCall(want.clone()),
            BackendEvent::Usage(usage),
            BackendEvent::Stop(StopReason::ToolUse),
        ];
        assert_eq!(tail, expected, "{}", adapter.target.provider);
    }
}

#[test]
fn openai_itself_is_asked_through_responses_and_a_gateway_through_chat() {
    let api = |spec: &str, base_url: Option<&str>| {
        let settings = ProviderConfig {
            base_url: base_url.map(Into::into),
            ..ProviderConfig::default()
        };
        let adapter = adapter(spec, &settings, Vec::new(), None, "").unwrap();
        (adapter.target.api, adapter.endpoint.base)
    };
    for model in ["gpt-6-sol", "gpt-6.2-sol:low", "gpt-5.1-codex", "gpt-9"] {
        assert_eq!(
            api(&format!("openai/{model}"), None),
            ("responses", "https://api.openai.com/v1".into())
        );
    }
    let proxy = Some("http://proxy.test/v1/");
    for (spec, base_url) in [
        ("openai/gpt-6.2-sol", proxy),
        ("gemini/gemini-4-neon", proxy),
        ("openrouter/openai/gpt-6.2-sol", None),
    ] {
        assert_eq!(api(spec, base_url).0, "chat-completions", "{spec}");
    }
    assert_eq!(api("lan/m", proxy).1, "http://proxy.test/v1");
}

#[tokio::test]
async fn behind_another_address_every_provider_but_anthropic_is_asked_through_chat() {
    let answer =
        json!({"choices": [{"index": 0, "delta": {"content": "hi"}, "finish_reason": "stop"}]});
    for provider in providers::ALL {
        let server = serve(sse(std::slice::from_ref(&answer))).await;
        let spec = format!("{}/{}", provider.id, provider.default);
        let adapter = at(&spec, &format!("{}/v1", server.uri()), &["k"], STALL);
        let events = adapter.stream(with_tools()).await.unwrap();
        let events: Result<Vec<_>> = events.try_collect().await;
        let sent = server.received_requests().await.unwrap().remove(0);
        if provider.id == "anthropic" {
            assert_eq!(sent.url.path(), "/v1/messages");
            continue;
        }
        assert_eq!(sent.url.path(), "/v1/chat/completions", "{spec}");
        assert_eq!(sent.headers["authorization"], "Bearer k", "{spec}");
        let body: serde_json::Value = sent.body_json().unwrap();
        // Plain, or as a block that OpenRouter can keep in its cache.
        let content = body["messages"][1]["content"].to_string();
        assert!(content.contains("\"hi\""), "{spec}: {body}");
        assert_eq!(body["tools"][0]["type"], "function", "{spec}: {body}");
        assert_eq!(
            events.unwrap()[0],
            BackendEvent::Text("hi".into()),
            "{spec}"
        );
        // Some of its models have another format of their own.
        for model in catalog::ids(provider.id) {
            let api = Target::new(provider.id, model, None, false).api;
            assert_eq!(api, "chat-completions", "{}/{model}", provider.id);
        }
    }
}

#[tokio::test]
async fn the_responses_api_streams_and_fails_like_the_others() {
    let through = async |events: &[serde_json::Value]| {
        let server = serve(sse(events)).await;
        collect(&openai("openai/gpt-6.2-sol", &server, vec![key("k")])).await
    };
    let [item, text, done] = responses_answer("hi");
    let events = through(&[item, text, done.clone()]).await.unwrap();
    assert_eq!(events[0], BackendEvent::Text("hi".into()));
    assert_eq!(
        events.last(),
        Some(&BackendEvent::Stop(StopReason::EndTurn))
    );

    let error = |code: &str| json!({"code": code, "message": "x"});
    let failed =
        |code: &str| json!({"type": "response.failed", "response": {"error": error(code)}});
    let mut bare = error("context_length_exceeded");
    bare["type"] = json!("error");
    for (event, want) in [
        (done, BackendErrorKind::Malformed),
        (failed("rate_limit_exceeded"), BackendErrorKind::RateLimit),
        (failed("server_error"), BackendErrorKind::Transport),
        (bare, BackendErrorKind::ContextOverflow),
    ] {
        assert_eq!(failure(through(&[event]).await).0, want);
    }
}

#[tokio::test]
async fn a_rejected_key_falls_back_to_the_next_and_stays_there() {
    let server = MockServer::start().await;
    let rejected =
        json!({"error": {"type": "authentication_error", "message": "bad key sk-revoked"}});
    Mock::given(header("authorization", "Bearer sk-revoked"))
        .respond_with(ResponseTemplate::new(401).set_body_json(rejected))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(header("authorization", "Bearer sk-good"))
        .and(path("/chat/completions"))
        .respond_with(sse(&openai_answer()))
        .expect(2)
        .mount(&server)
        .await;

    let adapter = at(
        "openai/gpt-6-sol",
        &server.uri(),
        &["sk-revoked", "sk-good"],
        STALL,
    );
    for _ in 0..2 {
        let events = collect(&adapter).await.unwrap();
        assert_eq!(events[0], BackendEvent::Text("नमस्ते".into()));
    }

    // Saved with a stray newline, which is not sent and so not echoed.
    let revoked = at("openai/gpt-6-sol", &server.uri(), &["sk-revoked\n"], STALL);
    let (kind, message, _) = failure(collect(&revoked).await);
    assert_eq!(kind, BackendErrorKind::Auth);
    assert!(
        message.contains("[REDACTED]") && !message.contains("sk-revoked"),
        "{message}"
    );
}

#[tokio::test]
async fn a_later_credential_is_read_only_when_its_turn_comes() {
    let server = MockServer::start().await;
    for (secret, status) in [("sk-revoked", 401), ("sk-late", 403)] {
        let error = json!({"error": {"type": "authentication_error", "message": format!("bad key {secret}")}});
        Mock::given(header("authorization", format!("Bearer {secret}").as_str()))
            .respond_with(ResponseTemplate::new(status).set_body_json(error))
            .mount(&server)
            .await;
    }
    Mock::given(header("authorization", "Bearer sk-good"))
        .respond_with(sse(&openai_answer()))
        .mount(&server)
        .await;
    let with = |first: Candidate| {
        let mut adapter = at("openai/gpt-6-sol", &server.uri(), &[], STALL);
        let limits = adapter.endpoint.limits;
        let base = adapter.endpoint.base;
        adapter.endpoint =
            http::Endpoint::new("openai", &base, AUTHORIZATION, vec![first, unread()]).unwrap();
        adapter.endpoint.limits = limits;
        adapter
    };

    let mut adapter = with(key("sk-good"));
    adapter.endpoint.load = |_| panic!("the first one works");
    collect(&adapter).await.unwrap();

    let mut adapter = with(key("sk-revoked"));
    adapter.endpoint.load = |_| Box::pin(async { Ok(Secret::Key("sk-good\n".into())) });
    collect(&adapter).await.unwrap();

    // Without a second one, the user has to repair the one in use.
    for load in [
        (|_| Box::pin(async { Err(Error::Credential("locked".into())) })) as http::Load,
        |_| Box::pin(async { Ok(Secret::Key("sk-late".into())) }),
    ] {
        let mut adapter = with(key("sk-revoked"));
        adapter.endpoint.load = load;
        let (kind, message, _) = failure(collect(&adapter).await);
        assert_eq!(kind, BackendErrorKind::Auth);
        assert!(message.contains("HTTP 401"), "{message}");
    }

    // One read late is kept out of errors like the others.
    let mut adapter = with(unread());
    adapter.endpoint.load = |_| Box::pin(async { Ok(Secret::Key("sk-late".into())) });
    let (_, message, _) = failure(collect(&adapter).await);
    assert!(
        message.contains("[REDACTED]") && !message.contains("sk-late"),
        "{message}"
    );
}

/// A signed-in ChatGPT plan. `valid_for` is in seconds.
fn login(access: &str, valid_for: i64) -> Candidate {
    let mut credential = key("");
    credential.summary.id = "openai/chatgpt".into();
    credential.summary.kind = "oauth".into();
    credential.secret = Some(Secret::OAuth {
        access: access.into(),
        refresh: Some("refresh".into()),
        expires_at: Some(chrono::Utc::now() + chrono::Duration::seconds(valid_for)),
        registration: None,
    });
    credential
}

/// Talks to `server` as if it were OpenAI itself.
fn openai(model: &str, server: &MockServer, credentials: Vec<Candidate>) -> Adapter {
    let settings = ProviderConfig::default();
    let mut adapter = adapter(model, &settings, credentials, None, "").unwrap();
    assert_eq!(adapter.endpoint.base, "https://api.openai.com/v1");
    adapter.endpoint.base = server.uri();
    adapter
}

/// What a request to a ChatGPT plan says once it is unpacked.
fn unpacked(sent: &wiremock::Request) -> serde_json::Value {
    assert_eq!(sent.headers["content-encoding"], "zstd");
    let body = zstd::decode_all(sent.body.as_slice()).unwrap();
    serde_json::from_slice(&body).unwrap()
}

fn with_tools() -> Request {
    Request {
        system: vec!["Be brief.".into()],
        tools: vec![crate::protocol::ToolSpec {
            name: "read".into(),
            description: "d".into(),
            input_schema: json!({"type": "object"}),
        }],
        max_tokens: 9,
        ..hello()
    }
}

fn responses_answer(text: &str) -> [serde_json::Value; 3] {
    [
        json!({"type": "response.output_item.added", "output_index": 0,
            "item": {"type": "message", "id": "msg_1", "role": "assistant", "content": []}}),
        json!({"type": "response.output_text.delta", "item_id": "msg_1", "output_index": 0,
            "content_index": 0, "delta": text}),
        json!({"type": "response.completed", "response": {"usage": {"input_tokens": 3, "output_tokens": 1}}}),
    ]
}

fn plan_answer() -> ResponseTemplate {
    sse(&responses_answer("from the plan"))
}

#[tokio::test]
async fn a_chatgpt_plan_gets_only_what_it_accepts_whatever_the_model() {
    for model in ["openai/gpt-6-sol", "openai/gpt-6.2-sol"] {
        let server = serve(plan_answer()).await;
        let adapter = openai(model, &server, vec![login("access", 3600)]);
        let answer: Vec<_> = adapter
            .stream(with_tools())
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(answer[0], BackendEvent::Text("from the plan".into()));
        assert!(adapter.on_plan());

        let sent = &server.received_requests().await.unwrap()[0];
        assert_eq!(sent.url.path(), "/responses");
        assert_eq!(sent.headers["authorization"], "Bearer access");
        let body = unpacked(sent);
        let tools = json!([{"type": "function", "name": "read", "description": "d",
            "parameters": {"type": "object"}, "strict": false}]);
        let want = json!({
            "model": model.strip_prefix("openai/"),
            "input": [
                {"type": "additional_tools", "role": "developer", "tools": tools},
                {"type": "message", "role": "developer", "content": "Be brief."},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
            ],
            "stream": true,
            "store": false,
            "include": ["reasoning.encrypted_content"],
        });
        assert_eq!(body, want);
    }
}

#[tokio::test]
async fn a_chatgpt_plan_gets_the_effort_too() {
    let server = serve(plan_answer()).await;
    let plan = vec![login("access", 3600)];
    let adapter = openai("openai/gpt-6-sol:high", &server, plan);
    drop(adapter.stream(hello()).await.unwrap());
    let sent = &server.received_requests().await.unwrap()[0];
    assert_eq!(unpacked(sent)["reasoning"], json!({"effort": "high"}));
}

#[tokio::test]
async fn a_key_and_a_plan_each_get_their_own_request_in_the_order_given() {
    let refused = || ResponseTemplate::new(401).set_body_json(json!({"detail": "not accepted"}));
    let metered = || sse(&responses_answer("from the key"));
    for (first, second, plan, key_answer, text, on_plan) in [
        (
            key("sk"),
            login("access", 3600),
            plan_answer(),
            refused(),
            "from the plan",
            true,
        ),
        (
            login("access", 3600),
            key("sk"),
            refused(),
            metered(),
            "from the key",
            false,
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(path("/responses"))
            .and(header("authorization", "Bearer access"))
            .respond_with(plan)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/responses"))
            .and(header("authorization", "Bearer sk"))
            .respond_with(key_answer)
            .expect(1)
            .mount(&server)
            .await;
        let adapter = openai("openai/gpt-6-sol", &server, vec![first, second]);
        let events = collect(&adapter).await.unwrap();
        assert_eq!(events[0], BackendEvent::Text(text.into()));
        assert_eq!(adapter.on_plan(), on_plan);
    }
}

#[tokio::test]
async fn a_login_that_runs_out_during_a_session_is_renewed_once() {
    let server = MockServer::start().await;
    Mock::given(header("authorization", "Bearer renewed-access"))
        .respond_with(plan_answer())
        .expect(2)
        .mount(&server)
        .await;
    let mut adapter = openai("openai/gpt-6-sol", &server, vec![login("old", 0)]);
    adapter.endpoint.load =
        |_| Box::pin(async { Ok(login("renewed-access", 3600).secret.unwrap()) });
    collect(&adapter).await.unwrap();
    adapter.endpoint.load = |_| panic!("the new one is still good");
    collect(&adapter).await.unwrap();
}

#[tokio::test]
async fn a_login_that_cannot_be_renewed_is_a_credential_error_or_the_next_credential() {
    let server = serve(sse(&responses_answer("hi"))).await;
    for (others, answers) in [(vec![], false), (vec![key("sk")], true)] {
        let credentials = [vec![login("old", 0)], others].concat();
        let mut adapter = openai("openai/gpt-6-sol", &server, credentials);
        adapter.endpoint.load =
            |_| Box::pin(async { Err(Error::Credential("sign in again".into())) });
        match collect(&adapter).await {
            Ok(_) => assert!(answers),
            Err(error) => assert!(!answers && matches!(error, Error::Credential(_))),
        }
    }
}

#[tokio::test]
async fn a_key_that_pays_instead_of_a_login_is_announced_once() {
    let server = MockServer::start().await;
    let refused = json!({"error": {"message": "token revoked"}});
    for (secret, response) in [
        ("access", ResponseTemplate::new(401).set_body_json(refused)),
        ("sk", sse(&responses_answer("hi"))),
        ("renewed", plan_answer()),
    ] {
        Mock::given(header("authorization", format!("Bearer {secret}").as_str()))
            .respond_with(response)
            .mount(&server)
            .await;
    }
    let start = |credentials| openai("openai/gpt-6-sol", &server, credentials);

    let rejected = start(vec![login("access", 3600), key("sk")]);
    let mut ended = start(vec![login("old", 0), key("sk")]);
    ended.endpoint.load =
        |_| Box::pin(async { Err(Error::Credential("the sign-in has ended".into())) });
    let mut skipped = start(vec![key("sk")]);
    skipped.endpoint.lost_login = Some("the keyring is locked".to_owned()).into();
    for (adapter, reason) in [
        (rejected, "token revoked"),
        (ended, "the sign-in has ended"),
        (skipped, "the keyring is locked"),
    ] {
        collect(&adapter).await.unwrap();
        let told = adapter.notice().expect(reason);
        assert!(told.contains(reason) && told.contains("id-2"), "{told}");
        collect(&adapter).await.unwrap();
        assert_eq!(adapter.notice(), None);
    }

    // Nothing was lost, or another login took over.
    let first = vec![key("sk"), login("access", 3600)];
    let second = vec![login("access", 3600), login("renewed", 3600)];
    for credentials in [first, second] {
        let adapter = start(credentials);
        collect(&adapter).await.unwrap();
        assert_eq!(adapter.notice(), None);
    }
}

#[test]
fn a_key_that_travels_without_encryption_is_announced_once_for_each_address() {
    let told = |url: &str, keys: &[&str]| at("lan/m", url, keys, STALL).notice();
    let text = told("http://me:hidden@10.9.8.7:8080/v1", &["sk-own"]).unwrap();
    assert!(
        text.contains("id-6") && text.contains("10.9.8.7:8080"),
        "{text}"
    );
    assert!(
        !text.contains("hidden") && !text.contains("sk-own"),
        "{text}"
    );
    // Another model or a new chat at the same address says nothing new.
    assert_eq!(told("http://10.9.8.7:8080/v1", &["sk-own"]), None);
    assert!(told("HTTP://models.lan/v1", &["sk-own"]).is_some());
    for (url, keys) in [
        ("https://models.example/v1", &["sk-own"][..]),
        ("http://127.0.0.1:8080/v1", &["sk-own"]),
        ("http://localhost:8080/v1", &["sk-own"]),
        ("http://[::1]:8080/v1", &["sk-own"]),
        ("http://10.9.8.8:8080/v1", &[]),
    ] {
        assert_eq!(told(url, keys), None, "{url}");
    }
}

#[tokio::test]
async fn an_account_that_may_not_use_the_model_makes_way_for_the_next() {
    let server = MockServer::start().await;
    let error = json!({"error": {"code": "model_not_found", "type": "invalid_request_error",
        "message": "Project `p` does not have access to model `gpt-6-sol`"}});
    for secret in ["sk-work", "plan-token"] {
        Mock::given(header("authorization", format!("Bearer {secret}").as_str()))
            .respond_with(ResponseTemplate::new(403).set_body_json(&error))
            .mount(&server)
            .await;
    }
    Mock::given(header("authorization", "Bearer sk-own"))
        .respond_with(plan_answer())
        .mount(&server)
        .await;
    let with = |credentials| openai("openai/gpt-6-sol", &server, credentials);

    collect(&with(vec![key("sk-work"), key("sk-own")]))
        .await
        .unwrap();
    // The key costs money, so its owner has to hear why it is used.
    let adapter = with(vec![login("plan-token", 3600), key("sk-own")]);
    collect(&adapter).await.unwrap();
    let told = adapter.notice().unwrap();
    assert!(told.contains("access to model"), "{told}");

    let (kind, message, _) = failure(collect(&with(vec![key("sk-work")])).await);
    assert_eq!(kind, BackendErrorKind::NoAccess);
    assert!(!message.contains("Reconnect"), "{message}");
}

#[tokio::test]
async fn a_key_whose_budget_is_spent_makes_way_for_the_next() {
    let server = MockServer::start().await;
    let error = json!({"error": {"code": 403, "message": "Key limit exceeded (weekly limit).",
        "metadata": {"limit_source": "openrouter_key_limit"}}});
    Mock::given(header("authorization", "Bearer sk-spent"))
        .respond_with(ResponseTemplate::new(403).set_body_json(error))
        .mount(&server)
        .await;
    Mock::given(header("authorization", "Bearer sk-fresh"))
        .respond_with(sse(&openai_answer()))
        .mount(&server)
        .await;
    let with = |keys: &[&str]| at("openrouter/x/m", &server.uri(), keys, STALL);
    collect(&with(&["sk-spent", "sk-fresh"])).await.unwrap();

    let (kind, message, _) = failure(collect(&with(&["sk-spent"])).await);
    assert_eq!(kind, BackendErrorKind::Spent);
    assert!(!message.contains("Reconnect"), "{message}");
    assert!(message.contains("openrouter.ai/settings/keys"), "{message}");
}

/// An OpenRouter that takes one key for revoked and answers when the balance covers `max_tokens`.
async fn with_credit(balance: Arc<AtomicU32>, revoked: Arc<AtomicBool>) -> MockServer {
    let server = MockServer::start().await;
    let respond = move |request: &wiremock::Request| {
        let body: serde_json::Value = request.body_json().unwrap();
        let first = request.headers["authorization"] == "Bearer sk-first";
        if first && revoked.load(Ordering::Relaxed) {
            return ResponseTemplate::new(401);
        }
        if first && body["max_tokens"].as_u64().unwrap() > balance.load(Ordering::Relaxed).into() {
            let error = json!({"error": {"code": 402, "message": "x",
                "metadata": {"limit_source": "openrouter_credits"}}});
            return ResponseTemplate::new(402).set_body_json(error);
        }
        sse(&openai_answer())
    };
    Mock::given(wiremock::matchers::any())
        .respond_with(respond)
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn what_an_account_could_pay_for_is_asked_for_from_then_on() {
    let balance = Arc::new(AtomicU32::new(40_000));
    let revoked = Arc::new(AtomicBool::new(false));
    let server = with_credit(balance.clone(), revoked.clone()).await;
    let start = || {
        let keys = ["sk-first", "sk-second"];
        let spec = "openrouter/anthropic/claude-opus-5.6";
        at(spec, &server.uri(), &keys, STALL)
    };
    let adapter = start();
    let longest = || adapter.capabilities().max_output;
    let ask = async |max_tokens| {
        let request = Request {
            max_tokens,
            ..hello()
        };
        match adapter.stream(request).await {
            Ok(_) => None,
            Err(error) => Some(failure(Err(error)).0),
        }
    };
    assert_eq!(longest(), 128_000);
    assert_eq!(ask(128_000).await, Some(BackendErrorKind::TooDear));
    assert_eq!(longest(), 128_000, "nothing shorter was accepted yet");
    assert_eq!(ask(32_000).await, None);
    assert_eq!(longest(), 32_000);
    // Short because little room was left, not for want of credit.
    assert_eq!(ask(1_024).await, None);
    assert_eq!(longest(), 32_000);

    balance.store(10_000, Ordering::Relaxed);
    assert_eq!(ask(32_000).await, Some(BackendErrorKind::TooDear));
    assert_eq!(ask(8_000).await, None);
    assert_eq!(longest(), 8_000);

    assert_eq!(start().capabilities().max_output, 128_000, "a new chat");
    revoked.store(true, Ordering::Relaxed);
    assert_eq!(ask(1_024).await, None);
    assert_eq!(longest(), 128_000, "another account");
}

#[test]
fn a_login_is_never_sent_to_a_proxy() {
    let settings = ProviderConfig {
        base_url: Some("http://proxy.test/v1".into()),
        ..ProviderConfig::default()
    };
    let credentials = vec![login("access", 3600)];
    let adapter = adapter("openai/gpt-6-sol", &settings, credentials, None, "").unwrap();
    assert!(!adapter.plan);
}

#[tokio::test]
async fn a_plan_that_says_no_is_told_apart() {
    use BackendErrorKind::*;
    for (status, code, want, part) in [
        (
            429,
            "subscription_sharing_usage_limit_exceeded",
            Unavailable,
            "chatgpt.com/settings/usage",
        ),
        (
            403,
            "subscription_sharing_user_not_eligible",
            Unavailable,
            "another provider",
        ),
        (
            503,
            "subscription_sharing_usage_unavailable",
            Transport,
            "x (",
        ),
        (
            400,
            "subscription_sharing_unsupported_capability",
            InvalidRequest,
            "tools[0]",
        ),
        (
            403,
            "subscription_sharing_route_not_supported",
            InvalidRequest,
            "route",
        ),
        (401, "subscription_sharing_invalid_user", Auth, "Reconnect"),
    ] {
        let error = json!({"code": code, "message": "x", "param": "tools[0]"});
        let failed = json!({"type": "response.failed", "response": {"error": error}});
        let refused = ResponseTemplate::new(status).set_body_json(json!({"error": error}));
        // A limit can also be reached after the answer began.
        let late = (status == 429).then(|| sse(&[failed]));
        for response in [Some(refused), late].into_iter().flatten() {
            let server = serve(response).await;
            let adapter = openai("openai/gpt-6.2-sol", &server, vec![login("access", 3600)]);
            let (kind, message, _) = failure(collect(&adapter).await);
            assert_eq!(kind, want, "{code}");
            assert!(
                message.contains(part) && message.contains(code),
                "{message}"
            );
        }
    }
}

#[tokio::test]
async fn a_plan_that_opens_again_says_when() {
    let error = json!({"code": "subscription_sharing_usage_limit_exceeded", "message": "x",
        "resets_in_seconds": 7200});
    let refused = ResponseTemplate::new(429).set_body_json(json!({"error": error}));
    let server = serve(refused).await;
    let adapter = openai("openai/gpt-6.2-sol", &server, vec![login("access", 3600)]);
    let (kind, message, after) = failure(collect(&adapter).await);
    assert_eq!(
        kind,
        BackendErrorKind::RateLimit,
        "it is waited for if that is soon"
    );
    assert_eq!(after, Some(Duration::from_secs(7200)));
    assert!(
        message.contains("opens again in 2 h") && message.contains("chatgpt.com/settings/usage"),
        "{message}"
    );
}

#[tokio::test]
async fn anthropic_gets_its_own_headers() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/messages"))
        .and(header("x-api-key", "sk-ant"))
        .and(header("anthropic-version", "2026-10-21"))
        .respond_with(sse(&claude(
            &[json!({"type": "tool_use", "id": "t", "name": "ls", "input": {}})],
            "tool_use",
        )))
        .mount(&server)
        .await;
    for base in [server.uri(), format!("{}/v1/", server.uri())] {
        let adapter = at("anthropic/claude-opus-5-6", &base, &["sk-ant\n"], STALL);
        assert!(collect(&adapter).await.is_ok(), "{base}");
    }
}

#[tokio::test]
async fn a_rate_limit_says_when_to_retry() {
    let body = json!({"error": {"type": "rate_limit_error", "message": "slow down"}});
    let limited = ResponseTemplate::new(429)
        .insert_header("retry-after", "12")
        .set_body_json(body);
    let server = serve(limited).await;
    for spec in ["anthropic/claude-opus-5-6", "deepseek/deepseek-flash"] {
        let error = failure(collect(&at(spec, &server.uri(), &["k"], STALL)).await);
        assert_eq!(error.0, BackendErrorKind::RateLimit);
        assert_eq!(error.2, Some(Duration::from_secs(12)));
    }
}

#[tokio::test]
async fn a_limit_that_resets_much_later_says_so() {
    const WEEK: Duration = Duration::from_secs(7 * 24 * 60 * 60);
    let at_unix = (chrono::Utc::now() + WEEK).timestamp();
    let body = |error: serde_json::Value| {
        ResponseTemplate::new(429).set_body_json(json!({"error": error}))
    };
    let openrouter = json!({"code": 429, "message": "Rate limit exceeded: free-models-per-day",
        "metadata": {"headers": {"X-RateLimit-Reset": (at_unix * 1000).to_string()}}});
    for response in [
        body(json!({"message": "usage limit"})).insert_header("retry-after", "604800"),
        body(json!({"message": "slow down"}))
            .insert_header("x-ratelimit-reset", at_unix.to_string().as_str()),
        body(json!({"message": "The usage limit has been reached", "resets_in_seconds": 604_800})),
        body(openrouter),
    ] {
        let server = serve(response).await;
        let (kind, message, after) =
            failure(collect(&at("lan/m", &server.uri(), &["k"], STALL)).await);
        assert_eq!(kind, BackendErrorKind::RateLimit, "{message}");
        let after = after.expect("no reset time");
        assert!(
            WEEK - after < Duration::from_secs(60),
            "{after:?} {message}"
        );
    }
    // Gemini suggests seconds even when the day's allowance is gone.
    let daily = json!({"code": 429, "message": "quota", "details": [
        {"violations": [{"quotaId": "GenerateRequestsPerDayPerProjectPerModel-FreeTier"}]},
        {"retryDelay": "34s"}]});
    let server = serve(body(daily)).await;
    let error = failure(collect(&at("gemini/gemini-4-neon", &server.uri(), &["k"], STALL)).await);
    assert_eq!(error.0, BackendErrorKind::Unavailable);
}

#[tokio::test]
async fn an_error_inside_the_stream_is_the_last_item() {
    let anthropic = serve(sse(&[
        json!({"type": "message_start", "message": {"usage": {"input_tokens": 3}}}),
        json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}),
        json!({"type": "message_stop"}),
    ]))
    .await;
    let mut late = openai_answer();
    late.insert(1, json!({"error": {"code": 429, "message": "k ran out"}, "choices": [{"finish_reason": "error"}]}));
    let openrouter = serve(sse(&late)).await;
    for (spec, server, want) in [
        (
            "anthropic/claude-opus-5-6",
            &anthropic,
            BackendErrorKind::Transport,
        ),
        ("openrouter/x/y", &openrouter, BackendErrorKind::RateLimit),
    ] {
        let adapter = at(spec, &server.uri(), &["secret"], STALL);
        let mut items: Vec<_> = adapter.stream(hello()).await.unwrap().collect().await;
        assert_eq!(items.len(), 2, "{items:?}");
        assert_eq!(failure(items.remove(1).map(|event| vec![event])).0, want);
    }
}

#[tokio::test]
async fn an_unfinished_or_unreadable_answer_is_an_error() {
    let raw = |body: &str, kind: &str| ResponseTemplate::new(200).set_body_raw(body, kind);
    let stream = "text/event-stream";
    for (response, want) in [
        (sse(&openai_answer()[..1]), BackendErrorKind::Transport),
        (
            raw("data: {\"choices\": [\n\n", stream),
            BackendErrorKind::Malformed,
        ),
        (
            raw("<html>Sign in</html>", "text/html"),
            BackendErrorKind::Malformed,
        ),
        (
            raw(
                "{\"error\": {\"message\": \"no\", \"code\": 401}}",
                "application/json",
            ),
            BackendErrorKind::Auth,
        ),
        (
            ResponseTemplate::new(302).insert_header("location", "https://example.invalid/"),
            BackendErrorKind::InvalidRequest,
        ),
    ] {
        let server = serve(response).await;
        let adapter = at("lan/model", &server.uri(), &["k"], STALL);
        assert_eq!(failure(collect(&adapter).await).0, want);
    }
}

fn chat(delta: serde_json::Value, reason: Option<&str>) -> serde_json::Value {
    json!({"choices": [{"index": 0, "delta": delta, "finish_reason": reason}]})
}

fn claude(blocks: &[serde_json::Value], reason: &str) -> Vec<serde_json::Value> {
    let mut events: Vec<_> = blocks
        .iter()
        .enumerate()
        .map(|(at, block)| json!({"type": "content_block_start", "index": at, "content_block": block}))
        .collect();
    events.push(json!({"type": "message_delta", "delta": {"stop_reason": reason}}));
    events.push(json!({"type": "message_stop"}));
    events
}

async fn ending(spec: &str, response: ResponseTemplate) -> std::result::Result<StopReason, String> {
    let server = serve(response).await;
    match collect(&at(spec, &server.uri(), &["k"], STALL)).await {
        Ok(events) => match events.last() {
            Some(BackendEvent::Stop(stop)) => Ok(*stop),
            other => panic!("{other:?}"),
        },
        Err(error) => {
            let (kind, message, _) = failure(Err(error));
            Err(format!("{kind:?}: {message}"))
        }
    }
}

#[tokio::test]
async fn every_ending_is_told_apart() {
    let text = || chat(json!({"content": "hi"}), None);
    let end = |reason: &str| chat(json!({}), Some(reason));
    for (events, want) in [
        (vec![text(), end("stop")], StopReason::EndTurn),
        (vec![text(), end("length")], StopReason::MaxTokens),
        (
            vec![text(), end("model_context_window_exceeded")],
            StopReason::MaxTokens,
        ),
        (vec![end("content_filter")], StopReason::Refused),
        (
            vec![end("content_filter: PROHIBITED_CONTENT")],
            StopReason::Refused,
        ),
        (vec![end("sensitive")], StopReason::Refused),
        (
            vec![chat(json!({"refusal": "I can't help."}), None), end("stop")],
            StopReason::Refused,
        ),
    ] {
        let got = ending("lan/model", sse(&events)).await;
        assert_eq!(got, Ok(want), "{events:?}");
    }
    let refused = sse(&claude(&[], "refusal"));
    assert_eq!(
        ending("anthropic/claude-opus-5-6", refused).await,
        Ok(StopReason::Refused)
    );
}

#[tokio::test]
async fn an_answer_that_says_nothing_is_an_error_worth_retrying() {
    let end = |reason: &str| chat(json!({}), Some(reason));
    let thinking = json!({"type": "thinking", "thinking": "", "signature": "s"});
    let mut reasoned = claude(&[thinking], "end_turn");
    reasoned.insert(
        1,
        json!({"type": "content_block_delta", "index": 0,
        "delta": {"type": "thinking_delta", "thinking": "hm"}}),
    );
    let opus = "anthropic/claude-opus-5-6";
    for (spec, events, want) in [
        (
            "lan/model",
            vec![end("stop")],
            "Malformed: the answer was empty",
        ),
        (
            "lan/model",
            vec![chat(json!({"content": " \n"}), None), end("stop")],
            "Malformed: the answer was empty",
        ),
        (
            "lan/model",
            vec![chat(json!({"reasoning_content": "hm"}), None), end("stop")],
            "Malformed: the model reasoned but gave no answer",
        ),
        (
            opus,
            claude(&[], "end_turn"),
            "Malformed: the answer was empty",
        ),
        (
            opus,
            reasoned,
            "Malformed: the model reasoned but gave no answer",
        ),
        ("lan/model", vec![end("network_error")], "Transport: "),
        (
            "lan/model",
            vec![
                chat(json!({"content": "hi"}), None),
                end("function_call_filter: MALFORMED_FUNCTION_CALL"),
            ],
            "Malformed: ",
        ),
    ] {
        let got = ending(spec, sse(&events)).await.unwrap_err();
        assert!(got.starts_with(want), "{got}");
    }
}

#[tokio::test]
async fn a_policy_error_is_a_refusal() {
    let error =
        json!({"error": {"code": "content_filter", "message": "The response was filtered."}});
    let rejected = ResponseTemplate::new(400).set_body_json(&error);
    let flagged = json!({"error": {"code": 403, "message": "The response was filtered.",
        "metadata": {"reasons": ["violence"], "flagged_input": "x"}}});
    let flagged = ResponseTemplate::new(403).set_body_json(flagged);
    for response in [rejected, sse(&[error]), flagged] {
        let server = serve(response).await;
        let events = collect(&at("lan/model", &server.uri(), &["k"], STALL))
            .await
            .unwrap();
        assert_eq!(
            events,
            [
                BackendEvent::Text("The response was filtered.".into()),
                BackendEvent::Stop(StopReason::Refused)
            ]
        );
    }
}

/// Answers at once with headers, then sends a comment every few milliseconds and never an answer.
async fn chattering_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n";
        socket.write_all(head.as_bytes()).await.unwrap();
        while socket.write_all(b": keep-alive\n\n").await.is_ok() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    url
}

#[tokio::test]
async fn keep_alive_bytes_do_not_hold_an_answer_open_for_ever() {
    let adapter = at(
        "lan/model",
        &chattering_server().await,
        &[],
        Duration::from_millis(100),
    );
    let result = tokio::time::timeout(Duration::from_secs(3), collect(&adapter))
        .await
        .expect("still waiting");
    assert_eq!(failure(result).0, BackendErrorKind::Timeout);
}

#[tokio::test]
async fn a_slow_start_is_allowed_more_silence_than_a_stopped_answer() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buffer = [0; 4096];
        let _ = socket.read(&mut buffer).await.unwrap();
        let (head, chunk) = FIRST_CHUNK.split_at(FIRST_CHUNK.find("data").unwrap());
        // Some servers send their headers at once and only then load the model.
        for part in [head, chunk] {
            socket.write_all(part.as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    });
    let mut adapter = at("lan/model", &url, &[], STALL);
    adapter.endpoint.limits.stall = Duration::from_millis(50);
    let mut stream = adapter.stream(hello()).await.unwrap();
    assert_eq!(
        stream.next().await.unwrap().unwrap(),
        BackendEvent::Text("hi".into())
    );
    let error = failure(stream.next().await.unwrap().map(|event| vec![event]));
    assert_eq!(error.0, BackendErrorKind::Timeout);
}

#[test]
fn local_servers_get_longer_to_start() {
    let first = |url: &str| {
        let settings = ProviderConfig {
            base_url: Some(url.into()),
            ..ProviderConfig::default()
        };
        adapter("lan/m", &settings, Vec::new(), None, "")
            .unwrap()
            .endpoint
            .limits
            .first
    };
    let remote = first("https://api.groq.com/openai/v1");
    for local in [
        "http://localhost:11434/v1",
        "http://[::1]:8080",
        "http://192.168.1.9:8000/v1",
        "http://gpu-box:8000/v1",
        "http://gpu-box.local/v1",
    ] {
        assert!(first(local) >= 4 * remote, "{local}");
    }
}

#[tokio::test]
async fn silence_times_out_before_and_during_the_answer() {
    let stall = Duration::from_millis(100);
    for (head, received) in [("", 0), (FIRST_CHUNK, 1)] {
        let (url, _closed) = silent_server(head).await;
        let adapter = at("lan/model", &url, &[], stall);
        let mut items: Vec<_> = match adapter.stream(hello()).await {
            Ok(stream) => stream.collect().await,
            Err(error) => vec![Err(error)],
        };
        assert_eq!(items.len(), received + 1);
        let last = items.pop().unwrap().map(|event| vec![event]);
        assert_eq!(failure(last).0, BackendErrorKind::Timeout);
    }
}

#[tokio::test]
async fn dropping_the_stream_hangs_up() {
    let (url, closed) = silent_server(FIRST_CHUNK).await;
    let mut stream = at("lan/model", &url, &[], STALL)
        .stream(hello())
        .await
        .unwrap();
    assert!(matches!(
        stream.next().await,
        Some(Ok(BackendEvent::Text(_)))
    ));
    drop(stream);
    tokio::time::timeout(STALL, closed)
        .await
        .expect("still connected")
        .unwrap();
}

#[tokio::test]
async fn a_stopped_local_server_says_how_to_start_it() {
    // Building it asks for no credential: `auth::resolve` is never called.
    let mut config = Config::default();
    let settings = ProviderConfig {
        base_url: Some("http://127.0.0.1:1/v1".into()),
        context_window: Some(64_000),
        ..ProviderConfig::default()
    };
    config.providers.insert("ollama".into(), settings);
    let backend = build("ollama/hf.co/org/qwen3:8b", &config).await.unwrap();
    assert_eq!(
        (backend.provider(), backend.model()),
        ("ollama", "hf.co/org/qwen3:8b")
    );
    assert_eq!(backend.family(), "qwen");
    let capabilities = backend.capabilities();
    assert!(capabilities.local);
    assert_eq!(capabilities.context_window, 64_000);

    let error = backend
        .stream(hello())
        .await
        .err()
        .expect("nothing listens on port 1");
    assert!(matches!(
        &error,
        Error::Backend {
            kind: BackendErrorKind::Unavailable,
            ..
        }
    ));
    assert!(error.to_string().contains("ollama serve"), "{error}");
}

#[tokio::test]
async fn ollama_answers_with_no_credential_anywhere() {
    let server = MockServer::start().await;
    let shown = json!({"capabilities": ["tools", "vision"], "parameters": "num_ctx 16000",
        "model_info": {"qwen3.context_length": 40_000}});
    Mock::given(path("/api/show"))
        .respond_with(ResponseTemplate::new(200).set_body_json(shown))
        .mount(&server)
        .await;
    Mock::given(path("/v1/chat/completions"))
        .respond_with(sse(&openai_answer()))
        .mount(&server)
        .await;
    let mut config = Config::default();
    let settings = ProviderConfig {
        base_url: Some(server.uri()),
        ..ProviderConfig::default()
    };
    config.providers.insert("ollama".into(), settings);

    // `auth::resolve` would panic here, so this also proves it is not asked.
    let backend = build("ollama/qwen3:8b", &config).await.unwrap();
    assert_eq!(backend.capabilities().context_window, 16_000);
    let events: Vec<_> = backend
        .stream(hello())
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(
        events.last(),
        Some(&BackendEvent::Stop(StopReason::EndTurn))
    );
    for request in server.received_requests().await.unwrap() {
        assert!(!request.headers.contains_key("authorization"));
    }
}

#[tokio::test]
async fn specs_split_at_the_first_slash() {
    assert_eq!(
        split("openrouter/anthropic/claude").unwrap(),
        ("openrouter", "anthropic/claude")
    );
    for bad in ["claude", "/x", "openai/", ""] {
        assert!(matches!(split(bad), Err(Error::Config(_))), "{bad}");
    }
    let unknown = build("nowhere/model", &Config::default())
        .await
        .err()
        .unwrap();
    assert!(
        unknown.to_string().contains("[providers.nowhere]"),
        "{unknown}"
    );
}

/// A credential from the keyring, or from a variable when `source` names one.
fn held(provider: &str, source: &str) -> CredentialSummary {
    CredentialSummary {
        provider: provider.into(),
        source: source.into(),
        ..key("k").summary
    }
}

#[test]
fn usable_puts_accounts_first_and_local_models_last() {
    let saved = ["openrouter", "gemini", "gemini", "custom"].map(|id| held(id, "keyring"));
    assert_eq!(
        rank(&saved, vec!["qwen3:8b".into()]).0,
        [
            "gemini/gemini-4-neon",
            "openrouter/anthropic/claude-opus-5.6",
            "ollama/qwen3:8b"
        ]
    );
    assert_eq!(rank(&[], vec!["qwen3:8b".into()]).0, ["ollama/qwen3:8b"]);
    assert!(rank(&[], Vec::new()).0.is_empty());
}

#[test]
fn a_variable_that_happens_to_be_set_does_not_choose_the_first_model() {
    let local = || vec!["qwen3:8b".to_owned()];
    // The five variables of before, in the order of before.
    let five = STARTS.map(|source| {
        let provider = source["env:".len()..].strip_suffix("_API_KEY").unwrap();
        held(&provider.to_lowercase(), source)
    });
    let (chosen, stray) = rank(&five, local());
    let order: Vec<_> = chosen.iter().map(|spec| split(spec).unwrap().0).collect();
    assert_eq!(
        order,
        [
            "anthropic",
            "openai",
            "gemini",
            "deepseek",
            "openrouter",
            "ollama"
        ]
    );
    assert_eq!(stray, []);

    // Any other one comes after what runs on this machine, whatever its provider.
    for (provider, source) in [
        ("groq", "env:GROQ_API_KEY"),
        ("gemini", "env:GOOGLE_API_KEY"),
    ] {
        let default = providers::find(provider).unwrap().default;
        let spec = format!("{provider}/{default}");
        let from_env = held(provider, source);
        let (chosen, stray) = rank(std::slice::from_ref(&from_env), local());
        assert_eq!(
            (chosen, stray),
            (
                local().iter().map(|id| format!("ollama/{id}")).collect(),
                vec![(spec.clone(), source["env:".len()..].to_owned())]
            )
        );
        // One that the user saved is a choice.
        let saved = [from_env, held(provider, "keyring")];
        assert_eq!(rank(&saved, Vec::new()), (vec![spec], vec![]));
    }
}

#[test]
fn ollama_cloud_models_are_neither_local_nor_free() {
    let settings = ProviderConfig::default();
    for (model, local) in [
        ("qwen3:8b", true),
        ("qwen3-coder:480b-cloud", false),
        ("glm:cloud", false),
    ] {
        assert_eq!(
            capabilities("ollama", model, &settings, None).local,
            local,
            "{model}"
        );
        let price = price_usd("ollama", model, &Usage::default());
        assert_eq!(price.as_deref(), local.then_some("0"), "{model}");
    }
}

#[test]
fn settings_override_known_limits() {
    let mut settings = ProviderConfig::default();
    let read =
        |settings: &ProviderConfig| capabilities("anthropic", "claude-opus-5-6", settings, None);
    assert_eq!(
        (read(&settings).context_window, read(&settings).max_output),
        (1_000_000, 128_000)
    );
    settings.max_output = Some(400_000);
    assert_eq!(read(&settings).max_output, 400_000);
    settings.context_window = Some(50_000);
    assert_eq!(
        (read(&settings).context_window, read(&settings).max_output),
        (50_000, 50_000)
    );
    settings.max_output = Some(9);
    assert_eq!(read(&settings).max_output, 9);
}

#[test]
fn the_listed_limit_of_an_answer_counts_unless_it_is_most_of_the_window() {
    for (provider, model, want) in [
        ("anthropic", "claude-opus-5-6", 128_000),
        ("gemini", "gemini-4-neon", 65_536),
        // 262,144 of 262,144.
        ("mistral", "mistral-medium-latest", 32_000),
        // 393,216 of 1,048,576.
        ("deepseek", "deepseek-v4-pro", 256_000),
    ] {
        let read = capabilities(provider, model, &ProviderConfig::default(), None);
        assert_eq!(read.max_output, want, "{provider}/{model}");
    }
    assert_eq!(longest_answer(20_000, 10_000), 10_000);
    assert_eq!(longest_answer(100_000, 50_000), 50_000, "half is a limit");
    assert_eq!(longest_answer(100_000, 50_001), 32_000);
    assert_eq!(longest_answer(8_192, 8_192), 8_192);
}

#[tokio::test]
async fn an_effort_goes_out_in_each_providers_own_field() {
    for (spec, field, value) in [
        (
            "anthropic/m:high",
            "output_config",
            json!({"effort": "high"}),
        ),
        ("openrouter/a/m:low", "reasoning", json!({"effort": "low"})),
        ("deepseek/m:max", "reasoning_effort", json!("max")),
        // A size, not an effort.
        ("ollama/m:medium", "reasoning_effort", json!(null)),
    ] {
        let server = serve(sse(&[])).await;
        let adapter = at(spec, &server.uri(), &["k"], STALL);
        let _ = collect(&adapter).await;
        let sent = server.received_requests().await.unwrap();
        let body: serde_json::Value = sent[0].body_json().unwrap();
        assert_eq!(body[field], value, "{spec}");
        assert!(!body["model"].as_str().unwrap().contains("high"), "{spec}");
    }
}
