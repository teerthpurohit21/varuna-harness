//! Anthropic Messages API: request building and stream decoding.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::http::Fault;
use super::normalize;
use crate::BackendErrorKind;
use crate::protocol::{
    BackendEvent, Message, Native, Outcome, Request, StopReason, ToolCall, Usage,
};

const PROVIDER: &str = "anthropic";
const VERSION: (&str, &str) = ("anthropic-version", "2026-10-21");

/// A gateway may reject fields newer than itself, so `direct` turns those off.
pub(super) fn headers(direct: bool) -> &'static [(&'static str, &'static str)] {
    if direct {
        &[
            VERSION,
            ("anthropic-beta", "thinking-binding-controls-2026-08-01"),
        ]
    } else {
        &[VERSION]
    }
}

/// Older models take a fixed thinking budget instead, and reject this setting.
fn thinks_adaptively(model: &str) -> bool {
    ![
        "claude-3",
        "claude-haiku-4-5",
        "claude-sonnet-4-5",
        "claude-opus-4-5",
        "claude-opus-4-1",
    ]
    .iter()
    .any(|old| model.starts_with(old))
}

/// The API rejects blank text blocks.
fn text_block(text: &str) -> Option<Value> {
    (!text.trim().is_empty()).then(|| json!({"type": "text", "text": text}))
}

pub(super) fn body(model: &str, request: &Request, max_tokens: u32, direct: bool) -> Value {
    let cache = json!({"type": "ephemeral"});
    let mut system: Vec<Value> = request
        .system
        .iter()
        .filter_map(|text| text_block(text))
        .collect();
    let mut tools: Vec<Value> = request
        .tools
        .iter()
        .map(|tool| {
            let mut spec = json!({
                "name": tool.name,
                "description": tool.description,
                "input_schema": tool.input_schema,
            });
            if direct {
                // Without it a large argument arrives as minutes of silence, then all at once.
                spec["eager_input_streaming"] = json!(true);
            }
            spec
        })
        .collect();
    // The provider renders tools, then system, then messages. Mark the most stable block and the end
    // of the fixed prefix; the top-level marker below follows the end of the conversation.
    let last = system.len().saturating_sub(1);
    if system.is_empty() {
        if let Some(tool) = tools.last_mut() {
            tool["cache_control"] = cache.clone();
        }
    } else {
        system[0]["cache_control"] = cache.clone();
        system[last]["cache_control"] = cache.clone();
    }

    let mut body = json!({
        "model": model,
        "max_tokens": max_tokens,
        "stream": true,
        "cache_control": cache,
        "messages": messages(&request.messages),
    });
    if !system.is_empty() {
        body["system"] = json!(system);
    }
    if !tools.is_empty() {
        body["tools"] = json!(tools);
    }
    if thinks_adaptively(model) {
        body["thinking"] = json!({"type": "adaptive", "display": "summarized"});
        if direct {
            // Compaction rewrites history. Thinking tied to the old history is dropped, not a 400.
            body["thinking"]["block_binding"] = json!({"prefix_mismatch_behavior": "drop_block"});
        }
    }
    body
}

fn messages(history: &[Message]) -> Vec<Value> {
    let mut wire = Vec::new();
    for message in history {
        let (role, content) = match message {
            Message::User { text } => ("user", text_block(text).into_iter().collect()),
            Message::Assistant {
                text,
                calls,
                native,
            } => {
                let content = native
                    .as_ref()
                    .and_then(|native| replay(native, calls))
                    .unwrap_or_else(|| {
                        let calls = calls.iter().map(|call| {
                            json!({
                                "type": "tool_use",
                                "id": normalize::wire_name(&call.id),
                                "name": normalize::wire_name(&call.name),
                                "input": call.arguments,
                            })
                        });
                        text_block(text).into_iter().chain(calls).collect()
                    });
                ("assistant", content)
            }
            Message::Tool { results } => {
                let results = results.iter().map(|result| {
                    json!({
                        "type": "tool_result",
                        "tool_use_id": normalize::wire_name(&result.call_id),
                        "content": result.content,
                        "is_error": result.outcome != Outcome::Success,
                    })
                });
                ("user", results.collect())
            }
        };
        let content: Vec<Value> = content;
        if !content.is_empty() {
            wire.push(json!({"role": role, "content": content}));
        }
    }
    wire
}

