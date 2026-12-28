//! OpenAI's Responses API, for its models that take no tools through Chat Completions.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::http::Fault;
use super::normalize;
use crate::BackendErrorKind;
use crate::protocol::{BackendEvent, Message, Native, Request, StopReason, ToolCall, Usage};

const PROVIDER: &str = "openai";

/// Models that work through Chat Completions stay there.
pub(super) fn needed(model: &str) -> bool {
    const CHAT: &[&str] = &[
        "gpt-3",
        "gpt-4",
        "gpt-5",
        "gpt-6-sol",
        "gpt-6-luna",
        "o1",
        "o3",
        "o4",
        "chatgpt",
        "ft:",
    ];
    model.contains("codex")
        || model.contains("-pro")
        || !CHAT.iter().any(|old| model.starts_with(old))
}

pub(super) fn body(model: &str, request: &Request, max_tokens: u32) -> Value {
    let mut input = Vec::new();
    let system = request.system.join("\n\n");
    if !system.trim().is_empty() {
        // Not `instructions`, which newer models leave out of the prompt cache.
        input.push(json!({"role": "developer", "content": system}));
    }
    for message in &request.messages {
        match message {
            Message::User { text } => input.push(json!({"role": "user", "content": text})),
            Message::Assistant {
                text,
                calls,
                native,
            } => match native.as_ref().and_then(|native| replay(native, calls)) {
                Some(items) => input.extend(items),
                None => {
                    if !text.trim().is_empty() {
                        input.push(json!({"role": "assistant", "content": text}));
                    }
                    input.extend(calls.iter().map(|call| {
                        json!({
                            "type": "function_call",
                            "call_id": normalize::wire_id(&call.id, false),
                            "name": normalize::wire_name(&call.name),
                            "arguments": call.arguments.to_string(),
                        })
                    }));
                }
            },
            Message::Tool { results } => input.extend(results.iter().map(|result| {
                json!({
                    "type": "function_call_output",
                    "call_id": normalize::wire_id(&result.call_id, false),
                    "output": result.content,
                })
            })),
        }
    }
    // `reasoning.summary` is not asked for: OpenAI rejects it from organisations it has not verified.
    let mut body = json!({
        "model": model,
        "input": input,
        "stream": true,
        "store": false,
        "include": ["reasoning.encrypted_content"],
        "max_output_tokens": max_tokens,
    });
    if !request.tools.is_empty() {
        let tools = request.tools.iter().map(|tool| {
            json!({
                "type": "function",
                "name": tool.name,
                "description": tool.description,
                "parameters": tool.input_schema,
                // Left out, it means strict, which our optional arguments do not satisfy.
                "strict": false,
            })
        });
        body["tools"] = tools.collect();
    }
    body
}

/// The same request for a ChatGPT plan, which refuses an output limit and a plain list of tools:
/// https://developers.openai.com/siwc/token-sharing-open-source/preview-limitations
pub(super) fn for_plan(mut body: Value) -> Value {
    let Some(fields) = body.as_object_mut() else {
        return body;
    };
    fields.shift_remove("max_output_tokens");
    if let Some(tools) = fields.shift_remove("tools")
        && let Some(input) = fields["input"].as_array_mut()
    {
        let tools = json!({"type": "additional_tools", "role": "developer", "tools": tools});
        input.insert(0, tools);
    }
    body
}

fn is_call(item: &Value) -> bool {
    item["type"] == "function_call"
}

/// The stored output, if it is ours and still holds exactly these calls. Goes back whole and in
/// order, because encrypted reasoning belongs to the item after it.
fn replay(native: &Native, calls: &[ToolCall]) -> Option<Vec<Value>> {
    let items = native.value["items"]
        .as_array()
        .filter(|_| native.provider == PROVIDER)?;
    let ids = items
        .iter()
        .filter(|item| is_call(item))
        .map(|item| &item["call_id"]);
    ids.eq(calls.iter().map(|call| &call.id))
        .then(|| items.clone())
}

#[derive(Default)]
pub(super) struct Decoder {
    items: BTreeMap<u64, Value>,
    refused: bool,
}

