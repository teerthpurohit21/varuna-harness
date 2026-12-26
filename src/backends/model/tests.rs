//! The adapters over real HTTP, against local servers only.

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

const STALL: Duration = Duration::from_secs(10);

fn key(secret: &str) -> Credential {
    Credential {
        summary: CredentialSummary {
            id: format!("id-{}", secret.len()),
            provider: "test".into(),
            kind: "key".into(),
            label: "test".into(),
            source: "env:TEST".into(),
        },
        secret: Secret::Key(secret.into()),
    }
}

fn at(spec: &str, base_url: &str, keys: &[&str], stall: Duration) -> Adapter {
    let settings = ProviderConfig {
        base_url: Some(base_url.into()),
        ..ProviderConfig::default()
    };
    let keys = keys.iter().map(|secret| key(secret)).collect();
    adapter(spec, &settings, keys, None, base_url, stall).unwrap()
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
        assert_eq!(tail, expected, "{}", adapter.provider);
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
async fn anthropic_gets_its_own_headers() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/messages"))
        .and(header("x-api-key", "sk-ant"))
        .and(header("anthropic-version", "2026-10-21"))
        .respond_with(sse(&[json!({"type": "message_stop"})]))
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
    assert!(backend.capabilities().vision);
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

#[test]
fn usable_puts_accounts_first_and_local_models_last() {
    let saved = |provider: &str| CredentialSummary {
        provider: provider.into(),
        ..key("k").summary
    };
    let saved = [
        saved("openrouter"),
        saved("gemini"),
        saved("gemini"),
        saved("custom"),
    ];
    assert_eq!(
        rank(&saved, vec!["qwen3:8b".into()]),
        [
            "gemini/gemini-4-neon",
            "openrouter/anthropic/claude-opus-5.6",
            "ollama/qwen3:8b"
        ]
    );
    assert_eq!(rank(&[], vec!["qwen3:8b".into()]), ["ollama/qwen3:8b"]);
    assert!(rank(&[], Vec::new()).is_empty());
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
    settings.context_window = Some(50_000);
    assert_eq!(
        (read(&settings).context_window, read(&settings).max_output),
        (50_000, 50_000)
    );
    settings.max_output = Some(9);
    assert_eq!(read(&settings).max_output, 9);
}