fn is_thinking(block: &Value) -> bool {
    matches!(
        block["type"].as_str(),
        Some("thinking" | "redacted_thinking")
    )
}

/// The stored blocks, if they are ours and still hold exactly these calls: every `tool_use` sent
/// needs its result. Thinking that led to nothing is not worth a turn of its own.
fn replay(native: &Native, calls: &[ToolCall]) -> Option<Vec<Value>> {
    let blocks = native
        .value
        .as_array()
        .filter(|_| native.provider == PROVIDER)
        .filter(|blocks| !blocks.iter().all(is_thinking))?;
    let ids = blocks
        .iter()
        .filter(|block| block["type"] == "tool_use")
        .map(|block| &block["id"]);
    ids.eq(calls.iter().map(|call| &call.id))
        .then(|| blocks.clone())
}

#[derive(Default)]
pub(super) struct Decoder {
    blocks: BTreeMap<u64, Block>,
    usage: Usage,
    stop: Option<StopReason>,
}

struct Block {
    value: Value,
    /// `tool_use` input, still arriving as JSON text.
    input: String,
}

impl Block {
    fn append(&mut self, key: &str, text: &str) {
        match self.value.get_mut(key) {
            Some(Value::String(existing)) => existing.push_str(text),
            _ => self.value[key] = json!(text),
        }
    }

    fn is_call(&self) -> bool {
        self.value["type"] == "tool_use"
    }

    fn call(&mut self, cut_off: bool) -> ToolCall {
        let sent_whole = self.value["input"]
            .as_object()
            .is_some_and(|input| !input.is_empty());
        if cut_off {
            // Shows the engine that a call was cut off, in a form that cannot run.
            self.value["input"] = normalize::malformed(&self.input);
        } else if !sent_whole || !self.input.is_empty() {
            self.value["input"] = normalize::arguments(&self.input);
        }
        // As its result will carry it, because a replayed block goes back as it is stored here.
        let id = normalize::call_id(self.value["id"].as_str().unwrap_or_default());
        let id = normalize::wire_name(&id);
        self.value["id"] = json!(id);
        ToolCall {
            id,
            name: self.value["name"].as_str().unwrap_or_default().into(),
            arguments: self.value["input"].clone(),
        }
    }

    fn replayable(&self) -> bool {
        match self.value["type"].as_str() {
            Some("text") => !self.value["text"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .is_empty(),
            // Cut off before it was signed.
            Some("thinking") => self.value["signature"]
                .as_str()
                .is_some_and(|sig| !sig.is_empty()),
            _ => true,
        }
    }
}

impl Decoder {
    /// Each report is cumulative, and later ones may leave fields out.
    fn read_usage(&mut self, usage: &Value) {
        let read = |key: &str, field: &mut u64| {
            if let Some(count) = usage[key].as_u64() {
                *field = count;
            }
        };
        read("input_tokens", &mut self.usage.input_tokens);
        read("output_tokens", &mut self.usage.output_tokens);
        read("cache_read_input_tokens", &mut self.usage.cache_read_tokens);
        read(
            "cache_creation_input_tokens",
            &mut self.usage.cache_write_tokens,
        );
    }