impl Decoder {
    fn end(&mut self, response: &Value, out: &mut Vec<BackendEvent>) -> Result<(), Fault> {
        let mut stop = match response["incomplete_details"]["reason"].as_str() {
            _ if self.refused => StopReason::Refused,
            Some("content_filter") => StopReason::Refused,
            Some("max_output_tokens") => StopReason::MaxTokens,
            Some(reason) => {
                let why = format!("the answer ended early ({reason})");
                return Err((BackendErrorKind::Malformed, why));
            }
            None => StopReason::EndTurn,
        };
        let mut items: Vec<Value> = std::mem::take(&mut self.items).into_values().collect();
        for item in items.iter_mut().filter(|item| is_call(item)) {
            if stop == StopReason::Refused {
                break;
            }
            let text = |key: &str| item[key].as_str().unwrap_or_default();
            let raw = text("arguments");
            let call = ToolCall {
                // As its result will carry it, because a replayed item goes back as it is stored here.
                id: normalize::wire_id(&normalize::call_id(text("call_id")), false),
                name: text("name").into(),
                arguments: if stop == StopReason::MaxTokens {
                    // Shows the engine that a call was cut off, in a form that cannot run.
                    normalize::malformed(raw)
                } else {
                    stop = StopReason::ToolUse;
                    normalize::arguments(raw)
                },
            };
            item["call_id"] = json!(call.id);
            out.push(BackendEvent::ToolCall(call));
        }
        // An unfinished answer may end in reasoning without the item it belongs to.
        if matches!(stop, StopReason::EndTurn | StopReason::ToolUse) && !items.is_empty() {
            out.push(BackendEvent::Native(Native {
                provider: PROVIDER.into(),
                value: json!({ "items": items }),
            }));
        }
        out.push(BackendEvent::Usage(usage(&response["usage"])));
        out.push(BackendEvent::Stop(stop));
        Ok(())
    }
}

fn usage(usage: &Value) -> Usage {
    let count = |value: &Value| value.as_u64().unwrap_or_default();
    let details = &usage["input_tokens_details"];
    let read = count(&details["cached_tokens"]);
    let written = count(&details["cache_write_tokens"]);
    Usage {
        input_tokens: count(&usage["input_tokens"])
            .saturating_sub(read)
            .saturating_sub(written),
        output_tokens: count(&usage["output_tokens"]),
        cache_read_tokens: read,
        cache_write_tokens: written,
    }
}

impl super::http::Decoder for Decoder {
    fn event(&mut self, event: &Value, out: &mut Vec<BackendEvent>) -> Result<bool, Fault> {
        let delta = || event["delta"].as_str().unwrap_or_default().to_owned();
        match event["type"].as_str().unwrap_or_default() {
            "response.output_text.delta" => out.push(BackendEvent::Text(delta())),
            "response.refusal.delta" => {
                self.refused = true;
                out.push(BackendEvent::Text(delta()));
            }
            "response.reasoning_text.delta" | "response.reasoning_summary_text.delta" => {
                out.push(BackendEvent::Thinking(delta()));
            }
            // The first holds an empty item, the second replaces it with the whole one.
            "response.output_item.added" | "response.output_item.done" => {
                let index = event["output_index"].as_u64().unwrap_or_default();
                self.items.insert(index, event["item"].clone());
            }
            "response.completed" | "response.incomplete" => {
                self.end(&event["response"], out)?;
                return Ok(true);
            }
            "response.failed" => {
                let why = "the provider gave up on the answer".to_owned();
                return Err((BackendErrorKind::Transport, why));
            }
            _ => {}
        }
        Ok(false)
    }

