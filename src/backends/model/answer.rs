//! Turns the library's stream events into ours, and decides how an answer really ended.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use futures::StreamExt;
use futures::stream;
use opencode_ai::{
    self as ai, AiError, AiErrorReason, AssistantContentPart, FinishReason, ProviderProblem,
    StreamEvent,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::failure::{Failures, lock};
use super::printed::Leaks;
use super::wire::{End, Seen};
use super::{catalog, normalize, providers};
use crate::protocol::{
    BackendEvent, EventStream, Message, Native, Request, StopReason, ToolCall, Usage,
};
use crate::{BackendErrorKind, Error};

/// Why an answer cannot be used although the connection was fine.
type Fault = (BackendErrorKind, String);

/// What only the provider understands, such as signatures and encrypted reasoning.
pub(super) type Extra = BTreeMap<String, Map<String, Value>>;

/// The parts of an answer that its provider wants back unchanged, as the session log keeps them.
#[derive(Serialize, Deserialize)]
pub(super) struct Kept {
    pub(super) model: String,
    pub(super) api: String,
    pub(super) parts: Vec<Part>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Part {
    Text(String, #[serde(default)] Option<Extra>),
    Reasoning(String, #[serde(default)] Option<Extra>),
    /// The id of a call, whose name and arguments are in the message.
    Call(String, #[serde(default)] Option<Extra>),
}

pub(super) struct Answer {
    provider: String,
    model: String,
    api: String,
    /// Finds calls printed as text. Only for models that are not trained to use the real format.
    tagged: Option<Leaks>,
    /// Finds DeepSeek's own markup in the text.
    dsml: Option<Leaks>,
    tools: Vec<String>,
    calls: Vec<Call>,
    /// Ids already in the conversation. Some servers restart at `call_0` every turn.
    used_ids: HashSet<String>,
}

#[derive(Default)]
struct Call {
    /// As the library calls it.
    id: String,
    name: String,
    raw: String,
    /// The arguments, once the library has read them.
    input: Option<Value>,
}

impl Answer {
    pub(super) fn new(provider: &str, model: &str, api: &str, request: &Request) -> Self {
        let known = providers::find(provider).is_some();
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
            api: api.into(),
            tagged: (!known && !request.tools.is_empty()).then(Leaks::tagged),
            dsml: (catalog::family(provider, model) == "deepseek").then(Leaks::dsml),
            tools: request.tools.iter().map(|tool| tool.name.clone()).collect(),
            calls: Vec::new(),
            used_ids,
        }
    }

    fn event(&mut self, event: StreamEvent, out: &mut Vec<BackendEvent>) {
        match event {
            StreamEvent::TextDelta(delta) => {
                match self.tagged.as_mut().map(|leaks| leaks.push(&delta.text)) {
                    Some(text) => self.add_text(&text, out),
                    None => self.add_text(&delta.text, out),
                }
            }
            StreamEvent::ReasoningDelta(delta) if !delta.text.is_empty() => {
                out.push(BackendEvent::Thinking(delta.text));
            }
            StreamEvent::ToolInputStart(start) => self.calls.push(Call {
                id: start.id,
                name: start.name,
                ..Call::default()
            }),
            StreamEvent::ToolInputDelta(delta) => {
                self.open(delta.id, delta.name).raw.push_str(&delta.text);
            }
            StreamEvent::ToolInputError(error) => {
                self.open(error.id, error.name).raw = error.raw;
            }
            StreamEvent::ToolCall(call) => {
                self.open(call.id, call.name).input = Some(call.input);
            }
            _ => {}
        }
    }

    /// The call that an event is about. A server may give several calls one id, so it is the newest that
    /// has no arguments yet. Not every format announces a call first.
    fn open(&mut self, id: String, name: String) -> &mut Call {
        let open = |call: &Call| call.id == id && call.input.is_none();
        let at = self.calls.iter().rposition(open).unwrap_or_else(|| {
            self.calls.push(Call {
                id,
                ..Call::default()
            });
            self.calls.len() - 1
        });
        let call = &mut self.calls[at];
        // The arguments belong to the name that comes with them.
        call.name = name;
        call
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
            .extend(calls.into_iter().map(|(name, arguments)| Call {
                name,
                raw: arguments.to_string(),
                ..Call::default()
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

    fn finish(
        &mut self,
        mut stop: StopReason,
        parts: Vec<AssistantContentPart>,
        usage: Usage,
        out: &mut Vec<BackendEvent>,
    ) -> Result<(), Fault> {
        self.end_text(stop, out)?;
        let mut calls = std::mem::take(&mut self.calls);
        if stop == StopReason::Refused {
            calls.clear();
        } else if stop == StopReason::EndTurn && !calls.is_empty() {
            // Several servers say "stop" even when they called a tool.
            stop = StopReason::ToolUse;
        }
        let mut ids = Vec::new();
        for call in calls {
            let fresh = !self.used_ids.contains(&call.id);
            let id = normalize::call_id(if fresh { &call.id } else { "" });
            self.used_ids.insert(id.clone());
            let arguments = match call.input {
                // Shows the engine that a call was cut off, in a form that cannot run.
                _ if stop == StopReason::MaxTokens => normalize::malformed(&call.raw),
                Some(input @ Value::Object(_)) => input,
                Some(input) if call.raw.is_empty() => normalize::arguments(&input.to_string()),
                _ => normalize::arguments(&call.raw),
            };
            ids.push((call.id, id.clone()));
            out.push(BackendEvent::ToolCall(ToolCall {
                id,
                name: call.name,
                arguments,
            }));
        }
        // An unfinished answer may end in reasoning that was not signed yet.
        if matches!(stop, StopReason::EndTurn | StopReason::ToolUse) {
            out.extend(self.native(parts, ids).map(BackendEvent::Native));
        }
        out.push(BackendEvent::Usage(usage));
        out.push(BackendEvent::Stop(stop));
        Ok(())
    }

    /// `ids` holds the library's name of each call and ours.
    fn native(
        &self,
        parts: Vec<AssistantContentPart>,
        mut ids: Vec<(String, String)>,
    ) -> Option<Native> {
        let mut kept: Vec<Part> = parts
            .into_iter()
            .filter_map(|part| match part {
                AssistantContentPart::Text(text) => Some(Part::Text(text.text, text.native)),
                AssistantContentPart::Reasoning(thought) => {
                    Some(Part::Reasoning(thought.text, thought.native))
                }
                AssistantContentPart::ToolCall(call) => {
                    let at = ids.iter().position(|(theirs, _)| *theirs == call.id)?;
                    Some(Part::Call(ids.remove(at).1, call.native))
                }
                _ => None,
            })
            .collect();
        let worth = kept.iter().any(|part| match part {
            Part::Reasoning(..) => true,
            Part::Text(_, extra) | Part::Call(_, extra) => extra.is_some(),
        });
        if !worth {
            return None;
        }
        // Calls that the library could not read, and we could.
        kept.extend(ids.into_iter().map(|(_, id)| Part::Call(id, None)));
        let kept = Kept {
            model: self.model.clone(),
            api: self.api.clone(),
            parts: kept,
        };
        Some(Native {
            provider: self.provider.clone(),
            value: serde_json::to_value(kept).ok()?,
        })
    }
}

/// How a complete answer ended, or why it cannot be used.
fn ending(finish: &ai::FinishDetails, api: &str) -> Result<StopReason, Fault> {
    let unknown = |reason: &str| {
        let why = format!("the answer ended for an unknown reason ({reason})");
        Err((BackendErrorKind::Malformed, why))
    };
    let gave_up = |reason: &str| {
        let why = format!("the provider gave up on the answer ({reason})");
        Err((BackendErrorKind::Transport, why))
    };
    let raw = finish.raw.as_deref().unwrap_or_default();
    match finish.reason {
        FinishReason::ContentFilter => Ok(StopReason::Refused),
        FinishReason::Length => Ok(StopReason::MaxTokens),
        // Meant for tools that the provider runs, and we ask for none.
        FinishReason::Stop if raw == "pause_turn" => unknown(raw),
        FinishReason::Stop => Ok(StopReason::EndTurn),
        // Here the library names a reason only when the answer was not completed.
        FinishReason::ToolCalls if api == "responses" && !raw.is_empty() => unknown(raw),
        FinishReason::ToolCalls => Ok(StopReason::ToolUse),
        FinishReason::Error => gave_up(raw),
        FinishReason::Unknown => match raw {
            // Some servers send `[DONE]` and no reason.
            "" | "stop_sequence" | "end_turn" | "tool_use" | "eos" | "eos_token" => {
                Ok(StopReason::EndTurn)
            }
            "max_tokens" => Ok(StopReason::MaxTokens),
            "refusal" => Ok(StopReason::Refused),
            // Gemini adds the rule: "content_filter: PROHIBITED_CONTENT".
            _ if raw.starts_with("content_filter") => Ok(StopReason::Refused),
            "aborted" | "insufficient_system_resource" => gave_up(raw),
            // Success has a known name. This may be a call the provider could not read.
            _ => unknown(raw),
        },
    }
}

fn usage(usage: Option<ai::Usage>) -> Usage {
    let usage = usage.unwrap_or_default();
    let count = |value: Option<u64>| value.unwrap_or_default();
    let (read, written) = (
        count(usage.cache_read_input_tokens),
        count(usage.cache_write_input_tokens),
    );
    let input = count(usage.input_tokens);
    Usage {
        input_tokens: usage
            .non_cached_input_tokens
            .unwrap_or(input.saturating_sub(read).saturating_sub(written)),
        // Gemini counts thinking, which it bills as output, only in the total.
        output_tokens: count(usage.output_tokens)
            .max(count(usage.total_tokens).saturating_sub(input)),
        cache_read_tokens: read,
        cache_write_tokens: written,
    }
}

struct Reader {
    /// `None` once the answer ended or failed.
    source: Option<ai::EventStream>,
    seen: Arc<Mutex<Seen>>,
    failures: Arc<Failures>,
    answer: Answer,
    ready: VecDeque<crate::Result<BackendEvent>>,
    thought: bool,
    answered: bool,
}

pub(super) fn events(
    source: ai::EventStream,
    seen: Arc<Mutex<Seen>>,
    failures: Arc<Failures>,
    answer: Answer,
) -> EventStream {
    let reader = Reader {
        source: Some(source),
        seen,
        failures,
        answer,
        ready: VecDeque::new(),
        thought: false,
        answered: false,
    };
    stream::unfold(reader, |mut reader| async move {
        loop {
            if let Some(event) = reader.ready.pop_front() {
                return Some((event, reader));
            }
            let next = reader.source.as_mut()?.next().await;
            reader.accept(next);
        }
    })
    .boxed()
}

/// Refused by the provider's rules. That is an answer, and asking again changes nothing.
pub(super) fn refused(why: String) -> EventStream {
    stream::iter(refusal(why).map(Ok)).boxed()
}

fn refusal(why: String) -> [BackendEvent; 2] {
    [
        BackendEvent::Text(why),
        BackendEvent::Stop(StopReason::Refused),
    ]
}

impl Reader {
    fn accept(&mut self, next: Option<ai::Result<StreamEvent>>) {
        let early = lock(&self.seen).usage.take();
        let mut out: Vec<_> = early.map(BackendEvent::Usage).into_iter().collect();
        let error = match next {
            Some(Ok(StreamEvent::Finish(finish))) => self.finish(finish, &mut out).err(),
            Some(Ok(event)) => {
                self.answer.event(event, &mut out);
                self.deliver(out);
                return;
            }
            Some(Err(error)) => self.failed(Some(&error), &mut out).err(),
            None => self.failed(None, &mut out).err(),
        };
        let empty = self.deliver(out);
        self.ready.extend(error.or(empty).map(Err));
        self.source = None;
    }

    fn finish(
        &mut self,
        finish: ai::FinishEvent,
        out: &mut Vec<BackendEvent>,
    ) -> Result<(), Error> {
        let seen = std::mem::take(&mut *lock(&self.seen));
        if let Some(end) = seen.end {
            return ended(end, out);
        }
        // For these the library also calls it finished when the connection just closed.
        let may_be_cut = matches!(
            self.answer.api.as_str(),
            providers::CHAT | "generate-content"
        );
        if may_be_cut && finish.finish.raw.is_none() && !seen.done {
            return Err(self.cut_off(seen.broken));
        }
        let parts = finish.message.map(|message| message.content);
        let stop = if seen.refused {
            Ok(StopReason::Refused)
        } else {
            ending(&finish.finish, &self.answer.api)
        };
        stop.and_then(|stop| {
            let parts = parts.unwrap_or_default();
            self.answer.finish(stop, parts, usage(finish.usage), out)
        })
        .map_err(|(kind, why)| self.failures.error(kind, &why, None))
    }

    /// The answer has no proper end. `error` is what the library makes of that.
    fn failed(&self, error: Option<&AiError>, out: &mut Vec<BackendEvent>) -> Result<(), Error> {
        let seen = std::mem::take(&mut *lock(&self.seen));
        if let Some(end) = seen.end {
            return ended(end, out);
        }
        let Some(error) = error else {
            return Err(self.cut_off(seen.broken));
        };
        Err(match error.reason() {
            AiErrorReason::ContentFilter => {
                out.extend(refusal(error.message().into()));
                return Ok(());
            }
            AiErrorReason::Network { .. } => self.cut_off(seen.broken),
            // With a body it is about an event that did arrive.
            AiErrorReason::Provider {
                problem: ProviderProblem::IncompleteStream,
                ..
            } if error.body().is_none() => self.cut_off(seen.broken),
            _ => seen.broken.unwrap_or_else(|| self.failures.library(error)),
        })
    }

    fn cut_off(&self, broken: Option<Error>) -> Error {
        broken.unwrap_or_else(|| {
            self.failures
                .cut_off("the answer stopped before it was complete")
        })
    }

    /// Queues events. Returns an error in place of a normal end to an answer that said nothing.
    fn deliver(&mut self, events: Vec<BackendEvent>) -> Option<Error> {
        for event in events {
            match &event {
                BackendEvent::Text(text) => self.answered |= !text.trim().is_empty(),
                BackendEvent::ToolCall(_) => self.answered = true,
                BackendEvent::Thinking(_) => self.thought = true,
                BackendEvent::Stop(StopReason::EndTurn | StopReason::ToolUse) if !self.answered => {
                    let why = if self.thought {
                        "the model reasoned but gave no answer"
                    } else {
                        "the answer was empty"
                    };
                    return Some(self.failures.malformed(why));
                }
                _ => {}
            }
            self.ready.push_back(Ok(event));
        }
        None
    }
}

fn ended(end: End, out: &mut Vec<BackendEvent>) -> Result<(), Error> {
    match end {
        End::Failed(error) => Err(error),
        End::Refused(why) => {
            out.extend(refusal(why));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::ToolSpec;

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
        stop: StopReason,
    ) -> Result<(String, Vec<ToolCall>, StopReason), Fault> {
        finished(spec, text, size, stop, |_, _| {})
    }

    fn finished(
        (provider, model): (&str, &str),
        text: &str,
        size: usize,
        stop: StopReason,
        also: fn(&mut Answer, &mut Vec<BackendEvent>),
    ) -> Result<(String, Vec<ToolCall>, StopReason), Fault> {
        let tools = vec![ToolSpec {
            name: "read".into(),
            description: "d".into(),
            input_schema: json!({}),
        }];
        let request = Request {
            tools,
            ..Request::default()
        };
        let mut answer = Answer::new(provider, model, providers::CHAT, &request);
        let mut out = Vec::new();
        let chars: Vec<char> = text.chars().collect();
        for piece in chars.chunks(size) {
            let delta = ai::TextDeltaEvent {
                id: "0".into(),
                text: piece.iter().collect(),
                native: None,
            };
            answer.event(StreamEvent::TextDelta(delta), &mut out);
        }
        also(&mut answer, &mut out);
        answer.finish(stop, Vec::new(), Usage::default(), &mut out)?;
        let shown = out.iter().filter_map(|event| match event {
            BackendEvent::Text(text) => Some(text.as_str()),
            _ => None,
        });
        let calls = out.iter().filter_map(|event| match event {
            BackendEvent::ToolCall(call) => Some(call.clone()),
            _ => None,
        });
        let Some(BackendEvent::Stop(stop)) = out.last() else {
            panic!("{out:?}")
        };
        Ok((shown.collect(), calls.collect(), *stop))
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
                let (shown, calls, stop) =
                    printed(LOCAL, &text, size, StopReason::EndTurn).unwrap();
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
                let (shown, calls, stop) =
                    printed(LOCAL, &text, size, StopReason::EndTurn).unwrap();
                assert_eq!(shown, text);
                assert!(calls.is_empty(), "{text}");
                assert_eq!(stop, StopReason::EndTurn);
            }
        }
    }

    #[test]
    fn a_call_sent_both_as_text_and_for_real_runs_once() {
        let (_, calls, _) = finished(LOCAL, TAGGED, 5, StopReason::ToolUse, |answer, out| {
            let call = ai::ToolCallEvent {
                id: "a".into(),
                name: "read".into(),
                namespace: None,
                input: json!({}),
                provider_executed: None,
                native: None,
            };
            answer.event(StreamEvent::ToolCall(call), out);
        })
        .unwrap();
        assert_eq!((calls.len(), calls[0].id.as_str()), (1, "a"));
    }

    #[test]
    fn printed_calls_count_only_for_weak_providers() {
        let (shown, calls, stop) =
            printed(("openai", "gpt-6-sol"), TAGGED, 1000, StopReason::EndTurn).unwrap();
        assert_eq!((shown.as_str(), stop), (TAGGED, StopReason::EndTurn));
        assert!(calls.is_empty());
    }

    #[test]
    fn a_broken_printed_call_is_answered_not_lost() {
        let broken = "<tool_call>{\"name\": \"write\", \"arguments\": {\"a\": \"x";
        for (text, reason, want) in [
            (broken, StopReason::EndTurn, StopReason::ToolUse),
            (broken, StopReason::MaxTokens, StopReason::MaxTokens),
            (TAGGED, StopReason::MaxTokens, StopReason::MaxTokens),
        ] {
            let (shown, calls, stop) = printed(LOCAL, text, 5, reason).unwrap();
            assert_eq!((shown.as_str(), stop), ("", want));
            assert!(calls[0].arguments["_malformed"].is_string());
        }
        // The engine says that there is no such tool, and which ones there are.
        let unknown = TAGGED.replace("read", "launch");
        assert_eq!(
            printed(LOCAL, &unknown, 5, StopReason::EndTurn).unwrap().1[0].name,
            "launch"
        );
        assert!(
            printed(LOCAL, TAGGED, 5, StopReason::Refused)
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
                let (shown, calls, stop) =
                    printed(DEEPSEEK, &text, size, StopReason::EndTurn).unwrap();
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
            let error = printed(DEEPSEEK, &text, 5, StopReason::EndTurn).unwrap_err();
            assert_eq!(error.0, BackendErrorKind::Malformed, "{text}");
        }
        let (shown, calls, stop) =
            printed(DEEPSEEK, &whole[..60], 5, StopReason::MaxTokens).unwrap();
        assert_eq!((shown.as_str(), stop), ("", StopReason::MaxTokens));
        assert!(calls[0].arguments["_malformed"].is_string());
        assert!(
            printed(DEEPSEEK, &whole, 5, StopReason::Refused)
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
                let (shown, calls, stop) =
                    printed(DEEPSEEK, &text, size, StopReason::EndTurn).unwrap();
                assert_eq!(shown, text);
                assert!(calls.is_empty());
                assert_eq!(stop, StopReason::EndTurn);
            }
        }
    }
}