    fn end(&mut self, out: &mut Vec<BackendEvent>) {
        // Not before the stop reason is known: an answer that was refused calls nothing.
        let stop = self.stop.unwrap_or(StopReason::EndTurn);
        if stop == StopReason::Refused {
            self.blocks.retain(|_, block| !block.is_call());
        }
        for block in self.blocks.values_mut().filter(|block| block.is_call()) {
            out.push(BackendEvent::ToolCall(
                block.call(stop == StopReason::MaxTokens),
            ));
        }
        let blocks: Vec<Value> = std::mem::take(&mut self.blocks)
            .into_values()
            .filter(Block::replayable)
            .map(|block| block.value)
            .collect();
        if blocks.iter().any(is_thinking) {
            out.push(BackendEvent::Native(Native {
                provider: PROVIDER.into(),
                value: Value::Array(blocks),
            }));
        }
        out.push(BackendEvent::Usage(self.usage));
        out.push(BackendEvent::Stop(stop));
    }
}

impl super::http::Decoder for Decoder {
    fn event(&mut self, event: &Value, out: &mut Vec<BackendEvent>) -> Result<bool, Fault> {
        let index = event["index"].as_u64().unwrap_or_default();
        match event["type"].as_str().unwrap_or_default() {
            "message_start" => {
                self.read_usage(&event["message"]["usage"]);
                out.push(BackendEvent::Usage(self.usage));
            }
            "content_block_start" if event["content_block"].is_object() => {
                let value = event["content_block"].clone();
                self.blocks.insert(
                    index,
                    Block {
                        value,
                        input: String::new(),
                    },
                );
            }
            "content_block_delta" => {
                let Some(block) = self.blocks.get_mut(&index) else {
                    return Ok(false);
                };
                let delta = &event["delta"];
                let text = |key: &str| delta[key].as_str().unwrap_or_default();
                match delta["type"].as_str().unwrap_or_default() {
                    "text_delta" => {
                        block.append("text", text("text"));
                        out.push(BackendEvent::Text(text("text").into()));
                    }
                    "thinking_delta" => {
                        block.append("thinking", text("thinking"));
                        // Empty ones only keep the connection alive.
                        if !text("thinking").is_empty() {
                            out.push(BackendEvent::Thinking(text("thinking").into()));
                        }
                    }
                    "signature_delta" => block.append("signature", text("signature")),
                    "input_json_delta" => block.input.push_str(text("partial_json")),
                    _ => {}
                }
            }
            "message_delta" => {
                self.read_usage(&event["usage"]);
                self.stop = match event["delta"]["stop_reason"].as_str() {
                    None => self.stop,
                    Some("tool_use") => Some(StopReason::ToolUse),
                    Some("max_tokens" | "model_context_window_exceeded") => {
                        Some(StopReason::MaxTokens)
                    }
                    Some("refusal") => Some(StopReason::Refused),
                    Some("end_turn" | "stop_sequence") => Some(StopReason::EndTurn),
                    // Success has a known name.
                    Some(reason) => {
                        let why = format!("the answer ended for an unknown reason ({reason})");
                        return Err((BackendErrorKind::Malformed, why));
                    }
                };
            }
            "message_stop" => {
                self.end(out);
                return Ok(true);
            }
            // `ping`, and whatever the API adds later.
            _ => {}
        }
        Ok(false)
    }

