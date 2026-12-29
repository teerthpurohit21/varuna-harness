//! What a shortened conversation still has word for word: the plan, what the user said and decided, and
//! the files. It is read from the session, so no summary can lose or invent it.

use std::collections::HashSet;

use super::context::Kept;
use super::undo::typed;
use super::{Engine, PLAN_APPROVED, attachments, context, media, prompt, text};
use crate::extend::clip;
use crate::protocol::{Attachment, Message};
use crate::session::Event;
use crate::tools::{ask, hash};

/// About 4,000 tokens of the user's own messages, each no longer than a quarter of that.
const SAID: usize = 16_000;
const ONE_MESSAGE: usize = 4_000;
const DECIDED: usize = 4_000;
/// The most of what was refused, such as a long command.
const REFUSED: usize = 200;
const MAX_FILES: usize = 15;
/// Larger files are not compared with what the model knows of them.
const MAX_COMPARED: u64 = 8 << 20;

impl Engine {
    pub(super) fn task_list(&self) -> String {
        let tasks = self.todos();
        let tasks: String = tasks
            .iter()
            .map(|t| format!("\n- [{}] {}", t.status, t.text))
            .collect();
        section("Task list", tasks)
    }

    /// `room` is what the model can take in all, in tokens. `at_work`: the last message of the user is
    /// what is worked on, and told by the caller.
    pub(super) async fn facts(&self, kept: &Kept, room: usize, at_work: bool) -> String {
        let events = self.session.now().events;
        let stays = &self.messages[self.messages.len().saturating_sub(kept.len())..];
        let plan = events.iter().rfind(|e| e.kind == PLAN_APPROVED);
        let plan = plan
            .and_then(|e| text(&e.payload, "text"))
            .map(|plan| format!("\n{}", prompt::cut(&plan, SAID.min(room / 2))));
        let files = self.files(&events, kept).await;
        [
            section("Plan the user approved", plan.unwrap_or_default()),
            section(
                "What the user said, word for word",
                said(&events, stays, at_work, SAID.min(room / 2)),
            ),
            section(
                "What the user decided",
                decided(&events, DECIDED.min(room / 4)),
            ),
            section("Files read or changed, newest first", files),
        ]
        .concat()
    }

    /// What the user attached before the part that stays: the files that go along with the summary, and
    /// words about all of them. `own` goes along in any case, and of the others the newest, up to `room`
    /// tokens.
    pub(super) fn attached_before(
        &self,
        kept: &Kept,
        own: &[Attachment],
        room: usize,
    ) -> (Vec<Attachment>, String) {
        let stays = &self.messages[self.messages.len().saturating_sub(kept.len())..];
        let is_in =
            |files: &[Attachment], one: &Attachment| files.iter().any(|f| f.file == one.file);
        let mut files = attached(&self.session.now().events);
        files.retain(|one| media::all(stays).all(|other| other.file != one.file));
        let mut left = room;
        let mut goes = Vec::new();
        for one in files.iter().rev() {
            let rest = left.checked_sub(context::tokens(std::slice::from_ref(one)));
            if is_in(own, one) {
                goes.push(one.clone());
            } else if let Some(rest) = rest {
                left = rest;
                goes.push(one.clone());
            }
        }
        goes.reverse();
        let lines = files.iter().rev().map(|one| {
            let how = match is_in(&goes, one) {
                true => "it comes with this message. Stored as",
                false => "left out to save room. The `read` tool shows it again:",
            };
            let path = self.session.store().media_path(one);
            format!("\n- {}: {how} {}", one.name, path.display())
        });
        let told = section("Files the user attached", newest(lines, DECIDED));
        (goes, told)
    }