    /// Only `response.completed` or `response.incomplete` ends an answer.
    fn finish(&mut self, _done: bool, _out: &mut Vec<BackendEvent>) -> Result<bool, Fault> {
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::super::http::{Decoder as _, decode};
    use super::*;
    use crate::protocol::{Outcome, ToolResult, ToolSpec};

    fn item(index: u64, item: &Value) -> Value {
        json!({"type": "response.output_item.done", "output_index": index, "item": item})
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

    fn call(arguments: &str) -> Value {
        json!({"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "read",
            "arguments": arguments, "status": "completed"})
    }

    #[test]
    fn a_tool_call_makes_the_round_trip_with_its_reasoning() {
        let reasoning =
            json!({"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "gAAA"});
        let read = call("{\"path\":\"a.rs\"}");
        let events = decode(
            Decoder::default(),
            &[
                json!({"type": "response.created", "response": {"error": null}}),
                json!({"type": "response.output_text.delta", "delta": "Look"}),
                item(0, &reasoning),
                json!({"type": "response.output_item.added", "output_index": 1, "item": call("")}),
                json!({"type": "response.function_call_arguments.delta", "delta": "{\"path"}),
                item(1, &read),
                ended(None),
            ],
        );
        let expected = ToolCall {
            id: "call_1".into(),
            name: "read".into(),
            arguments: json!({"path": "a.rs"}),
        };
        let native = Native {
            provider: "openai".into(),
            value: json!({"items": [reasoning, read]}),
        };
        assert_eq!(
            events,
            [
                BackendEvent::Text("Look".into()),
                BackendEvent::ToolCall(expected.clone()),
                BackendEvent::Native(native.clone()),
                BackendEvent::Usage(Usage {
                    input_tokens: 10,
                    output_tokens: 9,
                    cache_read_tokens: 60,
                    cache_write_tokens: 30,
                }),
                BackendEvent::Stop(StopReason::ToolUse),
            ]
        );

        let result = ToolResult {
            call_id: "call_1".into(),
            outcome: Outcome::Success,
            content: "fn main".into(),
            diff: None,
            data: Value::Null,
        };
        let answered = |native| Request {
            system: vec!["Be brief.".into()],
            messages: vec![
                Message::User { text: "go".into() },
                Message::Assistant {
                    text: "Look".into(),
                    calls: vec![expected.clone()],
                    native,
                },
                Message::Tool {
                    results: vec![result.clone()],
                },
            ],
            tools: vec![ToolSpec {
                name: "read".into(),
                description: "d".into(),
                input_schema: json!({"type": "object"}),
            }],
            max_tokens: 0,
        };
        let output =
            json!({"type": "function_call_output", "call_id": "call_1", "output": "fn main"});
        assert_eq!(
            body("gpt-6.2-sol", &answered(Some(native.clone())), 7),
            json!({
                "model": "gpt-6.2-sol",
                "input": [
                    {"role": "developer", "content": "Be brief."},
                    {"role": "user", "content": "go"},
                    reasoning, read, output,
                ],
                "stream": true,
                "store": false,
                "include": ["reasoning.encrypted_content"],
                "max_output_tokens": 7,
                "tools": [{"type": "function", "name": "read", "description": "d",
                    "parameters": {"type": "object"}, "strict": false}],
            })
        );
        // Another provider's history is rebuilt from the text and the calls.
        let foreign = Native {
            provider: "openrouter".into(),
            ..native
        };
        let rebuilt = body("gpt-6.2-sol", &answered(Some(foreign)), 7);
        assert_eq!(
            rebuilt["input"].as_array().unwrap()[2..],
            [
                json!({"role": "assistant", "content": "Look"}),
                json!({"type": "function_call", "call_id": "call_1", "name": "read",
                    "arguments": "{\"path\":\"a.rs\"}"}),
                output,
            ]
        );
    }

    #[test]
    fn a_replayed_call_and_its_result_have_the_same_id() {
        let mut read = call("{}");
        read["call_id"] = json!(format!("call.{}", "x".repeat(60)));
        let events = decode(Decoder::default(), &[item(0, &read), ended(None)]);
        let [
            BackendEvent::ToolCall(call),
            BackendEvent::Native(native),
            ..,
        ] = &events[..]
        else {
            panic!("{events:?}")
        };
        let result = ToolResult {
            call_id: call.id.clone(),
            outcome: Outcome::Success,
            content: "fn main".into(),
            diff: None,
            data: Value::Null,
        };
        let answer = Message::Assistant {
            text: String::new(),
            calls: vec![call.clone()],
            native: Some(native.clone()),
        };
        let messages = vec![
            answer,
            Message::Tool {
                results: vec![result],
            },
        ];
        let request = Request {
            messages,
            ..Request::default()
        };
        let input = &body("gpt-6.2-sol", &request, 7)["input"];
        assert_eq!(input[0]["type"], "function_call");
        assert_eq!(input[0]["call_id"], input[1]["call_id"]);
    }

    #[test]
    fn an_unfinished_answer_runs_nothing() {
        let cut = [
            item(0, &call("{\"path\":\"a\"}")),
            ended(Some("max_output_tokens")),
        ];
        let events = decode(Decoder::default(), &cut);
        assert!(
            matches!(&events[0], BackendEvent::ToolCall(call) if call.arguments["_malformed"].is_string())
        );
        assert_eq!(
            events.last(),
            Some(&BackendEvent::Stop(StopReason::MaxTokens))
        );

        let refusal = json!({"type": "response.refusal.delta", "delta": "No."});
        for refused in [
            [refusal, ended(None)],
            [item(0, &call("{}")), ended(Some("content_filter"))],
        ] {
            let events = decode(Decoder::default(), &refused);
            assert_eq!(
                events.last(),
                Some(&BackendEvent::Stop(StopReason::Refused))
            );
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(event, BackendEvent::ToolCall(_)))
            );
        }
        let error = Decoder::default().event(&ended(Some("steered")), &mut Vec::new());
        assert_eq!(error.unwrap_err().0, BackendErrorKind::Malformed);
    }
}