    /// Only `message_stop` completes an answer.
    fn finish(&mut self, _done: bool, _out: &mut Vec<BackendEvent>) -> Result<bool, Fault> {
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::super::http::decode;
    use super::*;
    use crate::protocol::{ToolResult, ToolSpec};

    fn start(index: u64, block: Value) -> Value {
        json!({"type": "content_block_start", "index": index, "content_block": block})
    }

    fn delta(index: u64, delta: Value) -> Value {
        json!({"type": "content_block_delta", "index": index, "delta": delta})
    }

    fn stop(index: u64) -> Value {
        json!({"type": "content_block_stop", "index": index})
    }

    fn end(reason: &str) -> [Value; 2] {
        [
            json!({"type": "message_delta", "delta": {"stop_reason": reason}, "usage": {"output_tokens": 89}}),
            json!({"type": "message_stop"}),
        ]
    }

    fn thinking_then_call() -> Vec<BackendEvent> {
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
            delta(0, json!({"type": "signature_delta", "signature": "c2ln"})),
            stop(0),
            start(1, json!({"type": "text", "text": ""})),
            delta(1, json!({"type": "text_delta", "text": "Reading "})),
            delta(1, json!({"type": "text_delta", "text": "a.rs"})),
            stop(1),
            start(
                2,
                json!({"type": "tool_use", "id": "toolu_1", "name": "read", "input": {}}),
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
        events.extend(end("tool_use"));
        decode(Decoder::default(), &events)
    }

    #[test]
    fn decodes_thinking_text_and_a_call() {
        let call = ToolCall {
            id: "toolu_1".into(),
            name: "read".into(),
            arguments: json!({"path": "a.rs"}),
        };
        let usage = Usage {
            input_tokens: 25,
            output_tokens: 1,
            cache_read_tokens: 4000,
            cache_write_tokens: 100,
        };
        let native = json!([
            {"type": "thinking", "thinking": "Read it.", "signature": "c2ln"},
            {"type": "text", "text": "Reading a.rs"},
            {"type": "tool_use", "id": "toolu_1", "name": "read", "input": {"path": "a.rs"}},
        ]);
        assert_eq!(
            thinking_then_call(),
            [
                BackendEvent::Usage(usage),
                BackendEvent::Thinking("Read it.".into()),
                BackendEvent::Text("Reading ".into()),
                BackendEvent::Text("a.rs".into()),
                BackendEvent::ToolCall(call),
                BackendEvent::Native(Native {
                    provider: "anthropic".into(),
                    value: native
                }),
                BackendEvent::Usage(Usage {
                    output_tokens: 89,
                    ..usage
                }),
                BackendEvent::Stop(StopReason::ToolUse),
            ]
        );
    }

    fn assistant(events: Vec<BackendEvent>) -> Message {
        let (mut text, mut calls, mut native) = (String::new(), Vec::new(), None);
        for event in events {
            match event {
                BackendEvent::Text(part) => text.push_str(&part),
                BackendEvent::ToolCall(call) => calls.push(call),
                BackendEvent::Native(value) => native = Some(value),
                _ => {}
            }
        }
        Message::Assistant {
            text,
            calls,
            native,
        }
    }

    fn result(id: &str, outcome: Outcome) -> ToolResult {
        ToolResult {
            call_id: id.into(),
            outcome,
            content: "out".into(),
            diff: None,
            data: Value::Null,
        }
    }

    #[test]
    fn replays_thinking_only_when_it_is_ours_and_whole() {
        let ours = assistant(thinking_then_call());
        let blocks = |message: &Message| {
            let wire = messages(std::slice::from_ref(message));
            wire[0]["content"]
                .as_array()
                .unwrap()
                .iter()
                .map(|block| block["type"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(blocks(&ours), ["thinking", "text", "tool_use"]);

        let Message::Assistant {
            text,
            calls,
            native: Some(native),
        } = ours
        else {
            panic!()
        };
        let foreign = Native {
            provider: "deepseek".into(),
            value: native.value.clone(),
        };
        let foreign = Message::Assistant {
            text: text.clone(),
            calls: calls.clone(),
            native: Some(foreign),
        };
        assert_eq!(blocks(&foreign), ["text", "tool_use"]);
        // The engine dropped the call, so replaying it would leave it without a result.
        let dropped = Message::Assistant {
            text,
            calls: Vec::new(),
            native: Some(native),
        };
        assert_eq!(blocks(&dropped), ["text"]);
    }

    #[test]
    fn cut_off_calls_are_malformed_not_empty() {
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
            events.extend(end("max_tokens"));
            let events = decode(Decoder::default(), &events);
            let [
                BackendEvent::ToolCall(call),
                ..,
                BackendEvent::Stop(StopReason::MaxTokens),
            ] = &events[..]
            else {
                panic!("{events:?}")
            };
            assert_eq!(call.arguments, json!({"_malformed": partial}));
            // The unsigned thinking block cannot be replayed.
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(event, BackendEvent::Native(_)))
            );
        }
    }

    #[test]
    fn no_call_survives_an_answer_that_was_cut_off_or_refused() {
        for (reason, want) in [
            ("max_tokens", StopReason::MaxTokens),
            ("refusal", StopReason::Refused),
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
            events.extend(end(reason));
            let events = decode(Decoder::default(), &events);
            assert_eq!(events.last(), Some(&BackendEvent::Stop(want)));
            for event in &events {
                if let BackendEvent::ToolCall(call) = event {
                    assert!(
                        call.arguments["_malformed"].is_string(),
                        "{reason}: {call:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_signature_may_arrive_in_pieces() {
        let mut events = vec![
            start(
                0,
                json!({"type": "thinking", "thinking": "hm", "signature": ""}),
            ),
            delta(0, json!({"type": "signature_delta", "signature": "c2"})),
            delta(0, json!({"type": "signature_delta", "signature": "ln"})),
            stop(0),
            start(1, json!({"type": "text", "text": "Done."})),
            stop(1),
        ];
        events.extend(end("end_turn"));
        let message = assistant(decode(Decoder::default(), &events));
        let wire = messages(std::slice::from_ref(&message));
        assert_eq!(wire[0]["content"][0]["signature"], "c2ln");
    }

    #[test]
    fn thinking_alone_is_not_replayed() {
        let thought = json!([{"type": "thinking", "thinking": "hm", "signature": "c2ln"}]);
        let message = Message::Assistant {
            text: String::new(),
            calls: Vec::new(),
            native: Some(Native {
                provider: "anthropic".into(),
                value: thought,
            }),
        };
        assert!(messages(&[message]).is_empty());
    }

    #[test]
    fn a_call_without_arguments_is_an_empty_object() {
        let mut events = vec![
            start(
                0,
                json!({"type": "tool_use", "id": "t", "name": "status", "input": {}}),
            ),
            stop(0),
        ];
        events.extend(end("tool_use"));
        let events = decode(Decoder::default(), &events);
        assert!(matches!(&events[0], BackendEvent::ToolCall(call) if call.arguments == json!({})));
    }

    #[test]
    fn maps_stop_reasons() {
        for (reason, want) in [
            ("end_turn", StopReason::EndTurn),
            ("stop_sequence", StopReason::EndTurn),
            ("tool_use", StopReason::ToolUse),
            ("max_tokens", StopReason::MaxTokens),
            ("model_context_window_exceeded", StopReason::MaxTokens),
            ("refusal", StopReason::Refused),
        ] {
            let events = decode(Decoder::default(), &end(reason));
            assert_eq!(events.last(), Some(&BackendEvent::Stop(want)), "{reason}");
        }
    }

    #[test]
    fn an_answer_that_ended_for_an_unknown_reason_is_not_finished() {
        use super::super::http::Decoder as _;
        let [reason, _] = end("pause_turn");
        let error = Decoder::default().event(&reason, &mut Vec::new());
        assert_eq!(error.unwrap_err().0, BackendErrorKind::Malformed);
    }

    #[test]
    fn a_replayed_call_and_its_result_have_the_same_id() {
        let thought = json!({"type": "thinking", "thinking": "hm", "signature": "c2ln"});
        let call = json!({"type": "tool_use", "id": "functions.ls:0", "name": "ls", "input": {}});
        let mut events = vec![start(0, thought), start(1, call)];
        events.extend(end("tool_use"));
        let answer = assistant(decode(Decoder::default(), &events));
        let Message::Assistant { calls, .. } = &answer else {
            panic!("{answer:?}")
        };
        let results = vec![result(&calls[0].id, Outcome::Success)];
        let wire = messages(&[answer.clone(), Message::Tool { results }]);
        assert_eq!(wire[0]["content"][0]["type"], "thinking");
        assert_eq!(wire[0]["content"][1]["id"], "functions_ls_0");
        assert_eq!(wire[1]["content"][0]["tool_use_id"], "functions_ls_0");
    }

    #[test]
    fn builds_a_cacheable_request() {
        let tool = |name: &str| ToolSpec {
            name: name.into(),
            description: "d".into(),
            input_schema: json!({"type": "object"}),
        };
        let request = Request {
            system: vec![
                "stable".into(),
                " ".into(),
                "project".into(),
                "today".into(),
            ],
            messages: vec![
                Message::User { text: "go".into() },
                Message::Assistant {
                    text: "\n".into(),
                    calls: vec![ToolCall {
                        id: "functions.ls:0".into(),
                        name: "ls".into(),
                        arguments: json!({}),
                    }],
                    native: None,
                },
                Message::Tool {
                    results: vec![
                        result("functions.ls:0", Outcome::Success),
                        result("b", Outcome::Denied),
                    ],
                },
                Message::Assistant {
                    text: String::new(),
                    calls: Vec::new(),
                    native: None,
                },
            ],
            tools: vec![tool("a"), tool("b")],
            max_tokens: 0,
        };
        let body = body("claude-opus-5-6", &request, 9, true);
        let marked = |blocks: &Value| -> Vec<bool> {
            blocks
                .as_array()
                .unwrap()
                .iter()
                .map(|b| b.get("cache_control").is_some())
                .collect()
        };
        assert_eq!(marked(&body["system"]), [true, false, true]);
        assert_eq!(marked(&body["tools"]), [false, false]);
        assert!(body["cache_control"].is_object());
        assert_eq!(body["max_tokens"], 9);
        assert_eq!(body["thinking"]["type"], "adaptive");
        assert_eq!(
            body["messages"],
            json!([
                {"role": "user", "content": [{"type": "text", "text": "go"}]},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "functions_ls_0", "name": "ls", "input": {}}]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "functions_ls_0", "content": "out", "is_error": false},
                    {"type": "tool_result", "tool_use_id": "b", "content": "out", "is_error": true}]},
            ])
        );

        let bare = Request {
            system: Vec::new(),
            ..request
        };
        let body = super::body("claude-haiku-4-5", &bare, 9, false);
        assert_eq!(marked(&body["tools"]), [false, true]);
        assert!(body.get("system").is_none() && body.get("thinking").is_none());
        assert!(!body.to_string().contains("eager_input_streaming"));
    }
}
