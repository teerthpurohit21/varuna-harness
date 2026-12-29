//! What agy reports while it works, as our live events and as the result of the turn.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde_json::Value;

use super::ask::{self, Scene};
use crate::backends::agent::parse::{
    MAX_REASON, Parsed, clipped, clipped_diff, count, start, text,
};
use crate::permissions::Decision;
use crate::process::clip;
use crate::protocol::{LiveEvent, LiveSink, Outcome, ToolResult, Usage};
use crate::tools::diff;

/// How agy begins a message about its provider. It has no other word for it, and ends the turn as if all
/// was well.
const FAILED: &str = "⚠ agent executor error:";
/// How agy begins the result of a call that a rule or an answer was against.
const NOT_ALLOWED: &str = "permission check failed";
/// What agy puts before the output of a command.
const OUTPUT: &str = "Command output:\n";
const NO_OUTPUT: &str = "No output from the command.";

/// The message that grows, or the last one.
#[derive(Default)]
struct Message {
    id: String,
    text: String,
    /// It is about agy's provider and no answer.
    is_failure: bool,
}

/// What has become of a call.
#[derive(PartialEq)]
enum Card {
    Open,
    Closed,
}

pub(super) struct News<'a> {
    pub parsed: Parsed,
    live: &'a LiveSink,
    message: Message,
    /// The thought that grows, by its id.
    thought: String,
    has_spoken: bool,
    cards: HashMap<String, Card>,
    /// The calls that agy has asked about.
    asked: HashSet<String>,
    refused: HashSet<String>,
    /// Tokens of the prompts that agy has answered, and of the one that runs.
    paid: Usage,
    running: Usage,
    told: HashSet<String>,
}

impl<'a> News<'a> {
    pub(super) fn new(conversation: &str, live: &'a LiveSink) -> Self {
        Self {
            parsed: Parsed {
                session: Some(conversation.into()),
                ..Parsed::default()
            },
            live,
            message: Message::default(),
            thought: String::new(),
            has_spoken: false,
            cards: HashMap::new(),
            asked: HashSet::new(),
            refused: HashSet::new(),
            paid: Usage::default(),
            running: Usage::default(),
            told: HashSet::new(),
        }
    }

    /// Something the user should know, and once is enough.
    pub(super) fn notice(&mut self, text: &str) {
        if self.told.insert(text.to_owned()) {
            self.live.notice(format!("agy {text}"));
        }
    }

    /// agy asks about this call.
    pub(super) fn asks(&mut self, call: &str) {
        self.asked.insert(call.to_owned());
    }

    pub(super) fn refuse(&mut self, call: &str) {
        self.refused.insert(call.to_owned());
    }

    /// What is not known here is only in the trace: a newer agy says more.
    pub(super) fn hear(&mut self, update: &Value, scene: &Scene) {
        match text(update, "sessionUpdate") {
            "agent_message_chunk" => self.say(update),
            "agent_thought_chunk" => self.think(update),
            "tool_call" | "tool_call_update" => self.call(update, scene),
            "usage_update" => self.count(update),
            _ => {}
        }
    }

    fn say(&mut self, update: &Value) {
        let words = text(&update["content"], "text");
        if words.is_empty() {
            return;
        }
        let id = text(update, "messageId");
        let starts = self.message.text.is_empty() || self.message.id != id;
        if starts {
            self.message = Message {
                id: id.into(),
                ..Message::default()
            };
        }
        self.message.is_failure |= words.trim_start().starts_with(FAILED);
        self.message.text += words;
        // That is the reason why the turn fails, and is said there.
        if self.message.is_failure {
            return;
        }
        // agy does it itself, except after an answer to a question or a new prompt.
        let is_apart = !starts || !self.has_spoken || words.starts_with('\n');
        let before = if is_apart { "" } else { "\n\n" };
        self.has_spoken = true;
        self.live.send(LiveEvent::Text {
            text: format!("{before}{words}"),
        });
    }

    fn think(&mut self, update: &Value) {
        let words = text(&update["content"], "text");
        let id = text(update, "messageId");
        let starts = self.thought != id && !self.thought.is_empty();
        let before = if starts && !words.starts_with('\n') {
            "\n\n"
        } else {
            ""
        };
        self.thought = id.into();
        self.live.send(LiveEvent::Thinking {
            text: format!("{before}{words}"),
        });
    }

    fn call(&mut self, update: &Value, scene: &Scene) {
        // A question is on the screen already, and our own server reports itself.
        if text(update, "name") == "ask_question" || ask::is_ours(update, scene.folder) {
            return;
        }
        let id = text(update, "toolCallId");
        if !self.cards.contains_key(id) {
            let act = ask::act(update, Value::Null, scene);
            let (name, arguments) = match act {
                Ok(act) => (act.call.name, act.call.arguments),
                // As agy has it, when it is not clear what it means.
                Err(_) => (text(update, "name").into(), update["rawInput"].clone()),
            };
            start(self.live, id, &name, arguments);
            self.cards.insert(id.into(), Card::Open);
        }
        let is_over = ["completed", "failed"].contains(&text(update, "status"));
        if is_over && self.cards.get(id) == Some(&Card::Open) {
            if update["status"] == "completed" && !self.asked.contains(id) {
                self.unasked(update, scene);
            }
            self.close(id, update, scene);
        }
    }

