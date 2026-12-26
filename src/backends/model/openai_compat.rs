//! OpenAI Chat Completions, as spoken by OpenAI, Gemini, DeepSeek, OpenRouter, Ollama and
//! self-hosted servers.

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use super::catalog::{self, OLLAMA};
use super::normalize::{self, Piece, PrintedCalls};
use crate::protocol::{
    BackendEvent, Message, Native, Request, StopReason, ToolCall, ToolSpec, Usage,
};

/// OpenAI models that take tools here only with reasoning off. Older ones reject the setting, and
/// gpt-6.1 and later take no tools here at all.
const NO_REASONING_WITH_TOOLS: &[&str] =
    &["gpt-5.4", "gpt-5.5", "gpt-5.6", "gpt-6-sol", "gpt-6-luna"];

pub(super) fn body(provider: &str, model: &str, request: &Request, max_tokens: u32) -> Value {
    let mut messages = Vec::new();
    // One block, because many local chat templates accept a single system message.
    let system = request.system.join("\n\n");
    if !system.trim().is_empty() {
        messages.push(json!({"role": "system", "content": system}));
    }
    for message in &request.messages {
        match message {
            Message::User { text } => messages.push(json!({"role": "user", "content": text})),
            // Says nothing, and some providers reject it.
            Message::Assistant { text, calls, .. }
                if calls.is_empty() && text.trim().is_empty() => {}
            Message::Assistant {
                text,
                calls,
                native,
            } => {
                messages.push(assistant(provider, model, text, calls, native.as_ref()));
            }
            Message::Tool { results } => messages.extend(results.iter().map(|result| {
                json!({
                    "role": "tool",
                    "tool_call_id": normalize::wire_name(&result.call_id),
                    "content": result.content,
                })
            })),
        }
    }
    let limit = if provider == "openai" {
        "max_completion_tokens"
    } else {
        "max_tokens"
    };
    let mut body = json!({
        "model": model,
        "messages": messages,
        "stream": true,
        "stream_options": {"include_usage": true},
        (limit): max_tokens,
    });
    if !request.tools.is_empty() {
        body["tools"] = request.tools.iter().map(tool).collect();
        if provider == "openai"
            && NO_REASONING_WITH_TOOLS
                .iter()
                .any(|old| model.starts_with(old))
        {
            body["reasoning_effort"] = json!("none");
        }
    }
    if provider == "openrouter" && catalog::family(provider, model) == "anthropic" {
        // Every other vendor caches on its own; Claude only when asked.
        body["cache_control"] = json!({"type": "ephemeral"});
    }
    body
}

fn tool(spec: &ToolSpec) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": spec.name,
            "description": spec.description,
            "parameters": spec.input_schema,
        },
    })
}

fn assistant(
    provider: &str,
    model: &str,
    text: &str,
    calls: &[ToolCall],
    native: Option<&Native>,
) -> Value {
    let native = native
        .filter(|native| native.provider == provider)
        .map(|native| &native.value);
    let kept = |key: &str| native.and_then(|native| native.get(key));
    let mut message = json!({"role": "assistant", "content": text});
    if !calls.is_empty() {
        let mut wire: Vec<Value> = calls
            .iter()
            .map(|call| {
                let mut wire = json!({
                    "id": normalize::wire_name(&call.id),
                    "type": "function",
                    "function": {
                        "name": normalize::wire_name(&call.name),
                        "arguments": call.arguments.to_string(),
                    },
                });
                if let Some(extra) = kept("extra_content").and_then(|extra| extra.get(&call.id)) {
                    wire["extra_content"] = extra.clone();
                }
                wire
            })
            .collect();
        if provider == "gemini"
            && !model.starts_with("gemini-2")
            && wire[0].get("extra_content").is_none()
        {
            // Gemini rejects a first call without its signature. This is Google's documented value
            // for a call that another model made.
            wire[0]["extra_content"] =
                json!({"google": {"thought_signature": "skip_thought_signature_validator"}});
        }
        message["tool_calls"] = json!(wire);
    }
    match provider {
        // DeepSeek rejects a history with tools whose reasoning was left out.
        "deepseek" => {
            message["reasoning_content"] = kept("reasoning_content").cloned().unwrap_or(json!(""));
        }
        // Signed by the vendor behind the model, so useless to any other model.
        "openrouter" if kept("model").is_some_and(|made_by| made_by == model) => {
            if let Some(details) = kept("reasoning_details") {
                message["reasoning_details"] = details.clone();
            }
        }
        _ => {}
    }
    message
}

