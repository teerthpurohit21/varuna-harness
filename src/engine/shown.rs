//! What a chat showed, from the events that were saved of it. For whoever opens it again: nothing here is
//! asked, run or decided anew.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::own;
use super::reports::REPORT;
use super::undo::typed;
use super::{TurnOutcome, attachments};
use crate::protocol::{Attachment, LiveEvent, ToolResult};
use crate::session::Event;
use crate::verify::Evidence;

pub struct Moment {
    pub at: DateTime<Utc>,
    /// The number of the saved event.
    pub sequence: u64,
    pub what: Shown,
}

pub enum Shown {
    /// What the user wrote to begin a turn, and what came with it.
    Asked(String, Vec<Attachment>),
    /// A question about this step got its answer. Only now did it begin, or it never did.
    Answered {
        agent: Option<String>,
        call_id: String,
    },
    Live(LiveEvent),
    /// How a turn ended. After an error there is only that.
    Ended(Option<TurnOutcome>),
}

/// An event that this version cannot read is left out. A step that its turn has left without an end was
/// stopped with it.
pub fn shown(events: &[&Event]) -> Vec<Moment> {
    let asked = asked_by_a_model(events);
    let mut moments = Vec::new();
    let mut open = Vec::new();
    for event in events {
        let mut add = |what| {
            moments.push(Moment {
                at: event.recorded_at,
                sequence: event.sequence,
                what,
            });
        };
        for what in read(event, &asked) {
            match &what {
                Shown::Live(event) => follow(&mut open, None, event),
                Shown::Asked(..) | Shown::Ended(_) => stopped(&mut open).for_each(&mut add),
                Shown::Answered { .. } => {}
            }
            add(what);
        }
    }
    if let Some(last) = events.last() {
        moments.extend(stopped(&mut open).map(|what| Moment {
            at: last.recorded_at,
            sequence: last.sequence,
            what,
        }));
    }
    moments
}

/// A step that still runs: of whom, and its number there.
type Open = (Option<String>, String);

fn follow(open: &mut Vec<Open>, who: Option<&str>, event: &LiveEvent) {
    let step = |id: &str| (who.map(String::from), id.to_owned());
    match event {
        LiveEvent::Agent { agent, event } => follow(open, Some(agent), event),
        LiveEvent::ToolStart { call } => open.push(step(&call.id)),
        LiveEvent::ToolEnd { result } => {
            let step = step(&result.call_id);
            if let Some(at) = open.iter().rposition(|open| *open == step) {
                open.remove(at);
            }
        }
        _ => {}
    }
}

fn stopped(open: &mut Vec<Open>) -> impl Iterator<Item = Shown> {
    open.drain(..).map(|(who, call_id)| {
        let result = ToolResult::unfinished(call_id);
        let end = LiveEvent::ToolEnd { result };
        Shown::Live(match who {
            Some(agent) => LiveEvent::Agent {
                agent,
                event: Box::new(end),
            },
            None => end,
        })
    })
}

/// The calls that a model of ours made. The others in the ledger are Varuna's own words for handing work
/// to an agent, whose steps are there as well.
fn asked_by_a_model(events: &[&Event]) -> HashSet<String> {
    let said = events.iter().filter(|e| e.kind == "assistant_message");
    let calls = said.filter_map(|e| e.payload["calls"].as_array()).flatten();
    let ids = calls.filter_map(|call| call["id"].as_str());
    ids.map(String::from).collect()
}

fn read(event: &Event, asked: &HashSet<String>) -> Vec<Shown> {
    let payload = &event.payload;
    let get = |key: &str| payload[key].as_str().map(String::from);
    let is_asked = |id: &str| payload[id].as_str().is_some_and(|id| asked.contains(id));
    let live = |event: Option<LiveEvent>| event.map(Shown::Live).into_iter().collect();
    let words = |text: Option<String>| {
        let text = text.filter(|text| !text.trim().is_empty());
        live(text.map(|text| LiveEvent::Text { text }))
    };
    match event.kind.as_str() {
        "user_message" => {
            let text = typed(event).filter(|text| !text.is_empty());
            let files = attachments(payload);
            match (payload["source"].as_str(), text) {
                (Some("user"), Some(text)) if payload["mid_turn"] == true => {
                    let events = event.sequence.saturating_sub(1);
                    live(Some(LiveEvent::Message {
                        text,
                        events,
                        files,
                    }))
                }
                (Some("user"), Some(text)) => vec![Shown::Asked(text, files)],
                (Some("background"), _) => {
                    let shown = get("shown");
                    live(shown.map(|text| LiveEvent::Notice { text }))
                }
                (Some(own::OWN), _) => {
                    let steps = own::shown(payload).into_iter().flatten();
                    steps.map(Shown::Live).collect()
                }
                _ => Vec::new(),
            }
        }
        "assistant_message" => words(get("shown").or_else(|| get("text"))),
        // They were on screen too, although no model is told of them again.
        "partial_reply" | "refused" => words(get("text")),
        "tool_call_emitted" if is_asked("id") => {
            let call = serde_json::from_value(payload.clone());
            live(call.ok().map(|call| LiveEvent::ToolStart { call }))
        }
        "tool_result_recorded" if is_asked("call_id") => {
            let result = serde_json::from_value::<ToolResult>(payload.clone());
            live(result.ok().map(|result| LiveEvent::ToolEnd { result }))
        }
        REPORT => live(serde_json::from_value(payload.clone()).ok()),
        "permission" => {
            let answered = get("call_id").map(|call_id| Shown::Answered {
                agent: get("agent"),
                call_id,
            });
            answered.into_iter().collect()
        }
        "verification" => {
            let evidence = serde_json::from_value::<Vec<Evidence>>(payload["evidence"].clone());
            let checks = evidence.unwrap_or_default().into_iter();
            checks
                .map(|evidence| Shown::Live(LiveEvent::Verify { evidence }))
                .collect()
        }
        "routing" | "recovery" | "context" => live(named(&event.kind, payload)),
        "error" => {
            let mut all: Vec<Shown> = live(named("error", payload));
            all.push(Shown::Ended(None));
            all
        }
        "turn_ended" => vec![Shown::Ended(outcome(payload))],
        _ => Vec::new(),
    }
}

/// Some are saved with the same name and fields as they are sent.
fn named(name: &str, payload: &Value) -> Option<LiveEvent> {
    let mut event = payload.clone();
    event["type"] = name.into();
    serde_json::from_value(event).ok()
}

fn outcome(payload: &Value) -> Option<TurnOutcome> {
    // Older sessions do not say it.
    let paths = |key: &str| serde_json::from_value(payload[key].clone()).unwrap_or_default();
    Some(TurnOutcome {
        stop: serde_json::from_value(payload["stop"].clone()).ok()?,
        text: String::new(),
        changed: paths("changed"),
        checks: serde_json::from_value(payload["checks"].clone()).ok()?,
        unclear: payload["unclear"] == true,
        uncovered: paths("uncovered"),
    })
}