    async fn files(&self, events: &[&Event], kept: &Kept) -> String {
        let done: HashSet<&str> = events
            .iter()
            .filter(|e| e.kind == "tool_result_recorded" && e.payload["outcome"] == "success")
            .filter_map(|e| e.payload["call_id"].as_str())
            .collect();
        let mut known = HashSet::new();
        let files = events
            .iter()
            .rev()
            .filter(|e| e.kind == "tool_call_emitted")
            .filter(|e| e.payload["id"].as_str().is_some_and(|id| done.contains(id)))
            .filter(|e| matches!(e.payload["name"].as_str(), Some("read" | "edit" | "write")))
            .filter_map(|e| {
                self.workspace
                    .resolve(e.payload["arguments"]["path"].as_str()?)
                    .ok()
            })
            .filter(|path| known.insert(path.clone()))
            .take(MAX_FILES);
        let files: Vec<_> = files.collect();
        let seen = self.state.lock().map(|state| state.seen.clone());
        let seen = seen.unwrap_or_default();
        let names = files.clone();
        let changed = tokio::task::spawn_blocking(move || {
            let is_other = |path| {
                let known = seen.get(path)?;
                let small = std::fs::metadata(path).ok()?.len() <= MAX_COMPARED;
                let now = small.then(|| std::fs::read(path).ok()).flatten()?;
                Some(hash(&now) != *known)
            };
            files
                .iter()
                .map(|path| is_other(path).unwrap_or(false))
                .collect::<Vec<bool>>()
        });
        // It only fails when the program ends.
        let changed = changed.await.unwrap_or_default();
        let below = self.texts_in(kept);
        let files: String = names
            .iter()
            .enumerate()
            .map(|(at, path)| {
                let note = match (changed.get(at), below.contains(path)) {
                    (Some(true), _) => " (somebody else changed it since)",
                    (_, true) => " (its text is below)",
                    _ => "",
                };
                format!("\n- {}{note}", self.workspace.relative(path).display())
            })
            .collect();
        match files.is_empty() {
            true => files,
            false => {
                format!("\nRead one again before you edit it, unless its text is below.{files}")
            }
        }
    }
}

fn section(title: &str, lines: String) -> String {
    match lines.is_empty() {
        true => lines,
        false => format!("\n\n## {title}{lines}"),
    }
}

/// The user's own messages, as many of the newest as fit. Not the one that is worked on, with all that was
/// added to it meanwhile, and none that stays in the conversation.
fn said(events: &[&Event], stays: &[Message], at_work: bool, room: usize) -> String {
    let stays = |said: &str| {
        stays
            .iter()
            .any(|m| matches!(m, Message::User { text, .. } if text.contains(said)))
    };
    let mut messages = by_user(events).into_iter().rev();
    let is_added = |e: &Event| e.payload["mid_turn"] == true;
    while at_work && messages.next().is_some_and(is_added) {}
    let lines = messages
        .filter_map(typed)
        .filter(|said| !said.trim().is_empty() && !stays(said))
        .map(|said| format!("\n- {}", clip(&said, ONE_MESSAGE).replace('\n', "\n  ")));
    newest(lines, room)
}

/// The messages of the user that are still in the conversation: one without an answer was given back.
fn by_user<'a>(events: &[&'a Event]) -> Vec<&'a Event> {
    let mut said: Vec<&Event> = Vec::new();
    for event in events {
        let is_same = |other: &&Event| other.payload["text"] == event.payload["text"];
        match event.kind.as_str() {
            "user_message" if event.payload["source"] == "user" => said.push(event),
            "message_dropped" => {
                if let Some(at) = said.iter().rposition(is_same) {
                    said.remove(at);
                }
            }
            _ => {}
        }
    }
    said
}

/// What the user attached, each file once, the oldest first.
fn attached(events: &[&Event]) -> Vec<Attachment> {
    let mut files: Vec<Attachment> = Vec::new();
    for event in by_user(events) {
        for one in attachments(&event.payload) {
            files.retain(|known| known.file != one.file);
            files.push(one);
        }
    }
    files
}

/// Answers to questions, and what was refused.
fn decided(events: &[&Event], room: usize) -> String {
    let call = |id: &str| {
        events
            .iter()
            .find(|e| e.kind == "tool_call_emitted" && e.payload["id"] == id)
    };
    let lines = events.iter().rev().filter_map(|e| {
        let id = e.payload["call_id"].as_str()?;
        match e.kind.as_str() {
            "permission" if e.payload["decision"] == "denied_by_user" => {
                let why = e.payload["reason"].as_str().unwrap_or_default();
                let what = call(id).map_or_else(String::new, |call| {
                    let input = clip(&call.payload["arguments"].to_string(), REFUSED);
                    let name = call.payload["name"].as_str().unwrap_or_default();
                    format!(" to {name} {input}")
                });
                Some(format!("\n- no{what}: {why}"))
            }
            "tool_result_recorded" if e.payload["outcome"] == "success" => {
                let call = call(id).filter(|call| call.payload["name"] == ask::NAME)?;
                let question = call.payload["arguments"]["question"].as_str()?;
                let answer = e.payload["content"].as_str()?;
                Some(format!("\n- asked \"{question}\": {answer}"))
            }
            _ => None,
        }
    });
    newest(lines, room)
}

/// As many of these as fit, given newest first and told oldest first.
fn newest(lines: impl Iterator<Item = String>, room: usize) -> String {
    let mut left = room;
    let fit = lines.map_while(|line| {
        left = left.checked_sub(line.len())?;
        Some(line)
    });
    let mut fit: Vec<String> = fit.collect();
    fit.reverse();
    fit.concat()
}