pub(super) struct Decoder {
    provider: String,
    model: String,
    /// Finds calls printed as text. Only for models that are not trained to use the real format.
    printed: Option<PrintedCalls>,
    calls: Vec<Partial>,
    /// Ids already in the conversation. Some servers restart at `call_0` every turn.
    used_ids: HashSet<String>,
    reasoning: String,
    reasoning_details: Vec<Value>,
    usage: Usage,
    stop: Option<StopReason>,
}

#[derive(Default)]
struct Partial {
    index: Option<u64>,
    id: String,
    name: String,
    arguments: String,
    /// Gemini's thought signature.
    extra: Option<Value>,
}

impl Decoder {
    pub(super) fn new(provider: &str, model: &str, request: &Request) -> Self {
        let known = catalog::PROVIDERS.iter().any(|(id, ..)| *id == provider);
        let used_ids = request
            .messages
            .iter()
            .filter_map(|message| match message {
                Message::Assistant { calls, .. } => Some(calls),
                _ => None,
            })
            .flatten()
            .map(|call| call.id.clone())
            .collect();
        Self {
            provider: provider.into(),
            model: model.into(),
            printed: (!known && !request.tools.is_empty()).then(PrintedCalls::default),
            calls: Vec::new(),
            used_ids,
            reasoning: String::new(),
            reasoning_details: Vec::new(),
            usage: Usage::default(),
            stop: None,
        }
    }

    fn add_fragment(&mut self, fragment: &Value) {
        let index = fragment["index"].as_u64();
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let id = text(&fragment["id"]);
        let function = &fragment["function"];
        let name = text(&function["name"]);
        // Some servers number every parallel call 0, or not at all: a new id is a new call, and
        // without an index so is a new name.
        let existing = self
            .calls
            .iter()
            .rposition(|call| call.index == index)
            .filter(|&at| {
                let same_id =
                    id.is_empty() || self.calls[at].id.is_empty() || self.calls[at].id == id;
                same_id && (index.is_some() || name.is_empty())
            });
        let at = existing.unwrap_or_else(|| {
            self.calls.push(Partial {
                index,
                ..Partial::default()
            });
            self.calls.len() - 1
        });
        let call = &mut self.calls[at];
        if call.id.is_empty() {
            call.id = id;
        }
        if call.name.is_empty() {
            call.name = name;
        }
        match &function["arguments"] {
            Value::String(part) => call.arguments.push_str(part),
            Value::Null => {}
            whole => call.arguments.push_str(&whole.to_string()),
        }
        if !fragment["extra_content"].is_null() {
            call.extra = Some(fragment["extra_content"].clone());
        }
    }

    fn add_piece(&mut self, piece: Piece, out: &mut Vec<BackendEvent>) {
        match piece {
            Piece::Text(text) => out.push(BackendEvent::Text(text)),
            Piece::Call { name, arguments } => self.calls.push(Partial {
                name,
                arguments: arguments.to_string(),
                // Never matches a server's index, so no later fragment lands here.
                index: Some(u64::MAX),
                ..Partial::default()
            }),
        }
    }

