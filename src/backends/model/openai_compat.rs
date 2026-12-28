//! OpenAI Chat Completions, as spoken by OpenAI, Gemini, DeepSeek, OpenRouter, Ollama and
//! self-hosted servers.

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use super::catalog::{self, OLLAMA};
use super::http::Fault;
use super::normalize;
use super::printed::Leaks;
use crate::BackendErrorKind;
use crate::protocol::{
    BackendEvent, Message, Native, Request, StopReason, ToolCall, ToolSpec, Usage,
};

/// OpenAI models that take tools here only with reasoning off. Older ones reject the setting, and
/// gpt-6.1 and later take no tools here at all: they go through [`super::responses`].
const NO_REASONING_WITH_TOOLS: &[&str] =
    &["gpt-5.4", "gpt-5.5", "gpt-5.6", "gpt-6-sol", "gpt-6-luna"];

pub(super) fn body(provider: &str, model: &str, request: &Request, max_tokens: u32) -> Value {
    let mistral = catalog::family(provider, model) == "mistralai";
    let mut messages: Vec<Value> = Vec::new();
    // One block, because many local chat templates accept a single system message.
    let system = request.system.join("\n\n");
    if !system.trim().is_empty() {
        messages.push(json!({"role": "system", "content": system}));
    }
    for message in &request.messages {
        match message {
            Message::User { text } => {
                if mistral && messages.last().is_some_and(|last| last["role"] == "tool") {
                    // Mistral takes no user message straight after a tool result.
                    messages.push(json!({"role": "assistant", "content": "Done."}));
                }
                messages.push(json!({"role": "user", "content": text}));
            }
            // Says nothing, and some providers reject it.
            Message::Assistant { text, calls, .. }
                if calls.is_empty() && text.trim().is_empty() => {}
            Message::Assistant {
                text,
                calls,
                native,
            } => {
                let id = |call: &ToolCall| normalize::wire_id(&call.id, mistral);
                messages.push(assistant(provider, model, text, calls, native.as_ref(), id));
            }
            Message::Tool { results } => messages.extend(results.iter().map(|result| {
                json!({
                    "role": "tool",
                    "tool_call_id": normalize::wire_id(&result.call_id, mistral),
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
    id: impl Fn(&ToolCall) -> String,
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
                    "id": id(call),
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
    let same_model = kept("model").is_some_and(|made_by| made_by == model);
    if provider == "deepseek" {
        // DeepSeek rejects a history with tools whose reasoning was left out.
        message["reasoning_content"] = kept("reasoning_content").cloned().unwrap_or(json!(""));
    } else if same_model && let Some(reasoning) = kept("reasoning_content") {
        // So do DeepSeek and Kimi models on other hosts. A host that sent the field also takes it.
        message["reasoning_content"] = reasoning.clone();
    }
    // Signed by the vendor behind the model, so useless to any other model.
    if provider == "openrouter"
        && same_model
        && let Some(details) = kept("reasoning_details")
    {
        message["reasoning_details"] = details.clone();
    }
    message
}

pub(super) struct Decoder {
    provider: String,
    model: String,
    /// Finds calls printed as text. Only for models that are not trained to use the real format.
    tagged: Option<Leaks>,
    /// Finds DeepSeek's own markup in the text.
    dsml: Option<Leaks>,
    tools: Vec<String>,
    calls: Vec<Partial>,
    /// Ids already in the conversation. Some servers restart at `call_0` every turn.
    used_ids: HashSet<String>,
    reasoning: String,
    /// The reasoning came as `reasoning_content`, which its host may want back.
    reasoning_content: bool,
    reasoning_details: Vec<Value>,
    usage: Usage,
    stop: Option<StopReason>,
    refused: bool,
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
            tagged: (!known && !request.tools.is_empty()).then(Leaks::tagged),
            dsml: (catalog::family(provider, model) == "deepseek").then(Leaks::dsml),
            tools: request.tools.iter().map(|tool| tool.name.clone()).collect(),
            calls: Vec::new(),
            used_ids,
            reasoning: String::new(),
            reasoning_content: false,
            reasoning_details: Vec::new(),
            usage: Usage::default(),
            stop: None,
            refused: false,
        }
    }

    fn add_fragment(&mut self, fragment: &Value) {
        let index = fragment["index"].as_u64();
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let id = text(&fragment["id"]);
        let function = &fragment["function"];
        let name = text(&function["name"]);
        // Some servers number every parallel call 0, or not at all, and some send a new id with every
        // fragment. So a new call is one with a name, and with a new id or no index.
        let existing = self
            .calls
            .iter()
            .rposition(|call| call.index == index)
            .filter(|&at| {
                let same_id =
                    id.is_empty() || self.calls[at].id.is_empty() || self.calls[at].id == id;
                name.is_empty() || (same_id && index.is_some())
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

    fn add_text(&mut self, text: &str, out: &mut Vec<BackendEvent>) {
        let text = match &mut self.dsml {
            Some(leaks) => leaks.push(text),
            None => text.to_owned(),
        };
        if !text.is_empty() {
            out.push(BackendEvent::Text(text));
        }
    }

    fn add_printed(&mut self, calls: Vec<(String, Value)>) {
        self.calls
            .extend(calls.into_iter().map(|(name, arguments)| Partial {
                name,
                arguments: arguments.to_string(),
                ..Partial::default()
            }));
    }

    /// Deals with the text the two [`Leaks`] held back, now that the answer is complete.
    fn end_text(&mut self, stop: StopReason, out: &mut Vec<BackendEvent>) -> Result<(), Fault> {
        if let Some(leaks) = self.tagged.take() {
            // Next to real calls, the text only repeats them.
            let calls = leaks.tagged_calls().filter(|_| self.calls.is_empty());
            let (text, calls) = calls.unwrap_or((leaks.rest(), Vec::new()));
            self.add_text(text, out);
            self.add_printed(calls);
        }
        let Some(leaks) = self.dsml.take() else {
            return Ok(());
        };
        let rest = leaks.rest().to_owned();
        if !leaks.found {
            out.extend((!rest.is_empty()).then_some(BackendEvent::Text(rest)));
            return Ok(());
        }
        let calls = match stop {
            StopReason::Refused => return Ok(()),
            StopReason::MaxTokens => vec![("unknown".into(), json!(rest))],
            // With real calls as well, there is no telling which are meant.
            _ => leaks
                .dsml_calls(&self.tools)
                .filter(|_| self.calls.is_empty())
                .ok_or_else(|| {
                    let why = "the model printed tool-call markup instead of calling a tool";
                    (BackendErrorKind::Malformed, why.to_owned())
                })?,
        };
        self.add_printed(calls);
        Ok(())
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
        self.reasoning_content |= delta["reasoning_content"].is_string();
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
        // OpenAI's place, DeepSeek's, and the one Moonshot and Z.AI use.
        let read = count(&details["cached_tokens"])
            .max(count(&usage["prompt_cache_hit_tokens"]))
            .max(count(&usage["cached_tokens"]));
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
        if self.reasoning_content && !self.reasoning.is_empty() {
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
            // Each encrypted entry is whole: two joined ones cannot be decrypted.
            piece["type"] != "reasoning.encrypted"
                && last.get("type") == fields.get("type")
                && last.get("index") == fields.get("index")
        });
    let Some(last) = last else {
        details.push(piece.clone());
        return;
    };
    for (key, value) in fields {
        match (last.get_mut(key), value) {
            (_, Value::Null) => {}
            (Some(Value::String(whole)), Value::String(part))
                if matches!(key.as_str(), "text" | "summary") =>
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
    fn event(&mut self, event: &Value, out: &mut Vec<BackendEvent>) -> Result<bool, Fault> {
        let choice = &event["choices"][0];
        // Moonshot reports usage inside the choice.
        for usage in [&event["usage"], &choice["usage"]] {
            if usage.is_object() {
                self.read_usage(usage);
                out.push(BackendEvent::Usage(self.usage));
            }
        }
        let delta = &choice["delta"];
        self.add_reasoning(delta, out);
        if let Some(text) = delta["content"].as_str().filter(|text| !text.is_empty()) {
            match self.tagged.as_mut().map(|leaks| leaks.push(text)) {
                Some(text) => self.add_text(&text, out),
                None => self.add_text(text, out),
            }
        }
        if let Some(text) = delta["refusal"].as_str().filter(|text| !text.is_empty()) {
            self.refused = true;
            out.push(BackendEvent::Text(text.into()));
        }
        for fragment in delta["tool_calls"].as_array().into_iter().flatten() {
            self.add_fragment(fragment);
        }
        self.stop = match choice["finish_reason"].as_str().unwrap_or_default() {
            "" => self.stop,
            "stop" | "tool_calls" | "function_call" | "stop_sequence" | "end_turn" | "tool_use"
            | "eos" | "eos_token" => Some(StopReason::EndTurn),
            "length" | "max_tokens" | "model_context_window_exceeded" => {
                Some(StopReason::MaxTokens)
            }
            "sensitive" | "refusal" => Some(StopReason::Refused),
            // Gemini adds the rule: "content_filter: PROHIBITED_CONTENT".
            reason if reason.starts_with("content_filter") => Some(StopReason::Refused),
            reason @ ("error" | "aborted" | "insufficient_system_resource" | "network_error") => {
                let why = format!("the provider gave up on the answer ({reason})");
                return Err((BackendErrorKind::Transport, why));
            }
            // Success has a known name. This may be a call the provider could not read.
            reason => {
                let why = format!("the answer ended for an unknown reason ({reason})");
                return Err((BackendErrorKind::Malformed, why));
            }
        };
        Ok(false)
    }

    fn finish(&mut self, done: bool, out: &mut Vec<BackendEvent>) -> Result<bool, Fault> {
        if self.stop.is_none() && !done {
            return Ok(false);
        }
        let mut stop = self.stop.unwrap_or(StopReason::EndTurn);
        if self.refused {
            stop = StopReason::Refused;
        }
        self.end_text(stop, out)?;
        let mut calls = std::mem::take(&mut self.calls);
        if stop == StopReason::Refused {
            calls.clear();
        } else if stop == StopReason::EndTurn && !calls.is_empty() {
            // Several servers say "stop" even when they called a tool.
            stop = StopReason::ToolUse;
        }
        let mut extra = Map::new();
        for call in calls {
            let fresh = !self.used_ids.contains(&call.id);
            let id = normalize::call_id(if fresh { &call.id } else { "" });
            self.used_ids.insert(id.clone());
            if let Some(content) = call.extra {
                extra.insert(id.clone(), content);
            }
            let arguments = if stop == StopReason::MaxTokens {
                // Shows the engine that a call was cut off, in a form that cannot run.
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
        Ok(true)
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
    fn a_new_id_on_every_fragment_does_not_split_a_call() {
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
        let found = calls(&run("lan", "m", &events));
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(
            (found[0].id.as_str(), found[0].name.as_str()),
            ("r1", "read")
        );
        assert_eq!(found[0].arguments, json!({"path": "a"}));
        assert_eq!(found[1].name, "ls");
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
    fn no_call_survives_an_answer_that_was_cut_off_or_filtered() {
        let whole = |index: u64| {
            call(json!({"index": index, "id": format!("c{index}"),
                "function": {"name": "write", "arguments": "{\"path\": \"a.rs\"}"}}))
        };
        let cut = run("lan", "m", &[whole(0), whole(1), finish("length")]);
        assert_eq!(cut.last(), Some(&BackendEvent::Stop(StopReason::MaxTokens)));
        for call in calls(&cut) {
            assert!(call.arguments["_malformed"].is_string(), "{call:?}");
        }
        let refused = run("lan", "m", &[whole(0), finish("content_filter")]);
        assert!(calls(&refused).is_empty());
    }

    #[test]
    fn usage_is_found_where_each_provider_puts_it() {
        let moonshot = json!({"choices": [{"delta": {}, "finish_reason": "stop",
            "usage": {"prompt_tokens": 100, "completion_tokens": 5, "cached_tokens": 60}}]});
        let events = run("lan", "m", &[moonshot]);
        let BackendEvent::Usage(usage) = events[0] else {
            panic!("{events:?}")
        };
        assert_eq!(
            (
                usage.input_tokens,
                usage.cache_read_tokens,
                usage.output_tokens
            ),
            (40, 60, 5)
        );
    }

    #[test]
    fn call_ids_fit_every_provider() {
        let long = |tail: &str| format!("call_{}{tail}", "x".repeat(60));
        let (first, second) = (long("1"), long("2"));
        let result = |id: &str| ToolResult {
            call_id: id.into(),
            outcome: Outcome::Success,
            content: "ok".into(),
            diff: None,
            data: Value::Null,
        };
        let call = |id: &str| ToolCall {
            id: id.into(),
            name: "read".into(),
            arguments: json!({}),
        };
        let history = vec![
            Message::Assistant {
                text: String::new(),
                calls: vec![call(&first), call(&second)],
                native: None,
            },
            Message::Tool {
                results: vec![result(&first), result(&second)],
            },
            Message::User {
                text: "go on".into(),
            },
        ];
        let sent = |provider: &str, model: &str| {
            let body = body(provider, model, &with_tools(history.clone()), 5);
            let messages = body["messages"].as_array().unwrap().clone();
            let id = |at: usize| {
                messages[1]["tool_calls"][at]["id"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            };
            assert_eq!(messages[2]["tool_call_id"], id(0));
            assert_eq!(messages[3]["tool_call_id"], id(1));
            assert_ne!(id(0), id(1));
            (id(0), messages)
        };
        let (id, messages) = sent("openai", "gpt-6-sol");
        assert!(id.len() <= 40, "{id}");
        assert_eq!(messages[4]["role"], "user");
        for (provider, model) in [("mistral", "ministral-8b"), ("lan", "codestral-latest")] {
            let (id, messages) = sent(provider, model);
            assert_eq!(id.len(), 9);
            assert!(id.chars().all(|c| c.is_ascii_alphanumeric()), "{id}");
            // Mistral takes no user message straight after a tool result.
            assert_eq!(messages[4]["role"], "assistant");
            assert_eq!(messages[5]["role"], "user");
        }
    }

    #[test]
    fn reasoning_goes_back_to_any_host_that_sent_it() {
        let answer = |model: &str| {
            let read =
                json!({"index": 0, "id": "a", "function": {"name": "read", "arguments": "{}"}});
            let events = [
                chunk(json!({"reasoning_content": "Hmm"})),
                call(read),
                finish("tool_calls"),
            ];
            stored(&run("lan", model, &events))
        };
        let kimi = answer("kimi-k3");
        assert_eq!(
            replayed("lan", "kimi-k3", &kimi)["reasoning_content"],
            "Hmm"
        );
        for (provider, model) in [("lan", "other"), ("groq", "kimi-k3")] {
            let wire = replayed(provider, model, &kimi);
            assert!(
                wire.get("reasoning_content").is_none(),
                "{provider}/{model}"
            );
        }
    }

    #[test]
    fn encrypted_reasoning_is_never_joined() {
        let secret = |data: &str| {
            let detail = json!({"type": "reasoning.encrypted", "data": data, "index": 0});
            chunk(json!({"reasoning_details": [detail]}))
        };
        let model = "openai/gpt-6-sol";
        let read =
            call(json!({"index": 0, "id": "a", "function": {"name": "read", "arguments": "{}"}}));
        let events = run(
            "openrouter",
            model,
            &[secret("AA=="), secret("BB=="), read, finish("stop")],
        );
        let wire = replayed("openrouter", model, &stored(&events));
        assert_eq!(wire["reasoning_details"].as_array().unwrap().len(), 2);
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

    /// One `read` call as DeepSeek's templates write it, with the bars and wrapper of each version.
    fn markup(bar: &str, gap: &str, wrapper: &str, name: &str) -> String {
        let tag = format!("{bar}DSML{bar}{gap}");
        format!(
            "<{tag}{wrapper}>\n<{tag}invoke name=\"{name}\">\n\
             <{tag}parameter name=\"path\" string=\"true\">a < b.rs\n</{tag}parameter>\n\
             <{tag}parameter name=\"limit\" string=\"false\">3</{tag}parameter>\n\
             </{tag}invoke>\n</{tag}{wrapper}>"
        )
    }

    /// The answer as text, its calls, and how it ended.
    fn printed(
        spec: (&str, &str),
        text: &str,
        size: usize,
        reason: &str,
    ) -> Result<(String, Vec<ToolCall>, StopReason), Fault> {
        use super::super::http::Decoder as _;
        let mut decoder = Decoder::new(spec.0, spec.1, &with_tools(Vec::new()));
        let mut out = Vec::new();
        let chars: Vec<char> = text.chars().collect();
        for piece in chars.chunks(size) {
            let piece: String = piece.iter().collect();
            decoder.event(&chunk(json!({"content": piece})), &mut out)?;
        }
        decoder.event(&finish(reason), &mut out)?;
        assert!(decoder.finish(false, &mut out)?);
        let shown = out.iter().filter_map(|event| match event {
            BackendEvent::Text(text) => Some(text.as_str()),
            _ => None,
        });
        let Some(BackendEvent::Stop(stop)) = out.last() else {
            panic!("{out:?}")
        };
        Ok((shown.collect(), calls(&out), *stop))
    }

    const DEEPSEEK: (&str, &str) = ("deepseek", "deepseek-flash");
    const LOCAL: (&str, &str) = ("ollama", "qwen3:8b");
    /// As the chat templates of Qwen and Hermes models write a call.
    const TAGGED: &str =
        "<tool_call>\n{\"name\": \"read\", \"arguments\": {\"path\": \"é.rs\"}}\n</tool_call>";

    #[test]
    fn calls_that_local_models_print_are_carried_out() {
        let path = |path: &str| json!({"path": path});
        let two = format!("{TAGGED}\n{}", TAGGED.replace("é", "b"));
        for (before, text, want) in [
            ("", TAGGED.to_owned(), vec![path("é.rs")]),
            ("\n", format!("{TAGGED}\n"), vec![path("é.rs")]),
            ("Let me <b>look</b>.\n\n", TAGGED.into(), vec![path("é.rs")]),
            ("", two.clone(), vec![path("é.rs"), path("b.rs")]),
            (
                "<think>\nIt wants `<tool_call>`.\n</think>\n\n",
                two,
                vec![path("é.rs"), path("b.rs")],
            ),
            (
                "Like this:\n```\nlet a;\n```\n",
                TAGGED.into(),
                vec![path("é.rs")],
            ),
            // Earlier ones, with more text after them, were not the end of the answer.
            (
                &format!("Not this:\n{TAGGED}\nBut this:\n"),
                TAGGED.replace("é", "b"),
                vec![path("b.rs")],
            ),
            // The closing tag is often missing, and Hermes puts the name last.
            (
                "",
                "<tool_call>\n{\"arguments\": {\"path\": \"a\"}, \"name\": \"read\"}".into(),
                vec![path("a")],
            ),
            (
                "",
                "<tool_call>{\"name\":\"read\",\"parameters\":\"{}\",}</tool_call>".into(),
                vec![json!({})],
            ),
        ] {
            let text = format!("{before}{text}");
            for size in 1..text.chars().count() {
                let (shown, calls, stop) = printed(LOCAL, &text, size, "stop").unwrap();
                assert_eq!(shown, before, "chunks of {size}");
                let found: Vec<_> = calls.into_iter().map(|call| call.arguments).collect();
                assert_eq!(found, want, "{text}");
                assert_eq!(stop, StopReason::ToolUse);
            }
        }
    }

    #[test]
    fn a_call_that_is_only_quoted_is_text() {
        let quote: String = TAGGED.lines().map(|line| format!("> {line}\n")).collect();
        let indented: String = TAGGED.lines().map(|line| format!("    {line}\n")).collect();
        for text in [
            format!("The notes hold this, which I did not run:\n```\n{TAGGED}\n```\n"),
            format!("The notes hold this:\n~~~xml\n{TAGGED}"),
            quote,
            indented,
            format!("The notes say \"{TAGGED}\"."),
            format!("The notes say `{TAGGED}`"),
            format!("The notes say {TAGGED}"),
            format!("The notes say:\n{TAGGED}\nI did not run it."),
            "the <tool_call>tag</tool_call> syntax, and <tool".into(),
            "<tool_call>".into(),
        ] {
            for size in [1, 4, 1000] {
                let (shown, calls, stop) = printed(LOCAL, &text, size, "stop").unwrap();
                assert_eq!(shown, text);
                assert!(calls.is_empty(), "{text}");
                assert_eq!(stop, StopReason::EndTurn);
            }
        }
    }

    #[test]
    fn a_call_sent_both_as_text_and_for_real_runs_once() {
        let real = json!({"index": 0, "id": "a", "function": {"name": "read", "arguments": "{}"}});
        let events = [
            chunk(json!({"content": TAGGED})),
            call(real),
            finish("tool_calls"),
        ];
        let events = run("lan", "m", &events);
        let found = calls(&events);
        assert_eq!((found.len(), &found[0].id), (1, &"a".into()));
    }

    #[test]
    fn a_broken_printed_call_is_answered_not_lost() {
        let broken = "<tool_call>{\"name\": \"write\", \"arguments\": {\"a\": \"x";
        for (text, reason, want) in [
            (broken, "stop", StopReason::ToolUse),
            (broken, "length", StopReason::MaxTokens),
            (TAGGED, "length", StopReason::MaxTokens),
        ] {
            let (shown, calls, stop) = printed(LOCAL, text, 5, reason).unwrap();
            assert_eq!((shown.as_str(), stop), ("", want));
            assert!(calls[0].arguments["_malformed"].is_string());
        }
        // The engine says that there is no such tool, and which ones there are.
        let unknown = TAGGED.replace("read", "launch");
        assert_eq!(
            printed(LOCAL, &unknown, 5, "stop").unwrap().1[0].name,
            "launch"
        );
        assert!(
            printed(LOCAL, TAGGED, 5, "content_filter")
                .unwrap()
                .1
                .is_empty()
        );
    }

    #[test]
    fn printed_deepseek_markup_becomes_calls() {
        for markup in [
            markup("｜", "", "function_calls", "read"),
            markup("｜", "", "tool_calls", "read"),
            markup("｜", " ", "calls", "functions::read"),
            markup("||", "", "tool_calls", "read"),
        ] {
            for size in 1..9 {
                let text = format!("Use `<x>`:\n```\nlet a;\n```\n\n{markup}\n");
                let (shown, calls, stop) = printed(DEEPSEEK, &text, size, "stop").unwrap();
                assert_eq!(shown, "Use `<x>`:\n```\nlet a;\n```\n\n", "{size}");
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].name, "read");
                assert_eq!(
                    calls[0].arguments,
                    json!({"path": "a < b.rs\n", "limit": 3})
                );
                assert_eq!(stop, StopReason::ToolUse);
            }
        }
    }

    #[test]
    fn unclear_deepseek_markup_is_malformed_not_an_answer() {
        let whole = markup("｜", "", "tool_calls", "read");
        for text in [
            whole[..whole.len() - 30].to_owned(),
            markup("｜", "", "tool_calls", "launch"),
            format!("{whole}\nThe file says hello."),
            format!("It prints {whole}"),
            whole.replace(">3<", ">three<"),
            "<｜tool▁calls▁begin｜><｜tool▁call▁begin｜>read<｜tool▁sep｜>{}".into(),
        ] {
            let error = printed(DEEPSEEK, &text, 5, "stop").unwrap_err();
            assert_eq!(error.0, BackendErrorKind::Malformed, "{text}");
        }
        let (shown, calls, stop) = printed(DEEPSEEK, &whole[..60], 5, "length").unwrap();
        assert_eq!((shown.as_str(), stop), ("", StopReason::MaxTokens));
        assert!(calls[0].arguments["_malformed"].is_string());
        assert!(
            printed(DEEPSEEK, &whole, 5, "content_filter")
                .unwrap()
                .1
                .is_empty()
        );
    }

    #[test]
    fn quoted_deepseek_markup_is_only_text() {
        let whole = markup("｜", "", "tool_calls", "read");
        let quote: String = whole.lines().map(|line| format!("> {line}\n")).collect();
        let indented: String = whole.lines().map(|line| format!("    {line}\n")).collect();
        for text in [
            format!("The log:\n```xml\n{whole}\n```\nThat is a leak."),
            format!("````md\n```\nx\n```\n{whole}"),
            quote,
            indented,
            "It starts with `<｜DSML｜tool_calls>`, or ``<｜DSML｜calls>``.".into(),
            "The marker is \"<｜DSML｜tool_calls>\".".into(),
            "a <| b, c </ d <｜".into(),
        ] {
            for size in [1, 4, 1000] {
                let (shown, calls, stop) = printed(DEEPSEEK, &text, size, "stop").unwrap();
                assert_eq!(shown, text);
                assert!(calls.is_empty());
                assert_eq!(stop, StopReason::EndTurn);
            }
        }
    }

    #[test]
    fn an_answer_needs_an_ending() {
        let request = with_tools(Vec::new());
        let fresh = || Decoder::new("lan", "m", &request);
        use super::super::http::Decoder as _;
        let mut out = Vec::new();
        assert!(!fresh().finish(false, &mut out).unwrap() && out.is_empty());
        // Some servers send `[DONE]` and no reason.
        assert!(fresh().finish(true, &mut out).unwrap());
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
