//! What each wire format says and hears, through the whole adapter.

use super::*;
use crate::protocol::{Attachment, Outcome, ToolResult, ToolSpec};
use serde_json::Value;

/// `spec` as its own provider would be asked, and as a gateway would.
fn own(spec: &str, server: &MockServer) -> Adapter {
    let settings = ProviderConfig::default();
    let mut adapter = adapter(spec, &settings, vec![key("k")], None, "").unwrap();
    adapter.endpoint.base = server.uri();
    adapter
}

fn gateway(spec: &str, server: &MockServer) -> Adapter {
    at(spec, &server.uri(), &["k"], STALL)
}

type To = fn(&str, &MockServer) -> Adapter;

fn asking(messages: Vec<Message>) -> Request {
    Request {
        system: vec!["a".into(), "b".into()],
        messages,
        max_tokens: 5,
        ..with_tools()
    }
}

/// The events of an answer, or its first error.
async fn heard(
    to: To,
    spec: &str,
    request: Request,
    events: &[Value],
) -> Result<Vec<BackendEvent>> {
    let server = serve(sse(events)).await;
    let answer = to(spec, &server).stream(request).await?;
    answer.try_collect().await
}

async fn run(to: To, spec: &str, events: &[Value]) -> Vec<BackendEvent> {
    let asked = asking(hello().messages);
    heard(to, spec, asked, events).await.unwrap()
}

/// The body that `spec` is sent.
async fn said(to: To, spec: &str, request: Request) -> Value {
    sent(to, spec, request).await.body_json().unwrap()
}

async fn sent(to: To, spec: &str, request: Request) -> wiremock::Request {
    let server = serve(sse(&[])).await;
    let _ = to(spec, &server).stream(request).await;
    server.received_requests().await.unwrap().remove(0)
}

fn calls(events: &[BackendEvent]) -> Vec<ToolCall> {
    let call = |event: &BackendEvent| match event {
        BackendEvent::ToolCall(call) => Some(call.clone()),
        _ => None,
    };
    events.iter().filter_map(call).collect()
}

fn usage(events: &[BackendEvent]) -> Usage {
    let usage = |event: &BackendEvent| match event {
        BackendEvent::Usage(usage) => Some(*usage),
        _ => None,
    };
    events.iter().rev().find_map(usage).unwrap()
}

/// What the engine stores after an answer.
fn stored(events: &[BackendEvent]) -> Message {
    let mut text = String::new();
    let mut native = None;
    for event in events {
        match event {
            BackendEvent::Text(part) => text.push_str(part),
            BackendEvent::Native(value) => native = Some(value.clone()),
            _ => {}
        }
    }
    Message::Assistant {
        text,
        calls: calls(events),
        native,
    }
}

fn results(message: &Message, outcome: Outcome) -> Message {
    let Message::Assistant { calls, .. } = message else {
        panic!("{message:?}")
    };
    let result = |call: &ToolCall| ToolResult {
        call_id: call.id.clone(),
        outcome,
        content: "out".into(),
        diff: None,
        data: Value::Null,
        attachments: Vec::new(),
    };
    Message::Tool {
        results: calls.iter().map(result).collect(),
    }
}

/// The next request after an answer: the question, the answer, and what its tools returned.
fn after(answer: &Message) -> Request {
    let go = Message::user("go");
    asking(vec![go, answer.clone(), results(answer, Outcome::Success)])
}

fn finish(reason: &str) -> Value {
    chat(json!({}), Some(reason))
}

fn call(fragment: Value) -> Value {
    chat(json!({"tool_calls": [fragment]}), None)
}

fn read_call() -> Value {
    call(json!({"index": 0, "id": "a", "function": {"name": "read", "arguments": "{}"}}))
}

// Chat Completions, in which every server has its own habits.

#[tokio::test]
async fn assembles_interleaved_fragments_by_index() {
    let events = [
        chat(json!({"role": "assistant", "content": "Look"}), None),
        chat(json!({"content": "ing"}), None),
        call(
            json!({"index": 0, "id": "a", "type": "function", "function": {"name": "read", "arguments": ""}}),
        ),
        call(json!({"index": 1, "id": "b", "function": {"name": "ls", "arguments": "{\"p\":"}})),
        call(json!({"index": 0, "function": {"arguments": "{\"path\":\"a"}})),
        call(json!({"index": 1, "function": {"arguments": "1}"}})),
        call(json!({"index": 0, "function": {"arguments": ".rs\"}"}})),
        finish("tool_calls"),
        json!({"choices": [], "usage": {"prompt_tokens": 1000, "completion_tokens": 20,
            "total_tokens": 1020, "prompt_tokens_details": {"cached_tokens": 600, "cache_write_tokens": 300}}}),
    ];
    let expected = |id: &str, name: &str, arguments| {
        BackendEvent::ToolCall(ToolCall {
            id: id.into(),
            name: name.into(),
            arguments,
        })
    };
    assert_eq!(
        run(gateway, "openai/gpt-6-sol", &events).await,
        [
            BackendEvent::Text("Look".into()),
            BackendEvent::Text("ing".into()),
            expected("a", "read", json!({"path": "a.rs"})),
            expected("b", "ls", json!({"p": 1})),
            BackendEvent::Usage(Usage {
                input_tokens: 100,
                output_tokens: 20,
                cache_read_tokens: 600,
                cache_write_tokens: 300,
            }),
            BackendEvent::Stop(StopReason::ToolUse),
        ]
    );
}

#[tokio::test]
async fn whole_calls_with_bad_indexes_and_ids_stay_separate() {
    // Same index, different ids.
    let same_index = [
        call(json!({"index": 0, "id": "a", "function": {"name": "read", "arguments": "{}"}})),
        call(json!({"index": 0, "id": "b", "function": {"name": "ls", "arguments": "{}"}})),
        finish("stop"),
    ];
    let found = calls(&run(gateway, "ollama/m", &same_index).await);
    assert_eq!([&found[0].id, &found[1].id], ["a", "b"]);

    // No index and no id, arguments as an object.
    let bare = [
        call(json!({"function": {"name": "read", "arguments": {"path": "x"}}})),
        call(json!({"function": {"name": "ls", "arguments": ""}})),
        finish("stop"),
    ];
    let events = run(gateway, "lan/m", &bare).await;
    let found = calls(&events);
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].arguments, json!({"path": "x"}));
    assert_eq!(found[1].arguments, json!({}));
    assert!(!found[0].id.is_empty() && found[0].id != found[1].id);
    let last = BackendEvent::Stop(StopReason::ToolUse);
    assert_eq!(events.last(), Some(&last));
}

#[tokio::test]
async fn a_new_id_on_every_fragment_does_not_split_a_call() {
    let part = |id: &str, name: Value, arguments: &str| {
        call(json!({"index": 0, "id": id, "function": {"name": name, "arguments": arguments}}))
    };
    let events = [
        part("r1", json!("read"), ""),
        part("r2", Value::Null, "{\"path\":"),
        part("r3", json!(""), "\"a\"}"),
        part("r4", json!("ls"), "{}"),
        finish("tool_calls"),
    ];
    let found = calls(&run(gateway, "lan/m", &events).await);
    assert_eq!(found.len(), 2, "{found:?}");
    assert_eq!(
        (found[0].id.as_str(), found[0].name.as_str()),
        ("r1", "read")
    );
    assert_eq!(found[0].arguments, json!({"path": "a"}));
    assert_eq!(found[1].name, "ls");
}

#[tokio::test]
async fn an_id_already_in_the_conversation_is_replaced() {
    let earlier = stored(&run(gateway, "lan/m", &[read_call(), finish("stop")]).await);
    let events = [read_call(), finish("tool_calls")];
    let events = heard(gateway, "lan/m", after(&earlier), &events).await;
    assert_ne!(calls(&events.unwrap())[0].id, "a");
}

