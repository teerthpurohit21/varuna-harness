//! What happens to each event of an answer before `opencode-ai` reads it.
//!
//! The library reads correct streams well. Here errors keep their own words, dead connections are
//! noticed, and the tool calls of careless servers are put in order.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use futures::StreamExt;
use futures::stream::{self, BoxStream, Stream};
use opencode_ai::TransportError;
use reqwest::Response;
use serde_json::{Value, json};
use tokio::time::{Instant, timeout_at};

use super::failure::{Detail, Failures, lock};
use super::http::Limits;
use super::normalize;
use super::sse::Sse;
use crate::protocol::Usage;
use crate::{Error, Result};

/// What the transport learned and the library would lose, for the reader of its answer.
#[derive(Default)]
pub(super) struct Seen {
    /// Ended the answer, whatever the library makes of it.
    pub(super) end: Option<End>,
    /// The connection broke, which no longer matters after a complete answer.
    pub(super) broken: Option<Error>,
    /// The server said `[DONE]`.
    pub(super) done: bool,
    /// The model declined in a field made for that.
    pub(super) refused: bool,
    /// Sent when the answer began. The library reports usage only at the end.
    pub(super) usage: Option<Usage>,
    /// Gemini wants a second request for the rest of its answer.
    pub(super) more: bool,
}

pub(super) enum End {
    Failed(Error),
    Refused(String),
}

/// As [`Failures`] judges an error of the provider: `Ok` is a refusal.
impl From<Result<String>> for End {
    fn from(verdict: Result<String>) -> Self {
        verdict.map_or_else(Self::Failed, Self::Refused)
    }
}

/// A type of the library, which has no name for it in public.
type Body<T> = Pin<Box<dyn Stream<Item = std::result::Result<T, TransportError>> + Send>>;

struct Wire {
    /// `None` once the answer ended or failed.
    body: Option<BoxStream<'static, reqwest::Result<Vec<u8>>>>,
    sse: Sse,
    calls: Vec<Call>,
    ready: VecDeque<String>,
    /// An event arrived, and not only headers or keep-alive bytes.
    begun: bool,
    failures: Arc<Failures>,
    seen: Arc<Mutex<Seen>>,
}

pub(super) fn body<T: From<Vec<u8>> + Send + 'static>(
    response: Response,
    limits: Limits,
    deadline: Instant,
    failures: Arc<Failures>,
    seen: Arc<Mutex<Seen>>,
) -> Body<T> {
    let body = response
        .bytes_stream()
        .map(|chunk| chunk.map(|bytes| bytes.to_vec()))
        .boxed();
    let wire = Wire {
        body: Some(body),
        sse: Sse::default(),
        calls: Vec::new(),
        ready: VecDeque::new(),
        begun: false,
        failures,
        seen,
    };
    stream::unfold(wire, move |mut wire| async move {
        loop {
            if let Some(event) = wire.ready.pop_front() {
                return Some((Ok(event.into_bytes().into()), wire));
            }
            let silence = if wire.begun {
                limits.stall
            } else {
                limits.first
            };
            let until = deadline.min(Instant::now() + silence);
            match timeout_at(until, wire.body.as_mut()?.next()).await {
                Ok(chunk) => wire.accept(chunk),
                Err(_) => {
                    let (what, limit) = if until == deadline {
                        ("the answer was not finished in", limits.whole)
                    } else {
                        ("sent nothing for", silence)
                    };
                    let error = wire.failures.late(what, limit);
                    wire.end(End::Failed(error));
                }
            }
        }
    })
    .boxed()
}

impl Wire {
    fn accept(&mut self, chunk: Option<reqwest::Result<Vec<u8>>>) {
        let events = match chunk {
            Some(Ok(bytes)) => self.sse.push(&bytes).ok_or_else(|| {
                let why = "sent an event too large to be an answer";
                End::Failed(self.failures.malformed(why))
            }),
            Some(Err(error)) => {
                lock(&self.seen).broken = Some(self.failures.transport(error));
                self.body = None;
                return;
            }
            None => {
                self.body = None;
                Ok(self.sse.finish())
            }
        };
        match events {
            Ok(events) => {
                for data in events {
                    if self.event(&data) {
                        self.body = None;
                        return;
                    }
                }
            }
            Err(end) => self.end(end),
        }
    }

    fn end(&mut self, end: End) {
        lock(&self.seen).end = Some(end);
        self.body = None;
    }