    fn add_reasoning(&mut self, delta: &Value, out: &mut Vec<BackendEvent>) {
        let details = delta["reasoning_details"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut shown = String::new();
        for detail in details {
            shown.push_str(
                detail["text"]
                    .as_str()
                    .or(detail["summary"].as_str())
                    .unwrap_or_default(),
            );
            merge_detail(&mut self.reasoning_details, detail);
        }
        // The same reasoning may be sent under two names.
        if let Some(text) = delta["reasoning_content"]
            .as_str()
            .or(delta["reasoning"].as_str())
        {
            shown = text.into();
        }
        if !shown.is_empty() {
            self.reasoning.push_str(&shown);
            out.push(BackendEvent::Thinking(shown));
        }
    }

    fn read_usage(&mut self, usage: &Value) {
        let count = |value: &Value| value.as_u64().unwrap_or_default();
        let details = &usage["prompt_tokens_details"];
        let prompt = count(&usage["prompt_tokens"]);
        let read = count(&details["cached_tokens"]).max(count(&usage["prompt_cache_hit_tokens"]));
        let written = count(&details["cache_write_tokens"]);
        self.usage = Usage {
            input_tokens: prompt.saturating_sub(read).saturating_sub(written),
            // Gemini counts thinking, which it bills as output, only in the total.
            output_tokens: count(&usage["completion_tokens"])
                .max(count(&usage["total_tokens"]).saturating_sub(prompt)),
            cache_read_tokens: read,
            cache_write_tokens: written,
        };
    }

    fn native(&mut self, extra: Map<String, Value>) -> Option<Native> {
        let mut value = Map::new();
        if self.provider == "deepseek" && !self.reasoning.is_empty() {
            value.insert(
                "reasoning_content".into(),
                json!(std::mem::take(&mut self.reasoning)),
            );
        }
        if !self.reasoning_details.is_empty() {
            let details = std::mem::take(&mut self.reasoning_details);
            value.insert("reasoning_details".into(), json!(details));
        }
        if !extra.is_empty() {
            value.insert("extra_content".into(), Value::Object(extra));
        }
        if value.is_empty() {
            return None;
        }
        value.insert("model".into(), json!(self.model));
        Some(Native {
            provider: self.provider.clone(),
            value: Value::Object(value),
        })
    }
}

/// Joins a streamed piece of reasoning to the block it continues.
fn merge_detail(details: &mut Vec<Value>, piece: &Value) {
    let Some(fields) = piece.as_object() else {
        return;
    };
    let last = details
        .last_mut()
        .and_then(Value::as_object_mut)
        .filter(|last| {
            last.get("type") == fields.get("type") && last.get("index") == fields.get("index")
        });
    let Some(last) = last else {
        details.push(piece.clone());
        return;
    };
    for (key, value) in fields {
        match (last.get_mut(key), value) {
            (_, Value::Null) => {}
            (Some(Value::String(whole)), Value::String(part))
                if matches!(key.as_str(), "text" | "summary" | "data") =>
            {
                whole.push_str(part);
            }
            _ => {
                last.insert(key.clone(), value.clone());
            }
        }
    }
}

impl super::http::Decoder for Decoder {
    fn event(&mut self, event: &Value, out: &mut Vec<BackendEvent>) -> Result<bool, String> {
        if event["usage"].is_object() {
            self.read_usage(&event["usage"]);
            out.push(BackendEvent::Usage(self.usage));
        }
        let choice = &event["choices"][0];
        let delta = &choice["delta"];
        self.add_reasoning(delta, out);
        if let Some(text) = delta["content"].as_str().filter(|text| !text.is_empty()) {
            let pieces = match &mut self.printed {
                Some(printed) => printed.push(text),
                None => vec![Piece::Text(text.into())],
            };
            for piece in pieces {
                self.add_piece(piece, out);
            }
        }
        for fragment in delta["tool_calls"].as_array().into_iter().flatten() {
            self.add_fragment(fragment);
        }
        self.stop = match choice["finish_reason"].as_str() {
            None => self.stop,
            Some("length") => Some(StopReason::MaxTokens),
            Some("content_filter") => Some(StopReason::Refused),
            Some(reason @ ("error" | "aborted" | "insufficient_system_resource")) => {
                return Err(format!("the provider gave up on the answer ({reason})"));
            }
            Some(_) => Some(StopReason::EndTurn),
        };
        Ok(false)
    }

    fn finish(&mut self, done: bool, out: &mut Vec<BackendEvent>) -> bool {
        if self.stop.is_none() && !done {
            return false;
        }
        if let Some(piece) = self.printed.as_mut().and_then(PrintedCalls::finish) {
            self.add_piece(piece, out);
        }
        let calls = std::mem::take(&mut self.calls);
        let mut stop = self.stop.unwrap_or(StopReason::EndTurn);
        if stop == StopReason::EndTurn && !calls.is_empty() {
            // Several servers say "stop" even when they called a tool.
            stop = StopReason::ToolUse;
        }
        let last = calls.len().saturating_sub(1);
        let mut extra = Map::new();
        for (at, call) in calls.into_iter().enumerate() {
            let fresh = !self.used_ids.contains(&call.id);
            let id = normalize::call_id(if fresh { &call.id } else { "" });
            self.used_ids.insert(id.clone());
            if let Some(content) = call.extra {
                extra.insert(id.clone(), content);
            }
            let cut_off = stop == StopReason::MaxTokens && at == last;
            let arguments = if cut_off && call.arguments.trim().is_empty() {
                normalize::malformed(&call.arguments)
            } else {
                normalize::arguments(&call.arguments)
            };
            out.push(BackendEvent::ToolCall(ToolCall {
                id,
                name: call.name,
                arguments,
            }));
        }
        out.extend(self.native(extra).map(BackendEvent::Native));
        out.push(BackendEvent::Usage(self.usage));
        out.push(BackendEvent::Stop(stop));
        true
    }
}

/// The chat endpoint for a provider, or `None` when nothing says where it is.
pub(super) fn url(provider: &str, base_url: Option<&str>, ollama_root: &str) -> Option<String> {
    let base = match base_url {
        _ if provider == OLLAMA => format!("{ollama_root}/v1"),
        Some(base) => base.trim_end_matches('/').to_owned(),
        None => catalog::PROVIDERS
            .iter()
            .find(|(id, ..)| *id == provider)?
            .1
            .to_owned(),
    };
    Some(format!("{base}/chat/completions"))
}

#[cfg(test)]
mod tests {
    use super::super::http::decode;
    use super::*;
    use crate::protocol::{Outcome, ToolResult};