#[tokio::test]
async fn a_call_cut_off_by_the_limit_is_malformed() {
    for partial in ["", "{\"path\": \"a.rs\", \"content\": \"fn"] {
        let cut =
            json!({"index": 0, "id": "a", "function": {"name": "write", "arguments": partial}});
        let events = run(
            gateway,
            "deepseek/deepseek-flash",
            &[call(cut), finish("length")],
        )
        .await;
        assert_eq!(calls(&events)[0].arguments, json!({"_malformed": partial}));
        let last = BackendEvent::Stop(StopReason::MaxTokens);
        assert_eq!(events.last(), Some(&last));
    }
}

#[tokio::test]
async fn no_call_survives_an_answer_that_was_cut_off_or_filtered() {
    let whole = |index: u64| {
        call(json!({"index": index, "id": format!("c{index}"),
            "function": {"name": "write", "arguments": "{\"path\": \"a.rs\"}"}}))
    };
    let cut = run(gateway, "lan/m", &[whole(0), whole(1), finish("length")]).await;
    let last = BackendEvent::Stop(StopReason::MaxTokens);
    assert_eq!(cut.last(), Some(&last));
    assert_eq!(calls(&cut).len(), 2);
    for call in calls(&cut) {
        assert!(call.arguments["_malformed"].is_string(), "{call:?}");
    }
    let refused = run(gateway, "lan/m", &[whole(0), finish("content_filter")]).await;
    assert!(calls(&refused).is_empty());
}