    /// Returns true when nothing after this event matters.
    fn event(&mut self, data: &str) -> bool {
        if data.trim() == "[DONE]" {
            lock(&self.seen).done = true;
            self.ready.push_back("data: [DONE]\n\n".into());
            return true;
        }
        if data.trim().is_empty() {
            return false;
        }
        let Ok(mut event) = serde_json::from_str::<Value>(data) else {
            let error = self.failures.malformed("sent an event that is not JSON");
            self.end(End::Failed(error));
            return true;
        };
        self.begun = true;
        if let Some(detail) = Detail::parse(&event) {
            self.end(self.failures.event(&detail).into());
            return true;
        }
        let name = event["type"].as_str().or(event["event_type"].as_str());
        let name = name.unwrap_or_default().to_owned();
        match name.as_str() {
            "message_start" => {
                lock(&self.seen).usage = Some(claude_usage(&event["message"]["usage"]));
            }
            "response.refusal.delta" => lock(&self.seen).refused = true,
            _ => {}
        }
        let interaction = &event["interaction"]["status"];
        if interaction == "requires_continuation"
            || event["candidates"][0]["finishReason"] == "CONTINUATION"
        {
            lock(&self.seen).more = true;
        }
        if event["choices"][0].is_object() {
            self.repair(&mut event);
        }
        self.ready
            .push_back(format!("event: {name}\ndata: {event}\n\n"));
        // Some servers keep the connection open after these.
        matches!(
            name.as_str(),
            "message_stop"
                | "response.completed"
                | "response.incomplete"
                | "response.failed"
                | "interaction.completed"
        )
    }

    /// Puts an event of Chat Completions into the form that every server should send.
    fn repair(&mut self, event: &mut Value) {
        // Moonshot reports usage inside the choice.
        if let Some(usage) = event
            .pointer("/choices/0/usage")
            .filter(|usage| usage.is_object())
        {
            event["usage"] = usage.clone();
        }
        let fragments = event.pointer_mut("/choices/0/delta/tool_calls");
        for fragment in fragments
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            place(&mut self.calls, fragment);
        }
    }
}

/// A tool call that is still arriving, as its server identifies it.
struct Call {
    index: Option<u64>,
    id: String,
    /// The id that the library sees.
    ours: String,
    named: bool,
}

/// Gives each call one index, and an id and a name that are sent once.
fn place(calls: &mut Vec<Call>, fragment: &mut Value) {
    let index = fragment["index"].as_u64();
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let id = text(&fragment["id"]);
    let name = text(&fragment["function"]["name"]);
    // Some servers number every parallel call 0, or not at all, and some send a new id with every
    // fragment. So a new call is one with a name, and with a new id or no index.
    let existing = calls
        .iter()
        .rposition(|call| call.index == index)
        .filter(|&at| {
            let same_id = id.is_empty() || calls[at].id.is_empty() || calls[at].id == id;
            name.is_empty() || (same_id && index.is_some())
        });
    let at = existing.unwrap_or_else(|| {
        let taken = calls.iter().any(|call| call.ours == id);
        calls.push(Call {
            index,
            ours: normalize::call_id(if taken { "" } else { &id }),
            id: String::new(),
            named: false,
        });
        calls.len() - 1
    });
    let call = &mut calls[at];
    if call.id.is_empty() {
        call.id = id;
    }
    let arguments = match &fragment["function"]["arguments"] {
        Value::String(part) => part.clone(),
        Value::Null => String::new(),
        whole => whole.to_string(),
    };
    let mut function = json!({ "arguments": arguments });
    if !name.is_empty() && !std::mem::replace(&mut call.named, true) {
        function["name"] = json!(name);
    }
    let mut placed = json!({"index": at, "type": "function", "function": function});
    if existing.is_none() {
        placed["id"] = json!(call.ours);
    }
    // Gemini's thought signature.
    if !fragment["extra_content"].is_null() {
        placed["extra_content"] = fragment["extra_content"].take();
    }
    *fragment = placed;
}

fn claude_usage(usage: &Value) -> Usage {
    let count = |key: &str| usage[key].as_u64().unwrap_or_default();
    Usage {
        input_tokens: count("input_tokens"),
        output_tokens: count("output_tokens"),
        cache_read_tokens: count("cache_read_input_tokens"),
        cache_write_tokens: count("cache_creation_input_tokens"),
    }
}