    /// agy did something without a question, although its settings for this run say to ask about everything.
    fn unasked(&mut self, update: &Value, scene: &Scene) {
        let what = match ask::act(update, Value::Null, scene) {
            Ok(act) if scene.decide(&act) == Decision::Allow => return,
            Ok(act) => act.in_short(),
            Err(_) => text(update, "name").to_owned(),
        };
        // Once for each tool, or it would drown the rest.
        if self.told.insert(format!("unasked {}", update["name"])) {
            self.live.notice(format!(
                "agy did not ask before this, although it was told to: {}",
                clipped(&what)
            ));
        }
    }

    fn close(&mut self, id: &str, update: &Value, scene: &Scene) {
        let answer = &update["rawOutput"];
        let output = match answer {
            Value::String(output) => output.as_str(),
            answer => text(answer, "output"),
        };
        let was_refused = self.refused.contains(id);
        let outcome = match text(update, "status") {
            "failed" if was_refused || output.starts_with(NOT_ALLOWED) => Outcome::Denied,
            "failed" if self.parsed.cancelled => Outcome::Interrupted,
            "failed" => Outcome::Error,
            _ if answer["exit_code"].as_i64().is_some_and(|code| code != 0) => Outcome::Error,
            _ => Outcome::Success,
        };
        // After a no there is only advice for the model.
        let content = if was_refused { "" } else { printed(output) };
        let changes = update["content"].as_array().into_iter().flatten();
        let changes: Vec<String> = changes.filter_map(|one| changed(one, scene)).collect();
        self.end_card(id, outcome, content, changes);
    }

    fn end_card(&mut self, id: &str, outcome: Outcome, content: &str, changes: Vec<String>) {
        let result = ToolResult {
            call_id: id.into(),
            outcome,
            content: clipped(content),
            diff: (!changes.is_empty()).then(|| clipped_diff(changes.concat())),
            data: Value::Null,
            attachments: Vec::new(),
        };
        self.live.send(LiveEvent::ToolEnd { result });
        self.cards.insert(id.into(), Card::Closed);
    }

    fn count(&mut self, update: &Value) {
        let [used, window] = ["used", "size"].map(|key| count(update, key));
        if used > 0 && window > 0 {
            self.live.send(LiveEvent::Context { used, window });
        }
        let running = &update["_meta"]["antigravity"]["turnUsage"];
        if running.is_object() {
            self.running = usage(running);
            self.show_usage();
        }
    }

    /// The answer to a prompt has its price. One that a newer prompt cut short can leave it to that one.
    pub(super) fn pay(&mut self, answer: &Value) {
        let price = &answer["usage"];
        if price.is_object() {
            self.paid += usage(price);
            self.running = Usage::default();
            self.show_usage();
        }
    }

    fn show_usage(&mut self) {
        let mut used = self.paid;
        used += self.running;
        self.parsed.set_usage(used, self.live);
    }

    /// What it said until now is no answer to what it is told next.
    pub(super) fn go_on(&mut self) {
        self.message = Message::default();
    }

    pub(super) fn fail(&mut self, why: &str) {
        self.parsed.error = Some(clip(why, MAX_REASON));
        self.parsed.finished = true;
    }

    /// Nothing that we have asked for is left to do.
    pub(super) fn end(&mut self, reason: &str) {
        self.parsed.finished = true;
        let said = self.message.text.trim();
        let why = match reason {
            _ if self.message.is_failure => {
                let why = said.trim_start_matches(FAILED).trim();
                self.parsed.auth_failed |= why.contains("Error 401");
                format!("agy: {why}")
            }
            "end_turn" => return,
            "max_tokens" => "agy stopped in the middle, because its answer was too long.".into(),
            "max_turn_requests" => {
                "agy stopped in the middle, because it had asked its model too often.".into()
            }
            "refusal" => "agy's model does not want to do this.".into(),
            reason => format!("agy ended the turn without finishing it ({reason})."),
        };
        self.parsed.error.get_or_insert(why);
    }

    /// The program has nothing more to say. Work that still goes on ends with it.
    pub(super) fn finish(mut self) -> Parsed {
        let open = self.cards.iter().filter(|(_, card)| **card == Card::Open);
        let open: Vec<String> = open.map(|(id, _)| id.clone()).collect();
        for id in open {
            let why = "agy ended before this did";
            self.end_card(&id, Outcome::Interrupted, why, Vec::new());
        }
        if !self.message.is_failure {
            let answer = std::mem::take(&mut self.message.text);
            self.parsed.set_summary(answer.trim());
        }
        self.parsed
    }
}

/// The output of a command without agy's words around it. How it ended is on the card.
fn printed(output: &str) -> &str {
    match output.split_once(OUTPUT) {
        Some((_, printed)) => printed,
        None if output.ends_with(NO_OUTPUT) => "",
        None => output,
    }
}

/// agy sends the whole file before and after a change.
fn changed(content: &Value, scene: &Scene) -> Option<String> {
    if content["type"] != "diff" {
        return None;
    }
    let path = scene
        .consent
        .workspace
        .relative(Path::new(text(content, "path")));
    let [old, new] = ["oldText", "newText"].map(|key| text(content, key));
    Some(diff(&path, old, new))
}

fn usage(tokens: &Value) -> Usage {
    Usage {
        input_tokens: count(tokens, "inputTokens"),
        // With those of its thoughts.
        output_tokens: count(tokens, "outputTokens"),
        cache_read_tokens: count(tokens, "cachedReadTokens"),
        cache_write_tokens: count(tokens, "cachedWriteTokens"),
    }
}