#[tokio::test]
async fn usage_is_found_where_each_provider_puts_it() {
    let hi = chat(json!({"content": "hi"}), None);
    let moonshot = json!({"choices": [{"delta": {}, "finish_reason": "stop",
        "usage": {"prompt_tokens": 100, "completion_tokens": 5, "cached_tokens": 60}}]});
    let deepseek = json!({"choices": [{"delta": {}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 100, "completion_tokens": 5, "prompt_cache_hit_tokens": 60}});
    for (spec, end) in [
        ("moonshotai/kimi-k3.1-pro", &moonshot),
        ("lan/m", &moonshot),
        ("deepseek/deepseek-flash", &deepseek),
    ] {
        let found = usage(&run(gateway, spec, &[hi.clone(), end.clone()]).await);
        let found = (
            found.input_tokens,
            found.cache_read_tokens,
            found.output_tokens,
        );
        assert_eq!(found, (40, 60, 5), "{spec}");
    }
    // Gemini counts thinking, which it bills as output, only in the total.
    let thinking = json!({"choices": [], "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 115}});
    let events = run(
        gateway,
        "gemini/gemini-4-neon",
        &[hi, finish("stop"), thinking],
    )
    .await;
    assert_eq!(usage(&events).output_tokens, 105);
}

#[tokio::test]
async fn call_ids_fit_every_provider() {
    let long = |tail: &str| format!("call_{}{tail}", "x".repeat(60));
    let call = |id: String| ToolCall {
        id,
        name: "read".into(),
        arguments: json!({}),
    };
    let answer = Message::Assistant {
        text: String::new(),
        calls: vec![call(long("1")), call(long("2"))],
        native: None,
    };
    let mut request = after(&answer);
    request.messages.push(Message::user("go on"));
    let sent = async |to: To, spec: &str| {
        let body = said(to, spec, request.clone()).await;
        let messages = body["messages"].as_array().unwrap().clone();
        let id = |at: usize| {
            messages[2]["tool_calls"][at]["id"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert_eq!(messages[3]["tool_call_id"], id(0));
        assert_eq!(messages[4]["tool_call_id"], id(1));
        assert_ne!(id(0), id(1));
        (id(0), messages)
    };
    let (id, messages) = sent(gateway, "openai/gpt-6-sol").await;
    assert!(id.len() <= 40, "{id}");
    assert_eq!(messages[5]["role"], "user");
    for (to, spec) in [
        (own as To, "mistral/ministral-8b"),
        (gateway, "lan/codestral-latest"),
    ] {
        let (id, messages) = sent(to, spec).await;
        assert_eq!(id.len(), 9);
        assert!(id.chars().all(|c| c.is_ascii_alphanumeric()), "{id}");
        // Mistral takes no user message straight after a tool result.
        assert_eq!(messages[5]["role"], "assistant", "{spec}");
        assert_eq!(messages[6]["role"], "user");
    }
}

/// The answer as `spec` gets it back.
async fn replayed(spec: &str, answer: &Message) -> Value {
    said(gateway, spec, after(answer)).await["messages"][2].clone()
}

#[tokio::test]
async fn reasoning_goes_back_to_any_host_that_sent_it() {
    let events = [
        chat(json!({"reasoning_content": "Hm"}), None),
        chat(json!({"reasoning_content": "m"}), None),
        read_call(),
        finish("tool_calls"),
    ];
    let kimi = stored(&run(gateway, "lan/kimi-k3", &events).await);
    assert_eq!(
        replayed("lan/kimi-k3", &kimi).await["reasoning_content"],
        "Hmm"
    );
    for spec in ["lan/other", "groq/kimi-k3"] {
        let wire = replayed(spec, &kimi).await;
        assert!(!wire.to_string().contains("Hmm"), "{spec}: {wire}");
    }
    // DeepSeek rejects a history without it, and shares it between its models.
    let deepseek = stored(&run(gateway, "deepseek/deepseek-flash", &events).await);
    for (answer, want) in [(&deepseek, "Hmm"), (&kimi, "")] {
        let wire = replayed("deepseek/deepseek-v4-pro", answer).await;
        assert_eq!(wire["reasoning_content"], want);
    }
}

#[tokio::test]
async fn openrouter_gets_its_reasoning_back_unchanged() {
    let details = |detail: Value| chat(json!({"reasoning_details": [detail]}), None);
    let secret =
        |data: &str| details(json!({"type": "reasoning.encrypted", "data": data, "index": 0}));
    let gpt = "openrouter/openai/gpt-6-sol";
    let events = [secret("AA=="), secret("BB=="), read_call(), finish("stop")];
    let answer = stored(&run(own, gpt, &events).await);
    let wire = said(own, gpt, after(&answer)).await["messages"][2].clone();
    let found = wire["reasoning_details"].as_array().unwrap();
    // Two encrypted pieces are never joined.
    assert_eq!([&found[0]["data"], &found[1]["data"]], ["AA==", "BB=="]);

    let part = |text: &str, signature: Value| {
        chat(
            json!({"reasoning": text, "reasoning_details": [
            {"type": "reasoning.text", "text": text, "signature": signature, "index": 0}]}),
            None,
        )
    };
    let claude = "openrouter/anthropic/claude-opus-5.6";
    let events = [
        part("Hm", Value::Null),
        part("m", json!("c2ln")),
        read_call(),
        finish("tool_calls"),
    ];
    let events = run(own, claude, &events).await;
    let thoughts = ["Hm", "m"].map(|text| BackendEvent::Thinking(text.into()));
    assert_eq!(events[..2], thoughts);
    let answer = stored(&events);
    let wire = said(own, claude, after(&answer)).await["messages"][2].clone();
    assert_eq!(
        wire["reasoning_details"],
        json!([{"type": "reasoning.text", "text": "Hmm", "signature": "c2ln", "index": 0}])
    );
    let other = said(own, gpt, after(&answer)).await["messages"][2].clone();
    assert!(!other.to_string().contains("Hmm"), "{other}");
}

#[tokio::test]
async fn a_gateway_to_gemini_gets_its_signatures() {
    let signature = json!({"google": {"thought_signature": "c2ln"}});
    let mut signed = read_call();
    signed["choices"][0]["delta"]["tool_calls"][0]["extra_content"] = signature.clone();
    let gemini = "gemini/gemini-4-neon";
    let answer = stored(&run(gateway, gemini, &[signed, finish("stop")]).await);
    let wire = replayed(gemini, &answer).await;
    assert_eq!(wire["tool_calls"][0]["extra_content"], signature);

    // A call that another model made.
    let foreign = stored(&run(gateway, "lan/m", &[read_call(), finish("stop")]).await);
    let wire = replayed(gemini, &foreign).await;
    assert_eq!(
        wire["tool_calls"][0]["extra_content"]["google"]["thought_signature"],
        "skip_thought_signature_validator"
    );
    let older = replayed("gemini/gemini-2.5-pro", &foreign).await;
    assert!(older["tool_calls"][0].get("extra_content").is_none());
}

#[tokio::test]
async fn builds_a_chat_request() {
    let nothing = |text: &str| Message::Assistant {
        text: text.into(),
        calls: Vec::new(),
        native: None,
    };
    let answer = Message::Assistant {
        text: String::new(),
        calls: vec![ToolCall {
            id: "t:1".into(),
            name: "read".into(),
            arguments: json!({"b": 1, "a": 2}),
        }],
        native: None,
    };
    let mut request = after(&answer);
    request.messages.push(nothing("\n"));
    request.messages.push(Message::user(" "));
    let tool = json!({"type": "function",
        "function": {"name": "read", "description": "d", "parameters": {"type": "object"}}});
    assert_eq!(
        said(gateway, "openai/gpt-6-sol", request.clone()).await,
        json!({
            "model": "gpt-6-sol",
            "messages": [
                {"role": "system", "content": "a\n\nb"},
                {"role": "user", "content": "go"},
                {"role": "assistant", "content": "", "tool_calls": [{"id": "t_1", "type": "function",
                    "function": {"name": "read", "arguments": "{\"b\":1,\"a\":2}"}}]},
                {"role": "tool", "tool_call_id": "t_1", "content": "out"},
            ],
            "stream": true,
            "stream_options": {"include_usage": true},
            "max_completion_tokens": 5,
            "tools": [tool],
            "reasoning_effort": "none",
        })
    );

    let no_tools = Request {
        tools: Vec::new(),
        ..hello()
    };
    for (spec, request) in [
        ("openai/gpt-6-sol", &no_tools),
        ("openai/gpt-6.2-sol", &request),
    ] {
        let body = said(gateway, spec, request.clone()).await;
        assert!(body.get("reasoning_effort").is_none(), "{spec}");
    }
    for provider in ["ollama", "deepseek", "gemini", "openrouter", "lan"] {
        let spec = format!("{provider}/anthropic/claude-opus-5.6");
        let body = said(gateway, &spec, request.clone()).await;
        assert_eq!(body["max_tokens"], 5, "{provider}");
        assert_eq!(
            body.to_string().contains("cache_control"),
            provider == "openrouter",
            "{provider}"
        );
    }
}

#[tokio::test]
async fn an_answer_needs_an_ending() {
    let hi = chat(json!({"content": "hi"}), None);
    let ends = async |body: String| {
        let body = ResponseTemplate::new(200).set_body_raw(body, "text/event-stream");
        ending("lan/m", body).await
    };
    let cut = ends(format!("data: {hi}\n\n")).await.unwrap_err();
    assert!(cut.starts_with("Transport: "), "{cut}");
    // Some servers send `[DONE]` and no reason.
    let done = ends(format!("data: {hi}\n\ndata: [DONE]\n\n")).await;
    assert_eq!(done, Ok(StopReason::EndTurn));
    let error = ends(format!("data: {hi}\n\ndata: {}\n\n", finish("error"))).await;
    assert!(error.unwrap_err().starts_with("Transport: "));
    // The connection may break once everything has been said.
    let whole = ends(format!("data: {hi}\n\ndata: {}\n\n", finish("stop"))).await;
    assert_eq!(whole, Ok(StopReason::EndTurn));
}

// Anthropic Messages.

fn start(index: u64, block: Value) -> Value {
    json!({"type": "content_block_start", "index": index, "content_block": block})
}

fn delta(index: u64, delta: Value) -> Value {
    json!({"type": "content_block_delta", "index": index, "delta": delta})
}

fn stop(index: u64) -> Value {
    json!({"type": "content_block_stop", "index": index})
}

fn message_end(reason: &str) -> [Value; 2] {
    [
        json!({"type": "message_delta", "delta": {"stop_reason": reason}, "usage": {"output_tokens": 89}}),
        json!({"type": "message_stop"}),
    ]
}

const OPUS: &str = "anthropic/claude-opus-5-6";

fn thinking_then_call() -> Vec<Value> {
    let mut events = vec![
        json!({"type": "message_start", "message": {"usage": {"input_tokens": 25,
            "cache_creation_input_tokens": 100, "cache_read_input_tokens": 4000, "output_tokens": 1}}}),
        start(
            0,
            json!({"type": "thinking", "thinking": "", "signature": ""}),
        ),
        json!({"type": "ping"}),
        delta(0, json!({"type": "thinking_delta", "thinking": ""})),
        delta(0, json!({"type": "thinking_delta", "thinking": "Read it."})),
        // A signature may arrive in pieces.
        delta(0, json!({"type": "signature_delta", "signature": "c2"})),
        delta(0, json!({"type": "signature_delta", "signature": "ln"})),
        stop(0),
        start(1, json!({"type": "text", "text": ""})),
        delta(1, json!({"type": "text_delta", "text": "Reading "})),
        delta(1, json!({"type": "text_delta", "text": "a.rs"})),
        stop(1),
        start(
            2,
            json!({"type": "tool_use", "id": "functions.read:0", "name": "read", "input": {}}),
        ),
        delta(2, json!({"type": "input_json_delta", "partial_json": ""})),
        delta(
            2,
            json!({"type": "input_json_delta", "partial_json": "{\"path\": \"a"}),
        ),
        delta(
            2,
            json!({"type": "input_json_delta", "partial_json": ".rs\"}"}),
        ),
        stop(2),
    ];
    events.extend(message_end("tool_use"));
    events
}

#[tokio::test]
async fn claude_thinks_speaks_and_calls_and_gets_it_all_back() {
    let events = run(own, OPUS, &thinking_then_call()).await;
    let early = Usage {
        input_tokens: 25,
        output_tokens: 1,
        cache_read_tokens: 4000,
        cache_write_tokens: 100,
    };
    let call = ToolCall {
        id: "functions.read:0".into(),
        name: "read".into(),
        arguments: json!({"path": "a.rs"}),
    };
    assert_eq!(
        events[..5],
        [
            // At once, so that a stopped answer is still counted.
            BackendEvent::Usage(early),
            BackendEvent::Thinking("Read it.".into()),
            BackendEvent::Text("Reading ".into()),
            BackendEvent::Text("a.rs".into()),
            BackendEvent::ToolCall(call),
        ]
    );
    assert!(matches!(events[5], BackendEvent::Native(_)));
    let whole = Usage {
        output_tokens: 89,
        ..early
    };
    assert_eq!(
        events[6..],
        [
            BackendEvent::Usage(whole),
            BackendEvent::Stop(StopReason::ToolUse)
        ]
    );

    let answer = stored(&events);
    let body = said(own, OPUS, after(&answer)).await;
    let mut sent = body["messages"][1]["content"].clone();
    for block in sent.as_array_mut().unwrap() {
        block.as_object_mut().unwrap().remove("cache_control");
    }
    assert_eq!(
        sent,
        json!([
            {"type": "thinking", "thinking": "Read it.", "signature": "c2ln"},
            {"type": "text", "text": "Reading a.rs"},
            {"type": "tool_use", "id": "functions_read_0", "name": "read", "input": {"path": "a.rs"}},
        ])
    );
    assert_eq!(
        body["messages"][2]["content"][0]["tool_use_id"],
        "functions_read_0"
    );
}

#[tokio::test]
async fn thinking_goes_back_only_to_the_model_that_had_it_and_whole() {
    let kinds = async |spec: &str, answer: &Message| {
        let body = said(own, spec, after(answer)).await;
        let blocks = body["messages"][1]["content"].as_array().unwrap().clone();
        let kind = |block: &Value| block["type"].as_str().unwrap().to_owned();
        blocks.iter().map(kind).collect::<Vec<_>>()
    };
    let ours = stored(&run(own, OPUS, &thinking_then_call()).await);
    assert_eq!(kinds(OPUS, &ours).await, ["thinking", "text", "tool_use"]);
    let other = "anthropic/claude-sonnet-5-6";
    assert_eq!(kinds(other, &ours).await, ["text", "tool_use"]);
    assert_eq!(
        kinds("minimax/MiniMax-M4", &ours).await,
        ["text", "tool_use"]
    );

    // The engine dropped the call, so replaying it would leave it without a result.
    let Message::Assistant { text, native, .. } = ours else {
        panic!()
    };
    let dropped = Message::Assistant {
        text,
        calls: Vec::new(),
        native,
    };
    assert_eq!(kinds(OPUS, &dropped).await, ["text"]);
}

#[tokio::test]
async fn thinking_alone_is_not_sent_back() {
    let mut events = vec![
        start(
            0,
            json!({"type": "thinking", "thinking": "hm", "signature": "c2ln"}),
        ),
        stop(0),
        start(1, json!({"type": "text", "text": " "})),
        stop(1),
    ];
    events.extend(message_end("end_turn"));
    // The engine asks again, with whatever it kept.
    let server = serve(sse(&events)).await;
    let heard: Vec<_> = own(OPUS, &server)
        .stream(hello())
        .await
        .unwrap()
        .collect()
        .await;
    let heard: Vec<_> = heard.into_iter().filter_map(Result::ok).collect();
    let body = said(own, OPUS, after(&stored(&heard))).await;
    assert!(!body["messages"].to_string().contains("thinking"), "{body}");
}

#[tokio::test]
async fn a_cut_off_claude_call_is_malformed_not_empty() {
    for partial in ["", "{\"path\": \"a"] {
        let mut events = vec![
            start(
                0,
                json!({"type": "thinking", "thinking": "hm", "signature": ""}),
            ),
            start(
                1,
                json!({"type": "tool_use", "id": "t", "name": "write", "input": {}}),
            ),
            delta(
                1,
                json!({"type": "input_json_delta", "partial_json": partial}),
            ),
        ];
        events.extend(message_end("max_tokens"));
        let events = run(own, OPUS, &events).await;
        assert_eq!(calls(&events)[0].arguments, json!({"_malformed": partial}));
        let last = BackendEvent::Stop(StopReason::MaxTokens);
        assert_eq!(events.last(), Some(&last));
        // The unsigned thinking block cannot be replayed.
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, BackendEvent::Native(_)))
        );
    }
}

#[tokio::test]
async fn no_claude_call_survives_an_answer_that_was_cut_off_or_refused() {
    for (reason, want, count) in [
        ("max_tokens", StopReason::MaxTokens, 1),
        ("refusal", StopReason::Refused, 0),
    ] {
        let mut events = vec![
            start(
                0,
                json!({"type": "tool_use", "id": "t", "name": "write", "input": {}}),
            ),
            delta(
                0,
                json!({"type": "input_json_delta", "partial_json": "{\"path\": \"a\"}"}),
            ),
            stop(0),
        ];
        events.extend(message_end(reason));
        let events = run(own, OPUS, &events).await;
        assert_eq!(events.last(), Some(&BackendEvent::Stop(want)));
        let found = calls(&events);
        assert_eq!(found.len(), count);
        for call in found {
            assert!(call.arguments["_malformed"].is_string(), "{call:?}");
        }
    }
}

#[tokio::test]
async fn a_call_without_arguments_is_an_empty_object() {
    let mut events = vec![
        start(
            0,
            json!({"type": "tool_use", "id": "t", "name": "status", "input": {}}),
        ),
        stop(0),
    ];
    events.extend(message_end("tool_use"));
    let events = run(own, OPUS, &events).await;
    assert_eq!(calls(&events)[0].arguments, json!({}));
}

#[tokio::test]
async fn claude_says_why_it_stopped() {
    let hi = start(0, json!({"type": "text", "text": "hi"}));
    for (reason, want) in [
        ("end_turn", StopReason::EndTurn),
        ("stop_sequence", StopReason::EndTurn),
        ("max_tokens", StopReason::MaxTokens),
        ("model_context_window_exceeded", StopReason::MaxTokens),
        ("refusal", StopReason::Refused),
    ] {
        let events = [vec![hi.clone(), stop(0)], message_end(reason).into()].concat();
        let events = run(own, OPUS, &events).await;
        assert_eq!(events.last(), Some(&BackendEvent::Stop(want)), "{reason}");
    }
    let paused = [vec![hi, stop(0)], message_end("pause_turn").into()].concat();
    let paused = heard(own, OPUS, hello(), &paused).await;
    assert_eq!(failure(paused).0, BackendErrorKind::Malformed);
}

#[tokio::test]
async fn builds_a_cacheable_request() {
    let tool = |name: &str| ToolSpec {
        name: name.into(),
        description: "d".into(),
        input_schema: json!({"type": "object"}),
    };
    let call = |id: &str| ToolCall {
        id: id.into(),
        name: "ls".into(),
        arguments: json!({}),
    };
    let answer = Message::Assistant {
        text: "\n".into(),
        calls: vec![call("functions.ls:0")],
        native: None,
    };
    let request = Request {
        system: ["stable", " ", "project", "today"].map(Into::into).into(),
        messages: vec![
            Message::user("go"),
            answer.clone(),
            results(&answer, Outcome::Denied),
        ],
        tools: vec![tool("a"), tool("b")],
        max_tokens: 9,
        ..Request::default()
    };
    let marked = |blocks: &Value| -> Vec<bool> {
        let blocks = blocks.as_array().unwrap().iter();
        blocks
            .map(|block| block.get("cache_control").is_some())
            .collect()
    };
    let body = said(own, OPUS, request.clone()).await;
    assert_eq!(marked(&body["system"]), [true, false, true]);
    assert_eq!(marked(&body["tools"]), [false, true]);
    assert_eq!(body["max_tokens"], 9);
    assert_eq!(
        body["thinking"],
        json!({"type": "adaptive", "display": "summarized",
            "block_binding": {"prefix_mismatch_behavior": "drop_block"}})
    );
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(
        messages[1],
        json!({"role": "assistant", "content": [
            {"type": "tool_use", "id": "functions_ls_0", "name": "ls", "input": {}}]})
    );
    let result = &messages[2]["content"][0];
    assert_eq!(
        (&result["tool_use_id"], &result["is_error"]),
        (&json!("functions_ls_0"), &json!(true))
    );
    // The whole conversation so far is read from the cache next time.
    assert!(result["cache_control"].is_object());

    // Without the first, a large argument arrives as minutes of silence, then all at once.
    let new = [
        "fine-grained-tool-streaming-2025-05-14",
        "thinking-binding-controls-2026-08-01",
    ];
    let has = |asked: &wiremock::Request, beta: &str| {
        let betas = asked.headers["anthropic-beta"].to_str().unwrap();
        betas.split(',').any(|one| one == beta)
    };
    let asked = sent(own, OPUS, request.clone()).await;
    assert!(new.iter().all(|beta| has(&asked, beta)));

    // A gateway may lag behind, and an old model takes no such setting.
    let asked = sent(gateway, OPUS, request.clone()).await;
    assert!(!new.iter().any(|beta| has(&asked, beta)));
    let body: Value = asked.body_json().unwrap();
    assert!(!body.to_string().contains("block_binding"));
    let body = said(gateway, "anthropic/claude-haiku-4-5", request).await;
    assert!(body.get("thinking").is_none());
}

// OpenAI Responses.

fn item(kind: &str, index: u64, item: &Value) -> Value {
    json!({"type": format!("response.output_item.{kind}"), "output_index": index, "item": item})
}

fn ended(reason: Option<&str>) -> Value {
    let (kind, details) = match reason {
        Some(reason) => ("response.incomplete", json!({"reason": reason})),
        None => ("response.completed", Value::Null),
    };
    json!({"type": kind, "response": {"error": null, "incomplete_details": details,
        "usage": {"input_tokens": 100, "output_tokens": 9,
            "input_tokens_details": {"cached_tokens": 60, "cache_write_tokens": 30}}}})
}

fn function_call(arguments: &str) -> Value {
    json!({"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "read",
        "arguments": arguments, "status": "completed"})
}

fn arguments_delta(part: &str) -> Value {
    json!({"type": "response.function_call_arguments.delta", "item_id": "fc_1", "output_index": 1,
        "delta": part})
}

const GPT: &str = "openai/gpt-6.2-sol";

#[tokio::test]
async fn a_gpt_call_makes_the_round_trip_with_its_reasoning() {
    let reasoning =
        json!({"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "gAAA"});
    let read = function_call("{\"path\":\"a.rs\"}");
    let [message, text, _] = responses_answer("Look");
    let events = [
        json!({"type": "response.created", "response": {"error": null}}),
        item("added", 0, &reasoning),
        item("done", 0, &reasoning),
        item("added", 1, &message["item"]),
        {
            let mut text = text;
            text["output_index"] = json!(1);
            text
        },
        item("added", 2, &function_call("")),
        arguments_delta("{\"path\""),
        arguments_delta(":\"a.rs\"}"),
        item("done", 2, &read),
        ended(None),
    ];
    let events = run(own, GPT, &events).await;
    let expected = ToolCall {
        id: "call_1".into(),
        name: "read".into(),
        arguments: json!({"path": "a.rs"}),
    };
    assert_eq!(
        events[..2],
        [
            BackendEvent::Text("Look".into()),
            BackendEvent::ToolCall(expected)
        ]
    );
    let spent = Usage {
        input_tokens: 10,
        output_tokens: 9,
        cache_read_tokens: 60,
        cache_write_tokens: 30,
    };
    assert_eq!(usage(&events), spent);
    let last = BackendEvent::Stop(StopReason::ToolUse);
    assert_eq!(events.last(), Some(&last));

    let answer = stored(&events);
    let body = said(own, GPT, after(&answer)).await;
    let input = body["input"].as_array().unwrap();
    let kinds: Vec<_> = input
        .iter()
        .map(|item| item["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "message",
            "message",
            "reasoning",
            "message",
            "function_call",
            "function_call_output"
        ]
    );
    assert_eq!(input[2]["encrypted_content"], "gAAA");
    assert_eq!(input[4]["call_id"], input[5]["call_id"]);
    assert_eq!(input[4]["arguments"], "{\"path\":\"a.rs\"}");
    assert_eq!(input[5]["output"], "out");
    assert_eq!(body["max_output_tokens"], 5);
    assert_eq!(body["store"], false);
    assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
    assert_eq!(body["tools"][0]["strict"], false);
    // OpenAI rejects a request for summaries from organisations it has not verified.
    assert!(!body.to_string().contains("summary\":\""), "{body}");

    // Another model's history is rebuilt from the text and the calls.
    for spec in ["openai/gpt-6-sol", "xai/grok-4.7"] {
        let body = said(own, spec, after(&answer)).await;
        assert!(!body.to_string().contains("gAAA"), "{spec}");
        assert!(body.to_string().contains("Look"), "{spec}");
    }
}

#[tokio::test]
async fn an_unfinished_gpt_answer_runs_nothing() {
    let whole = [
        item("added", 1, &function_call("")),
        item("done", 1, &function_call("{\"path\":\"a\"}")),
    ];
    let broken = [
        item("added", 1, &function_call("")),
        arguments_delta("{\"path\":"),
    ];
    for (start, reason) in [
        (whole.clone(), "max_output_tokens"),
        (broken, "max_output_tokens"),
    ] {
        let events = [start.into(), vec![ended(Some(reason))]].concat();
        let events = run(own, GPT, &events).await;
        assert!(
            calls(&events)[0].arguments["_malformed"].is_string(),
            "{events:?}"
        );
        let last = BackendEvent::Stop(StopReason::MaxTokens);
        assert_eq!(events.last(), Some(&last));
    }

    let message = responses_answer("")[0].clone();
    let refusal = json!({"type": "response.refusal.delta", "item_id": "msg_1", "output_index": 0,
        "content_index": 0, "delta": "No."});
    for refused in [
        vec![message, refusal, ended(None)],
        [whole.clone().into(), vec![ended(Some("content_filter"))]].concat(),
    ] {
        let events = run(own, GPT, &refused).await;
        let last = BackendEvent::Stop(StopReason::Refused);
        assert_eq!(events.last(), Some(&last));
        assert!(calls(&events).is_empty());
    }
    for start in [whole.to_vec(), responses_answer("hi")[..2].to_vec()] {
        let events = [start, vec![ended(Some("steered"))]].concat();
        let steered = heard(own, GPT, hello(), &events).await;
        assert_eq!(failure(steered).0, BackendErrorKind::Malformed);
    }
}

// Gemini, in both of Google's own formats, and the formats of Mistral and Cohere.

const GEMINI: &str = "gemini/gemini-4-neon";

fn step(index: u64, step: Value) -> Value {
    json!({"event_type": "step.start", "index": index, "step": step})
}

fn step_delta(index: u64, delta: Value) -> Value {
    json!({"event_type": "step.delta", "index": index, "delta": delta})
}

fn step_stop(index: u64) -> Value {
    json!({"event_type": "step.stop", "index": index})
}

fn interaction(rest: &Value) -> Value {
    let mut interaction = json!({"id": "int_1", "status": "completed",
        "usage": {"total_input_tokens": 100, "total_cached_tokens": 60, "total_output_tokens": 3,
            "total_thought_tokens": 6, "total_tokens": 109}});
    for (key, value) in rest.as_object().unwrap() {
        interaction[key] = value.clone();
    }
    json!({"event_type": "interaction.completed", "interaction": interaction})
}

/// As Mistral makes them. It replaces any other.
const FIRST: &str = "aaaaaaaaa";
const SECOND: &str = "bbbbbbbbb";

/// Thinking, a word, and two calls at once, as each of these formats streams them.
fn think_and_call_twice(spec: &str) -> Vec<Value> {
    let part =
        |part: Value| json!({"candidates": [{"content": {"role": "model", "parts": [part]}}]});
    let cohere = |kind: &str, index: u64, message: Value| json!({"type": kind, "index": index, "delta": {"message": message}});
    match spec {
        GEMINI => vec![
            json!({"event_type": "interaction.created", "interaction": {"id": "int_1"}}),
            step(0, json!({"type": "thought", "signature": "c2ln"})),
            step_delta(
                0,
                json!({"type": "thought_summary", "content": {"type": "text", "text": "Hmm"}}),
            ),
            step_stop(0),
            step(1, json!({"type": "model_output"})),
            step_delta(1, json!({"type": "text", "text": "Look"})),
            step_stop(1),
            step(
                2,
                json!({"type": "function_call", "id": FIRST, "name": "read", "arguments": {}}),
            ),
            step_delta(
                2,
                json!({"type": "arguments_delta", "arguments": "{\"path\":"}),
            ),
            step_delta(
                2,
                json!({"type": "arguments_delta", "arguments": "\"a.rs\"}"}),
            ),
            step_stop(2),
            step(
                3,
                json!({"type": "function_call", "id": SECOND, "name": "ls", "arguments": {"p": 1}}),
            ),
            step_stop(3),
            interaction(&json!({"status": "requires_action"})),
        ],
        "gemini/gemini-2.5-pro" => vec![
            part(json!({"text": "Hmm", "thought": true})),
            part(json!({"text": "Look"})),
            part(
                json!({"functionCall": {"id": FIRST, "name": "read", "args": {"path": "a.rs"}},
                "thoughtSignature": "c2ln"}),
            ),
            part(json!({"functionCall": {"id": SECOND, "name": "ls", "args": {"p": 1}}})),
            json!({"candidates": [{"content": {"role": "model", "parts": []}, "finishReason": "STOP"}],
                "usageMetadata": {"promptTokenCount": 100, "cachedContentTokenCount": 60,
                    "candidatesTokenCount": 3, "thoughtsTokenCount": 6, "totalTokenCount": 109}}),
        ],
        "mistral/mistral-large-latest" => vec![
            chat(
                json!({"role": "assistant", "content": [
                {"type": "thinking", "thinking": [{"type": "text", "text": "Hmm"}]}]}),
                None,
            ),
            chat(json!({"content": "Look"}), None),
            {
                let mut last = chat(
                    json!({"tool_calls": [
                    {"index": 0, "id": FIRST, "function": {"name": "read", "arguments": "{\"path\":\"a.rs\"}"}},
                    {"index": 1, "id": SECOND, "function": {"name": "ls", "arguments": {"p": 1}}}]}),
                    Some("tool_calls"),
                );
                last["usage"] = json!({"prompt_tokens": 100, "completion_tokens": 9, "total_tokens": 109,
                    "prompt_tokens_details": {"cached_tokens": 60}});
                last
            },
        ],
        "cohere/command-a-plus-05-2026" => vec![
            json!({"type": "message-start", "id": "m", "delta": {"message": {"role": "assistant"}}}),
            cohere("tool-plan-delta", 0, json!({"tool_plan": "Hmm"})),
            cohere(
                "content-start",
                0,
                json!({"content": {"type": "text", "text": ""}}),
            ),
            cohere("content-delta", 0, json!({"content": {"text": "Look"}})),
            json!({"type": "content-end", "index": 0}),
            cohere(
                "tool-call-start",
                0,
                json!({"tool_calls": {"id": FIRST, "type": "function",
                "function": {"name": "read", "arguments": ""}}}),
            ),
            cohere(
                "tool-call-delta",
                0,
                json!({"tool_calls": {"function": {"arguments": "{\"path\":"}}}),
            ),
            cohere(
                "tool-call-delta",
                0,
                json!({"tool_calls": {"function": {"arguments": "\"a.rs\"}"}}}),
            ),
            json!({"type": "tool-call-end", "index": 0}),
            cohere(
                "tool-call-start",
                1,
                json!({"tool_calls": {"id": SECOND, "type": "function",
                "function": {"name": "ls", "arguments": "{\"p\":1}"}}}),
            ),
            json!({"type": "tool-call-end", "index": 1}),
            json!({"type": "message-end", "delta": {"finish_reason": "TOOL_CALL", "usage": {
                "billed_units": {"input_tokens": 40, "output_tokens": 9},
                "tokens": {"input_tokens": 100, "output_tokens": 9}, "cached_tokens": 60}}}),
        ],
        other => panic!("{other}"),
    }
}

#[tokio::test]
async fn the_makers_own_formats_give_the_same_events_and_get_their_state_back() {
    // What must be in the next request, besides the answer itself.
    for (spec, path, state) in [
        (GEMINI, "/interactions", "c2ln"),
        (
            "gemini/gemini-2.5-pro",
            "/models/gemini-2.5-pro:streamGenerateContent",
            "c2ln",
        ),
        ("mistral/mistral-large-latest", "/chat/completions", "Hmm"),
        ("cohere/command-a-plus-05-2026", "/chat", "Hmm"),
    ] {
        let events = run(own, spec, &think_and_call_twice(spec)).await;
        let native = events
            .iter()
            .filter(|event| matches!(event, BackendEvent::Native(_)));
        assert_eq!(native.count(), 1, "{spec}: {events:?}");
        let call = |id: &str, name: &str, arguments: Value| {
            BackendEvent::ToolCall(ToolCall {
                id: id.into(),
                name: name.into(),
                arguments,
            })
        };
        let told: Vec<_> = events
            .iter()
            .filter(|event| !matches!(event, BackendEvent::Native(_)))
            .cloned()
            .collect();
        assert_eq!(
            told,
            [
                BackendEvent::Thinking("Hmm".into()),
                BackendEvent::Text("Look".into()),
                call(FIRST, "read", json!({"path": "a.rs"})),
                call(SECOND, "ls", json!({"p": 1})),
                BackendEvent::Usage(Usage {
                    input_tokens: 40,
                    output_tokens: 9,
                    cache_read_tokens: 60,
                    cache_write_tokens: 0,
                }),
                BackendEvent::Stop(StopReason::ToolUse),
            ],
            "{spec}"
        );

        let answer = stored(&events);
        let server = serve(sse(&[])).await;
        let _ = own(spec, &server).stream(after(&answer)).await;
        let sent = &server.received_requests().await.unwrap()[0];
        assert_eq!(sent.url.path(), path);
        let body: Value = sent.body_json().unwrap();
        let text = body.to_string();
        for part in [state, "Look", "a.rs", "out", "a\\n\\nb"] {
            assert!(text.contains(part), "{spec} lost {part}: {text}");
        }
        assert!(!text.contains("\"store\":true"), "{spec}: {text}");
        // Another model gets the answer without what only this one understands.
        let other = said(own, "openrouter/x/y", after(&answer))
            .await
            .to_string();
        assert!(
            !other.contains(state) && other.contains("Look"),
            "{spec}: {other}"
        );
    }
}

#[tokio::test]
async fn the_makers_own_formats_say_how_they_ended() {
    let gemini = |reason: &str| json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "hi"}]}, "finishReason": reason}]});
    let cohere = |reason: &str| {
        let text = json!({"message": {"content": {"text": "hi"}}});
        vec![
            json!({"type": "message-start"}),
            json!({"type": "content-delta", "index": 0, "delta": text}),
            json!({"type": "content-end", "index": 0}),
            json!({"type": "message-end", "delta": {"finish_reason": reason}}),
        ]
    };
    let mistral = |reason: &str| vec![chat(json!({"content": "hi"}), None), finish(reason)];
    let said = |status: &str| {
        vec![
            step(0, json!({"type": "model_output"})),
            step_delta(0, json!({"type": "text", "text": "hi"})),
            step_stop(0),
            interaction(&json!({"status": status})),
        ]
    };
    let old = "gemini/gemini-2.5-pro";
    let command = "cohere/command-a-plus-05-2026";
    let large = "mistral/mistral-large-latest";
    for (spec, events, want) in [
        (GEMINI, said("completed"), Ok(StopReason::EndTurn)),
        (GEMINI, said("incomplete"), Ok(StopReason::MaxTokens)),
        (GEMINI, said("failed"), Err(BackendErrorKind::Transport)),
        (
            GEMINI,
            said("completed")[..3].to_vec(),
            Err(BackendErrorKind::Transport),
        ),
        (old, vec![gemini("STOP")], Ok(StopReason::EndTurn)),
        (old, vec![gemini("MAX_TOKENS")], Ok(StopReason::MaxTokens)),
        (old, vec![gemini("SAFETY")], Ok(StopReason::Refused)),
        (
            old,
            vec![gemini("MALFORMED_FUNCTION_CALL")],
            Err(BackendErrorKind::Malformed),
        ),
        (old, vec![gemini("")], Err(BackendErrorKind::Transport)),
        (large, mistral("stop"), Ok(StopReason::EndTurn)),
        (large, mistral("model_length"), Ok(StopReason::MaxTokens)),
        (large, mistral("error"), Err(BackendErrorKind::Transport)),
        (
            large,
            mistral("stop")[..1].to_vec(),
            Err(BackendErrorKind::Transport),
        ),
        (command, cohere("COMPLETE"), Ok(StopReason::EndTurn)),
        (command, cohere("MAX_TOKENS"), Ok(StopReason::MaxTokens)),
        (command, cohere("ERROR"), Err(BackendErrorKind::Transport)),
        (
            command,
            cohere("COMPLETE")[..3].to_vec(),
            Err(BackendErrorKind::Transport),
        ),
    ] {
        let got = heard(own, spec, hello(), &events).await;
        let got = match got {
            Ok(events) => match events.last() {
                Some(BackendEvent::Stop(stop)) => Ok(*stop),
                other => panic!("{other:?}"),
            },
            Err(error) => Err(failure(Err(error)).0),
        };
        assert_eq!(got, want, "{spec} {:?}", events.last());
    }
}