    fn chunk(delta: Value) -> Value {
        json!({"choices": [{"index": 0, "delta": delta, "finish_reason": null}]})
    }

    fn finish(reason: &str) -> Value {
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": reason}]})
    }

    fn call(fragment: Value) -> Value {
        chunk(json!({"tool_calls": [fragment]}))
    }

    fn with_tools(messages: Vec<Message>) -> Request {
        let spec = ToolSpec {
            name: "read".into(),
            description: "d".into(),
            input_schema: json!({}),
        };
        Request {
            system: vec!["a".into(), "b".into()],
            messages,
            tools: vec![spec],
            max_tokens: 5,
        }
    }

    fn run(provider: &str, model: &str, events: &[Value]) -> Vec<BackendEvent> {
        decode(
            Decoder::new(provider, model, &with_tools(Vec::new())),
            events,
        )
    }

    fn calls(events: &[BackendEvent]) -> Vec<ToolCall> {
        events
            .iter()
            .filter_map(|event| match event {
                BackendEvent::ToolCall(call) => Some(call.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn assembles_interleaved_fragments_by_index() {
        let events = run(
            "openai",
            "gpt-6-sol",
            &[
                chunk(json!({"role": "assistant", "content": "Look"})),
                chunk(json!({"content": "ing"})),
                call(
                    json!({"index": 0, "id": "a", "type": "function", "function": {"name": "read", "arguments": ""}}),
                ),
                call(
                    json!({"index": 1, "id": "b", "function": {"name": "ls", "arguments": "{\"p\":"}}),
                ),
                call(json!({"index": 0, "function": {"arguments": "{\"path\":\"a"}})),
                call(json!({"index": 1, "function": {"arguments": "1}"}})),
                call(json!({"index": 0, "function": {"arguments": ".rs\"}"}})),
                finish("tool_calls"),
                json!({"choices": [], "usage": {"prompt_tokens": 1000, "completion_tokens": 20,
                    "total_tokens": 1020, "prompt_tokens_details": {"cached_tokens": 600, "cache_write_tokens": 300}}}),
            ],
        );
        let usage = Usage {
            input_tokens: 100,
            output_tokens: 20,
            cache_read_tokens: 600,
            cache_write_tokens: 300,
        };
        let expected = |id: &str, name: &str, arguments| {
            BackendEvent::ToolCall(ToolCall {
                id: id.into(),
                name: name.into(),
                arguments,
            })
        };
        assert_eq!(
            events,
            [
                BackendEvent::Text("Look".into()),
                BackendEvent::Text("ing".into()),
                BackendEvent::Usage(usage),
                expected("a", "read", json!({"path": "a.rs"})),
                expected("b", "ls", json!({"p": 1})),
                BackendEvent::Usage(usage),
                BackendEvent::Stop(StopReason::ToolUse),
            ]
        );
    }

    #[test]
    fn whole_calls_with_bad_indexes_and_ids_stay_separate() {
        // Same index, different ids.
        let same_index = [
            call(json!({"index": 0, "id": "a", "function": {"name": "read", "arguments": "{}"}})),
            call(json!({"index": 0, "id": "b", "function": {"name": "ls", "arguments": "{}"}})),
            finish("stop"),
        ];
        let found = calls(&run("ollama", "m", &same_index));
        assert_eq!([&found[0].id, &found[1].id], ["a", "b"]);

        // No index and no id, arguments as an object.
        let bare = [
            call(json!({"function": {"name": "read", "arguments": {"path": "x"}}})),
            call(json!({"function": {"name": "ls", "arguments": ""}})),
            finish("stop"),
        ];
        let events = run("lan", "m", &bare);
        let found = calls(&events);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].arguments, json!({"path": "x"}));
        assert_eq!(found[1].arguments, json!({}));
        assert!(!found[0].id.is_empty() && found[0].id != found[1].id);
        assert_eq!(
            events.last(),
            Some(&BackendEvent::Stop(StopReason::ToolUse))
        );
    }

    #[test]
    fn an_id_already_in_the_conversation_is_replaced() {
        let earlier = Message::Assistant {
            text: String::new(),
            calls: vec![ToolCall {
                id: "call_0".into(),
                name: "ls".into(),
                arguments: json!({}),
            }],
            native: None,
        };
        let decoder = Decoder::new("lan", "m", &with_tools(vec![earlier]));
        let events = [
            call(
                json!({"index": 0, "id": "call_0", "function": {"name": "ls", "arguments": "{}"}}),
            ),
            finish("tool_calls"),
        ];
        assert_ne!(calls(&decode(decoder, &events))[0].id, "call_0");
    }

    #[test]
    fn a_call_cut_off_by_the_limit_is_malformed() {
        for partial in ["", "{\"path\": \"a.rs\", \"content\": \"fn"] {
            let events = run(
                "deepseek",
                "deepseek-flash",
                &[
                    call(
                        json!({"index": 0, "id": "a", "function": {"name": "write", "arguments": partial}}),
                    ),
                    finish("length"),
                ],
            );
            assert_eq!(calls(&events)[0].arguments, json!({"_malformed": partial}));
            assert_eq!(
                events.last(),
                Some(&BackendEvent::Stop(StopReason::MaxTokens))
            );
        }
    }

    #[test]
    fn printed_calls_count_only_for_weak_providers() {
        let text = "<tool_call>{\"name\":\"read\",\"arguments\":{\"path\":\"a\"}}</tool_call>";
        let events = [chunk(json!({"content": text})), finish("stop")];
        let local = run("ollama", "qwen3", &events);
        assert_eq!(calls(&local)[0].arguments, json!({"path": "a"}));
        assert_eq!(local.last(), Some(&BackendEvent::Stop(StopReason::ToolUse)));
        let strong = run("openai", "gpt-6-sol", &events);
        assert_eq!(strong[0], BackendEvent::Text(text.into()));
        assert!(calls(&strong).is_empty());
    }

    #[test]
    fn an_answer_needs_an_ending() {
        let request = with_tools(Vec::new());
        let fresh = || Decoder::new("lan", "m", &request);
        use super::super::http::Decoder as _;
        let mut out = Vec::new();
        assert!(!fresh().finish(false, &mut out) && out.is_empty());
        // Some servers send `[DONE]` and no reason.
        assert!(fresh().finish(true, &mut out));
        assert!(fresh().event(&finish("error"), &mut out).is_err());
        assert_eq!(
            run("lan", "m", &[finish("content_filter")]).last(),
            Some(&BackendEvent::Stop(StopReason::Refused))
        );
    }

    #[test]
    fn gemini_thinking_is_counted_as_output() {
        let usage = json!({"choices": [], "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 115}});
        let events = run("gemini", "gemini-4-neon", &[finish("stop"), usage]);
        let BackendEvent::Usage(usage) = events[0] else {
            panic!("{events:?}")
        };
        assert_eq!(usage.output_tokens, 105);
    }

    /// What the engine would store after this answer.
    fn stored(events: &[BackendEvent]) -> Message {
        let native = events.iter().find_map(|event| match event {
            BackendEvent::Native(native) => Some(native.clone()),
            _ => None,
        });
        Message::Assistant {
            text: String::new(),
            calls: calls(events),
            native,
        }
    }

    fn replayed(provider: &str, model: &str, message: &Message) -> Value {
        body(provider, model, &with_tools(vec![message.clone()]), 5)["messages"][1].clone()
    }

    #[test]
    fn provider_state_goes_back_only_where_it_came_from() {
        let read = |extra: Value| {
            let mut fragment =
                json!({"index": 0, "id": "a", "function": {"name": "read", "arguments": "{}"}});
            if !extra.is_null() {
                fragment["extra_content"] = extra;
            }
            call(fragment)
        };
        let deepseek = stored(&run(
            "deepseek",
            "deepseek-flash",
            &[
                chunk(json!({"reasoning_content": "Hm"})),
                chunk(json!({"reasoning_content": "m"})),
                read(Value::Null),
                finish("tool_calls"),
            ],
        ));
        assert_eq!(
            replayed("deepseek", "deepseek-v4-pro", &deepseek)["reasoning_content"],
            "Hmm"
        );

        let signature = json!({"google": {"thought_signature": "c2ln"}});
        let gemini = stored(&run(
            "gemini",
            "gemini-4-neon",
            &[read(signature.clone()), finish("stop")],
        ));
        assert_eq!(
            replayed("gemini", "gemini-4-neon", &gemini)["tool_calls"][0]["extra_content"],
            signature
        );

        let detail = |text: &str, signature: Value| {
            chunk(json!({"reasoning": text, "reasoning_details": [
                {"type": "reasoning.text", "text": text, "signature": signature, "index": 0}]}))
        };
        let claude = "anthropic/claude-opus-5.6";
        let events = run(
            "openrouter",
            claude,
            &[
                detail("Hm", Value::Null),
                detail("m", json!("c2ln")),
                read(Value::Null),
                finish("tool_calls"),
            ],
        );
        assert_eq!(
            events[..2],
            [
                BackendEvent::Thinking("Hm".into()),
                BackendEvent::Thinking("m".into())
            ]
        );
        let openrouter = stored(&events);
        assert_eq!(
            replayed("openrouter", claude, &openrouter)["reasoning_details"],
            json!([{"type": "reasoning.text", "text": "Hmm", "signature": "c2ln", "index": 0}])
        );
        assert!(
            replayed("openrouter", "openai/gpt-6-sol", &openrouter)
                .get("reasoning_details")
                .is_none()
        );

        // A history from elsewhere still satisfies DeepSeek and Gemini.
        assert_eq!(
            replayed("deepseek", "deepseek-flash", &gemini)["reasoning_content"],
            ""
        );
        assert_eq!(
            replayed("gemini", "gemini-4-neon", &deepseek)["tool_calls"][0]["extra_content"]["google"]
                ["thought_signature"],
            "skip_thought_signature_validator"
        );
    }

    #[test]
    fn builds_the_request() {
        let history = vec![
            Message::User { text: "go".into() },
            Message::Assistant {
                text: String::new(),
                calls: vec![ToolCall {
                    id: "t:1".into(),
                    name: "read".into(),
                    arguments: json!({"b": 1, "a": 2}),
                }],
                native: None,
            },
            Message::Tool {
                results: vec![ToolResult {
                    call_id: "t:1".into(),
                    outcome: Outcome::Error,
                    content: "no such file".into(),
                    diff: None,
                    data: Value::Null,
                }],
            },
        ];
        let mut request = with_tools(history);
        let openai = body("openai", "gpt-6-sol", &request, 5);
        assert_eq!(
            openai,
            json!({
                "model": "gpt-6-sol",
                "messages": [
                    {"role": "system", "content": "a\n\nb"},
                    {"role": "user", "content": "go"},
                    {"role": "assistant", "content": "", "tool_calls": [{"id": "t_1", "type": "function",
                        "function": {"name": "read", "arguments": "{\"b\":1,\"a\":2}"}}]},
                    {"role": "tool", "tool_call_id": "t_1", "content": "no such file"},
                ],
                "stream": true,
                "stream_options": {"include_usage": true},
                "max_completion_tokens": 5,
                "tools": [{"type": "function", "function": {"name": "read", "description": "d", "parameters": {}}}],
                "reasoning_effort": "none",
            })
        );
        let nothing = Message::Assistant {
            text: "\n".into(),
            calls: Vec::new(),
            native: None,
        };
        request.messages.push(nothing);
        assert_eq!(
            body("openai", "gpt-6-sol", &request, 5)["messages"],
            openai["messages"]
        );

        let no_tools = Request {
            tools: Vec::new(),
            ..request.clone()
        };
        assert!(
            body("openai", "gpt-6-sol", &no_tools, 5)
                .get("reasoning_effort")
                .is_none()
        );
        assert!(
            body("openai", "gpt-6.2-sol", &request, 5)
                .get("reasoning_effort")
                .is_none()
        );
        for provider in ["ollama", "deepseek", "gemini", "openrouter", "lan"] {
            let body = body(provider, "anthropic/claude-opus-5.6", &request, 5);
            assert_eq!(body["max_tokens"], 5, "{provider}");
            assert_eq!(
                body.get("cache_control").is_some(),
                provider == "openrouter"
            );
        }
    }
}