/// Every call needs its result, and a result names its call by the id.
#[tokio::test]
async fn two_calls_with_one_id_are_both_kept_under_different_ids() {
    let start = |index: u64, block: Value| json!({"type": "content_block_start", "index": index, "content_block": block});
    let stop = |index: u64| json!({"type": "content_block_stop", "index": index});
    let claude = |index: u64, name: &str, arguments: &str| {
        vec![
            start(
                index,
                json!({"type": "tool_use", "id": "same", "name": name, "input": {}}),
            ),
            json!({"type": "content_block_delta", "index": index,
                "delta": {"type": "input_json_delta", "partial_json": arguments}}),
            stop(index),
        ]
    };
    let gpt = |index: u64, name: &str, arguments: &str| {
        let whole = json!({"type": "function_call", "id": format!("fc_{index}"), "call_id": "same",
            "name": name, "arguments": arguments, "status": "completed"});
        let mut first = whole.clone();
        first["arguments"] = json!("");
        vec![item("added", index, &first), item("done", index, &whole)]
    };
    let gemini = |index: u64, name: &str, arguments: &str| {
        vec![
            step(
                index,
                json!({"type": "function_call", "id": "same", "name": name, "arguments": {}}),
            ),
            step_delta(
                index,
                json!({"type": "arguments_delta", "arguments": arguments}),
            ),
            step_stop(index),
        ]
    };
    let twice = |one: &dyn Fn(u64, &str, &str) -> Vec<Value>| {
        [
            one(0, "read", "{\"path\":\"a.rs\"}"),
            one(1, "ls", "{\"p\":1}"),
        ]
        .concat()
    };
    // Both begin before either ends.
    let mut woven = twice(&gpt);
    woven.swap(1, 2);
    let done = interaction(&json!({"status": "requires_action"}));
    for (spec, events, end) in [
        (OPUS, twice(&claude), message_end("tool_use").to_vec()),
        (GPT, twice(&gpt), vec![ended(None)]),
        (GPT, woven, vec![ended(None)]),
        (GEMINI, twice(&gemini), vec![done]),
    ] {
        let events = run(own, spec, &[events, end].concat()).await;
        let calls = calls(&events);
        let mut asked: Vec<_> = calls
            .iter()
            .map(|call| (call.name.as_str(), call.arguments.clone()))
            .collect();
        asked.sort_by_key(|(name, _)| *name);
        let wanted = [("ls", json!({"p": 1})), ("read", json!({"path": "a.rs"}))];
        assert_eq!(asked, wanted, "{spec}");
        assert_ne!(calls[0].id, calls[1].id, "{spec}");

        // The next request answers both.
        let body = said(own, spec, after(&stored(&events))).await.to_string();
        for call in &calls {
            assert!(body.matches(&call.id).count() >= 2, "{spec}: {body}");
        }
    }
}

#[tokio::test]
async fn a_step_that_gemini_added_later_is_passed_over() {
    let words = |index: u64, text: &str| {
        vec![
            step(index, json!({"type": "model_output"})),
            step_delta(index, json!({"type": "text", "text": text})),
        ]
    };
    let events = [
        vec![
            step(
                0,
                json!({"type": "map_lookup", "query": {"near": "here"}, "content": [{"type": "map"}]}),
            ),
            step_delta(0, json!({"type": "map_tile", "data": "AAAA"})),
            step_delta(0, json!({"type": "text", "text": "not for the reader"})),
            step_stop(0),
        ],
        words(1, "Go "),
        // A part of a known step can be new as well.
        vec![step_delta(1, json!({"type": "mood", "mood": "calm"}))],
        vec![step_delta(1, json!({"type": "text", "text": "left"})), step_stop(1)],
        vec![interaction(&json!({}))],
    ]
    .concat();
    let events = run(own, GEMINI, &events).await;
    let said: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            BackendEvent::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(said, ["Go ", "left"]);
    let last = BackendEvent::Stop(StopReason::EndTurn);
    assert_eq!(events.last(), Some(&last));

    // One that is broken is not one that is new.
    let broken = [step(0, json!({})), interaction(&json!({}))];
    let broken = heard(own, GEMINI, hello(), &broken).await;
    assert_eq!(failure(broken).0, BackendErrorKind::Malformed);
}

#[tokio::test]
async fn an_answer_is_asked_for_twice_only_when_gemini_wants_that() {
    let words = |index: u64, text: &str| {
        vec![
            step(index, json!({"type": "model_output"})),
            step_delta(index, json!({"type": "text", "text": text})),
            step_stop(index),
        ]
    };
    let token = json!({"event_type": "interaction.status_update", "status": "in_progress",
        "continuation_token": "t"});
    let more = interaction(&json!({"status": "requires_continuation", "continuation_token": "t"}));
    let answering = async |first: Vec<Value>| {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(sse(&first))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        let rest = [words(1, "two"), vec![interaction(&json!({}))]].concat();
        Mock::given(method("POST"))
            .respond_with(sse(&rest))
            .mount(&server)
            .await;
        let answer = collect(&own(GEMINI, &server)).await;
        (answer, server.received_requests().await.unwrap().len())
    };
    let (answer, asked) = answering([words(0, "one"), vec![more]].concat()).await;
    let answer = answer.unwrap();
    assert_eq!(
        answer[..2],
        ["one", "two"].map(|text| BackendEvent::Text(text.into()))
    );
    assert_eq!(asked, 2);

    // The library would also resume a broken answer. Whether to pay again is for the engine to say.
    let (answer, asked) = answering([words(0, "one"), vec![token]].concat()).await;
    assert_eq!(failure(answer).0, BackendErrorKind::Transport);
    assert_eq!(asked, 1);
}

/// A request in which a tool has returned a picture.
fn with_a_picture() -> Request {
    let answer = Message::Assistant {
        text: String::new(),
        calls: vec![ToolCall {
            id: "a".into(),
            name: "read".into(),
            arguments: json!({}),
        }],
        native: None,
    };
    let mut request = after(&answer);
    let Some(Message::Tool { results }) = request.messages.last_mut() else {
        unreachable!()
    };
    results[0].attachments.push(Attachment {
        file: "f.png".into(),
        name: "a.png".into(),
        mime: "image/png".into(),
        bytes: 3,
        ..Attachment::default()
    });
    request.media.insert("f.png".into(), b"\x01\x02\x03".into());
    request
}

#[tokio::test]
async fn a_picture_from_a_tool_is_said_in_every_format() {
    let url = json!({"url": "data:image/png;base64,AQID"});
    let apart = json!({"type": "image_url", "image_url": url});
    let cases: [(To, &str, &str, Value); 7] = [
        (
            own,
            OPUS,
            "/messages/2/content/0/content/1",
            json!({"type": "image", "source":
            {"type": "base64", "media_type": "image/png", "data": "AQID"}}),
        ),
        (
            own,
            "openai/gpt-6-luna",
            "/input/3/output/1",
            json!({"type": "input_image", "image_url": "data:image/png;base64,AQID"}),
        ),
        (
            own,
            "gemini/gemini-3.5-flash",
            "/input/2/result/1",
            json!({"type": "image", "mime_type": "image/png", "data": "AQID"}),
        ),
        (gateway, "lan/m", "/messages/4/content/0", apart.clone()),
        (
            own,
            "groq/qwen/qwen3.8-27b",
            "/messages/4/content/0",
            apart.clone(),
        ),
        (
            own,
            "mistral/mistral-medium-latest",
            "/messages/3/content/1",
            json!({"type": "image_url", "image_url": "data:image/png;base64,AQID"}),
        ),
        (
            own,
            "cohere/command-a-plus-05-2026",
            "/messages/4/content/0",
            apart,
        ),
    ];
    for (to, spec, at, picture) in cases {
        let body = said(to, spec, with_a_picture()).await;
        assert_eq!(body.pointer(at), Some(&picture), "{spec}: {body:#}");
        assert!(body.to_string().contains("out"), "{spec}: the text is gone");
    }
}

/// Mistral's models refuse a user message straight after a tool result, also behind a gateway.
#[tokio::test]
async fn an_answer_stands_between_a_tool_and_its_picture_for_mistral() {
    let spec = "openrouter/mistralai/mistral-large-2512";
    let body = said(own, spec, with_a_picture()).await;
    let roles = body["messages"].as_array().unwrap().iter();
    let roles: Vec<_> = roles.map(|one| one["role"].as_str().unwrap()).collect();
    assert_eq!(roles[2..], ["assistant", "tool", "assistant", "user"]);
    assert_eq!(body["messages"][5]["content"][0]["type"], "image_url");
}

#[tokio::test]
async fn a_picture_that_was_left_out_leaves_only_the_text() {
    let mut request = with_a_picture();
    request.media.clear();
    let body = said(own, OPUS, request).await;
    assert_eq!(body["messages"][2]["content"][0]["content"], "out");
}

#[tokio::test]
async fn a_failure_with_a_picture_still_says_that_it_failed() {
    let mut request = with_a_picture();
    let Some(Message::Tool { results }) = request.messages.last_mut() else {
        unreachable!()
    };
    results[0].outcome = Outcome::Error;
    let body = said(own, OPUS, request).await;
    let content = &body["messages"][2]["content"][0]["content"];
    assert_eq!(content[0]["text"], "This failed:\nout");
    assert_eq!(content[1]["type"], "image");
}

#[test]
fn what_a_model_takes_is_known_before_anything_is_sent() {
    let takes = |spec: &str| {
        let settings = ProviderConfig::default();
        let made = adapter(spec, &settings, vec![key("k")], None, "").unwrap();
        ModelBackend::takes(&made)
    };
    let both = |spec: &str| (takes(spec).pictures, takes(spec).pdfs);
    assert_eq!(both("deepseek/deepseek-v4-pro"), (false, false));
    assert_eq!(both(OPUS), (true, true));
    assert_eq!(both("groq/qwen/qwen3.8-27b"), (true, false));
    assert_eq!(both("openai/brand-new"), (true, true), "nobody knows");
    // Without the model's own reading, OpenRouter would charge for another service.
    assert_eq!(both("openrouter/some/brand-new"), (true, false));
    assert!(takes("gemini/gemini-3.5-flash").room < takes(OPUS).room);
}

/// A question about a PDF, and a tool that has returned another one.
fn with_pdfs() -> Request {
    let pdf = |file: &str, name: &str| Attachment {
        file: file.into(),
        name: name.into(),
        mime: "application/pdf".into(),
        ..Attachment::default()
    };
    let mut request = with_a_picture();
    for message in &mut request.messages {
        match message {
            Message::User { attachments, .. } => attachments.push(pdf("q.pdf", "docs/q.pdf")),
            Message::Tool { results } => results[0].attachments = vec![pdf("t.pdf", "1 of look")],
            Message::Assistant { .. } => {}
        }
    }
    request.media = [("q.pdf", b"\x01\x02\x03"), ("t.pdf", b"\x04\x05\x06")]
        .map(|(file, bytes)| (file.into(), bytes.into()))
        .into();
    request
}

#[tokio::test]
async fn pdfs_are_said_in_every_format_that_has_them() {
    let chat = |name: &str, data: &str| {
        let url = format!("data:application/pdf;base64,{data}");
        json!({"type": "file", "file": {"filename": name, "file_data": url}})
    };
    let input = |name: &str, data: &str| {
        let url = format!("data:application/pdf;base64,{data}");
        json!({"type": "input_file", "filename": name, "file_data": url})
    };
    let claude = |name: &str, data: &str| {
        json!({"type": "document", "title": name, "source":
            {"type": "base64", "media_type": "application/pdf", "data": data}})
    };
    let google =
        |data: &str| json!({"type": "document", "mime_type": "application/pdf", "data": data});
    let mistral = |data: &str| json!({"type": "document_url", "document_url": format!("data:application/pdf;base64,{data}")});
    // With the name of the first, and that of the one from the tool, which had no ending.
    let cases: [(To, &str, Value, Value); 5] = [
        (
            own,
            OPUS,
            claude("q.pdf", "AQID"),
            claude("1 of look.pdf", "BAUG"),
        ),
        (
            own,
            "openai/gpt-6-luna",
            input("q.pdf", "AQID"),
            input("1 of look.pdf", "BAUG"),
        ),
        (
            own,
            "gemini/gemini-3.5-flash",
            google("AQID"),
            google("BAUG"),
        ),
        (
            own,
            "mistral/mistral-medium-latest",
            mistral("AQID"),
            mistral("BAUG"),
        ),
        (
            gateway,
            "lan/m",
            chat("q.pdf", "AQID"),
            chat("1 of look.pdf", "BAUG"),
        ),
    ];
    for (to, spec, asked, returned) in cases {
        let body = said(to, spec, with_pdfs()).await;
        assert!(holds(&body, &asked), "{spec}, of the user: {body:#}");
        assert!(holds(&body, &returned), "{spec}, of the tool: {body:#}");
        assert!(body.get("plugins").is_none(), "{spec}");
    }
}

fn holds(body: &Value, part: &Value) -> bool {
    body == part
        || match body {
            Value::Array(all) => all.iter().any(|one| holds(one, part)),
            Value::Object(all) => all.values().any(|one| holds(one, part)),
            _ => false,
        }
}

#[tokio::test]
async fn openrouter_leaves_a_pdf_to_the_model_and_keeps_the_effort() {
    let spec = "openrouter/anthropic/claude-opus-5.6:high";
    let body = said(own, spec, with_pdfs()).await;
    let native = json!([{"id": "file-parser", "pdf": {"engine": "native"}}]);
    assert_eq!(body["plugins"], native);
    assert_eq!(body["reasoning"]["effort"], "high");
    let without = said(own, spec, with_a_picture()).await;
    assert!(without.get("plugins").is_none(), "{without:#}");
}
