//! What codex reports while it works, as our live events and as the result of the turn.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use crate::backends::agent::parse::{
    MAX_TOOL_OUTPUT, Parsed, clipped_diff, count, start, text, waiting,
};
use crate::permissions::script_of;
use crate::process::clip;
use crate::protocol::{LiveEvent, LiveSink, Outcome, ToolResult, Usage};

/// Our own server among codex's tools. It reports itself.
const OUR_SERVER: &str = "varuna";

/// One file of a change, as codex describes it.
#[derive(Debug, Clone)]
pub(super) struct Change {
    pub path: String,
    pub kind: Kind,
    /// Hunks for an update, otherwise the whole text of the file.
    pub diff: String,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Kind {
    Add,
    Delete,
    Update {
        moved_to: Option<String>,
    },
    /// Of a codex that is newer than this.
    Unknown,
}

impl Change {
    fn read(change: &Value) -> Self {
        let kind = &change["kind"];
        Self {
            path: text(change, "path").into(),
            kind: match text(kind, "type") {
                "add" => Kind::Add,
                "delete" => Kind::Delete,
                "update" => Kind::Update {
                    moved_to: kind["move_path"].as_str().map(String::from),
                },
                _ => Kind::Unknown,
            },
            diff: text(change, "diff").into(),
        }
    }

    /// For the card, with the two lines at the top that name the file.
    fn shown(&self) -> String {
        let whole = |sign: &str, range: String| {
            let lines = self.diff.lines().map(|line| format!("\n{sign}{line}"));
            range + &lines.collect::<String>()
        };
        let count = self.diff.lines().count();
        let hunks = match self.kind {
            Kind::Add => whole("+", format!("@@ -0,0 +1,{count} @@")),
            Kind::Delete => whole("-", format!("@@ -1,{count} +0,0 @@")),
            Kind::Update { .. } | Kind::Unknown => self.diff.clone(),
        };
        clipped_diff(&format!("--- a/{0}\n+++ b/{0}\n{hunks}", self.path))
    }
}

/// Tokens of one conversation: before this turn, and by now.
struct Tokens {
    before: Usage,
    now: Usage,
}

pub(super) struct News<'a> {
    pub parsed: Parsed,
    thread: String,
    turn: String,
    live: &'a LiveSink,
    /// The messages of which some text is on screen.
    spoken: HashSet<String>,
    /// The cards of each piece of work that goes on.
    cards: HashMap<String, Vec<String>>,
    /// The files of a change. A question about it does not repeat them.
    changes: HashMap<String, Vec<Change>>,
    tokens: HashMap<String, Tokens>,
    told: HashSet<String>,
    /// A whole answer has come. What it says between two steps is none.
    answered: bool,
    /// The conversation has begun with this turn.
    is_new: bool,
}

impl<'a> News<'a> {
    pub(super) fn new(thread: String, turn: String, live: &'a LiveSink, is_new: bool) -> Self {
        Self {
            parsed: Parsed {
                session: Some(thread.clone()),
                ..Parsed::default()
            },
            thread,
            turn,
            live,
            spoken: HashSet::new(),
            cards: HashMap::new(),
            changes: HashMap::new(),
            tokens: HashMap::new(),
            told: HashSet::new(),
            answered: false,
            is_new,
        }
    }

    pub(super) fn changes(&self, item: &str) -> Option<&[Change]> {
        self.changes.get(item).map(Vec::as_slice)
    }

    /// The turn, for a request about it.
    pub(super) fn of_turn(&self) -> Value {
        json!({"threadId": self.thread, "turnId": self.turn})
    }

    /// Words for the model while it works.
    pub(super) fn steer(&self, words: &str) -> Value {
        json!({
            "threadId": self.thread,
            "expectedTurnId": self.turn,
            "input": [{"type": "text", "text": words}],
        })
    }

    /// Something the user should know, and once is enough.
    pub(super) fn notice(&mut self, text: &str) {
        if !text.is_empty() && self.told.insert(text.to_owned()) {
            self.live.notice(format!("codex: {text}"));
        }
    }

    /// `true` when that was the end of the turn. What is not known here is only in the trace: a newer
    /// codex says more.
    pub(super) fn hear(&mut self, method: &str, params: &Value) -> bool {
        // A helper that codex started has a conversation of its own.
        let ours = params["threadId"] == *self.thread;
        let item = &params["item"];
        if method.starts_with("item/") {
            self.parsed.waits = 0;
        }
        match method {
            "item/agentMessage/delta" if ours => {
                self.say(text(params, "itemId"), text(params, "delta"));
            }
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" if ours => {
                self.think(text(params, "delta"));
            }
            "item/reasoning/summaryPartAdded" if ours && count(params, "summaryIndex") > 0 => {
                self.think("\n\n");
            }
            "item/started" => self.started(item),
            "item/commandExecution/outputDelta" => self.live.send(LiveEvent::ToolOutput {
                call_id: text(params, "itemId").into(),
                chunk: text(params, "delta").into(),
            }),
            "item/fileChange/patchUpdated" => {
                self.change(text(params, "itemId"), &params["changes"]);
            }
            "item/completed" => self.completed(item, ours),
            "thread/tokenUsage/updated" => self.count(params, ours),
            "turn/plan/updated" if ours => self.plan(&params["plan"]),
            "error" if params["willRetry"] == true => {
                let error = &params["error"];
                // "Reconnecting... 2/5" says less than what is beside it.
                let why = error["additionalDetails"].as_str();
                let why = why.unwrap_or_else(|| text(error, "message"));
                waiting(&mut self.parsed, self.live, &format!("codex: {why}"), 0);
            }
            "error" if ours => self.fail(&params["error"]),
            "warning" | "guardianWarning" => self.notice(text(params, "message")),
            // About the user's own codex settings, so once in a conversation is enough.
            "configWarning" | "deprecationNotice" if self.is_new => {
                self.notice(text(params, "summary"));
            }
            "model/rerouted" => self.notice(&format!(
                "it goes on with {} in place of {}",
                text(params, "toModel"),
                text(params, "fromModel")
            )),
            "turn/completed" if ours && params["turn"]["id"] == *self.turn => {
                self.end(&params["turn"]);
                return true;
            }
            _ => {}
        }
        false
    }

    fn say(&mut self, message: &str, words: &str) {
        if words.is_empty() {
            return;
        }
        let first = self.spoken.is_empty();
        let starts = self.spoken.insert(message.to_owned());
        let before = if starts && !first { "\n\n" } else { "" };
        self.live.send(LiveEvent::Text {
            text: format!("{before}{words}"),
        });
    }

    fn think(&self, words: &str) {
        self.live.send(LiveEvent::Thinking { text: words.into() });
    }

    fn started(&mut self, item: &Value) {
        let id = text(item, "id");
        match text(item, "type") {
            "commandExecution" => {
                let line = text(item, "command");
                let command = script_of(line).unwrap_or_else(|| line.to_owned());
                self.open(id, "bash", json!({ "command": command }));
            }
            "fileChange" => self.change(id, &item["changes"]),
            "mcpToolCall" if item["server"] != OUR_SERVER => {
                let name = format!("mcp__{}__{}", text(item, "server"), text(item, "tool"));
                self.open(id, &name, item["arguments"].clone());
            }
            "collabAgentToolCall" => {
                let about = json!({"prompt": item["prompt"]});
                self.open(id, text(item, "tool"), about);
            }
            _ => {}
        }
    }

    fn open(&mut self, id: &str, name: &str, arguments: Value) {
        start(self.live, id, name, arguments);
        let cards = self.cards.entry(id.to_owned()).or_default();
        cards.push(id.to_owned());
    }

    /// One card for each file. When a change grows, only the new files get one.
    fn change(&mut self, id: &str, changes: &Value) {
        let changes = changes.as_array().into_iter().flatten();
        let changes: Vec<Change> = changes.map(Change::read).collect();
        let cards = self.cards.entry(id.to_owned()).or_default();
        for (n, change) in changes.iter().enumerate().skip(cards.len()) {
            let card = card(id, n);
            start(self.live, &card, "edit", json!({"path": change.path}));
            cards.push(card);
        }
        self.changes.insert(id.to_owned(), changes);
    }

    fn completed(&mut self, item: &Value, ours: bool) {
        let id = text(item, "id");
        let status = text(item, "status");
        let outcome = match status {
            "declined" => Outcome::Denied,
            "failed" => Outcome::Error,
            _ if item["exitCode"].as_i64().is_some_and(|code| code != 0) => Outcome::Error,
            _ => Outcome::Success,
        };
        match text(item, "type") {
            "agentMessage" if ours => self.message(id, item),
            "commandExecution" => {
                if !self.cards.contains_key(id) {
                    self.started(item);
                }
                self.close(id, outcome, text(item, "aggregatedOutput"));
            }
            "fileChange" => {
                self.change(id, &item["changes"]);
                self.close(id, outcome, "");
            }
            "mcpToolCall" | "collabAgentToolCall" => {
                self.close(id, outcome, &answer_of(item));
            }
            "webSearch" => {
                self.open(id, "web_search", json!({"query": item["query"]}));
                self.close(id, outcome, "");
            }
            "imageView" => {
                self.open(id, "read", json!({"path": item["path"]}));
                self.close(id, outcome, "");
            }
            "contextCompaction" if ours => {
                self.live
                    .notice("codex shortened the conversation, because it was nearly full");
            }
            _ => {}
        }
    }

    fn message(&mut self, id: &str, item: &Value) {
        let words = text(item, "text");
        if !self.spoken.contains(id) {
            self.say(id, words);
        }
        // What it says between two steps is only its answer when nothing else comes.
        let is_answer = item["phase"].is_null() || item["phase"] == "final_answer";
        if is_answer || !self.answered {
            self.parsed.set_summary(words);
        }
        self.answered |= is_answer;
    }

    fn close(&mut self, id: &str, outcome: Outcome, content: &str) {
        let changes = self.changes.get(id);
        let cards = self.cards.remove(id).unwrap_or_default();
        for (n, card) in cards.into_iter().enumerate() {
            let diff = changes.and_then(|changes| changes.get(n));
            let result = ToolResult {
                call_id: card,
                outcome,
                content: clip(content, MAX_TOOL_OUTPUT),
                diff: diff.map(Change::shown),
                data: Value::Null,
                attachments: Vec::new(),
            };
            self.live.send(LiveEvent::ToolEnd { result });
        }
    }

    /// The numbers are those of the whole conversation, and its earlier turns are paid.
    fn count(&mut self, params: &Value, ours: bool) {
        let [total, last] = ["total", "last"].map(|key| &params["tokenUsage"][key]);
        let (now, request) = (usage(total), usage(last));
        // Codex repeats the old ones when a conversation goes on.
        let of_this_turn = !ours || params["turnId"] == *self.turn;
        let before = if of_this_turn {
            less(now, request)
        } else {
            now
        };
        let thread = text(params, "threadId").to_owned();
        let tokens = self.tokens.entry(thread).or_insert(Tokens { before, now });
        tokens.now = now;
        if !of_this_turn {
            tokens.before = now;
            return;
        }
        let mut used = Usage::default();
        for tokens in self.tokens.values() {
            used += less(tokens.now, tokens.before);
        }
        self.parsed.set_usage(used, self.live);
        let window = count(&params["tokenUsage"], "modelContextWindow");
        if ours && window > 0 {
            self.live.send(LiveEvent::Context {
                used: count(last, "totalTokens"),
                window,
            });
        }
    }

    fn plan(&mut self, plan: &Value) {
        let todos = plan.as_array().into_iter().flatten().map(|step| {
            let status = match text(step, "status") {
                "completed" => "done",
                "inProgress" => "in_progress",
                _ => "pending",
            };
            json!({"text": step["step"], "status": status})
        });
        let todos: Vec<Value> = todos.collect();
        let id = "plan";
        self.open(id, "todo", json!({ "todos": todos }));
        self.close(id, Outcome::Success, "");
    }

    fn fail(&mut self, error: &Value) {
        let code = &error["codexErrorInfo"];
        let status = &code["httpConnectionFailed"]["httpStatusCode"];
        self.parsed.auth_failed |= *code == "unauthorized" || *status == 401;
        self.parsed.error = Some(clip(text(error, "message"), MAX_TOOL_OUTPUT));
    }

    fn end(&mut self, turn: &Value) {
        match text(turn, "status") {
            // Whatever went wrong on the way did not stop it.
            "completed" => self.parsed.error = None,
            "failed" if turn["error"].is_object() => self.fail(&turn["error"]),
            status => {
                let why = format!("codex ended the turn without finishing it ({status}).");
                self.parsed.error.get_or_insert(why);
            }
        }
        self.parsed.finished = true;
    }

    /// The program has nothing more to say. Work that still goes on ends with it.
    pub(super) fn finish(mut self) -> Parsed {
        let open: Vec<String> = self.cards.keys().cloned().collect();
        for id in open {
            self.close(&id, Outcome::Interrupted, "codex ended before this did");
        }
        self.parsed
    }
}

/// Whether the model gets the message that we gave this name.
pub(super) fn is_read(method: &str, params: &Value, name: &str) -> bool {
    let item = &params["item"];
    method == "item/started" && item["type"] == "userMessage" && item["clientId"] == name
}

/// The card of the file with this number in a change.
pub(super) fn card(item: &str, number: usize) -> String {
    format!("{item}_{number}")
}

/// What a tool answered: its text, or else all of it.
fn answer_of(item: &Value) -> String {
    if let Some(error) = item["error"]["message"].as_str() {
        return error.to_owned();
    }
    let parts = item["result"]["content"].as_array().into_iter().flatten();
    let texts: Vec<&str> = parts.filter_map(|part| part["text"].as_str()).collect();
    match (texts.is_empty(), &item["result"]) {
        (false, _) => texts.join("\n"),
        (true, Value::Null) => String::new(),
        (true, result) => result.to_string(),
    }
}

fn usage(tokens: &Value) -> Usage {
    let cached = count(tokens, "cachedInputTokens");
    Usage {
        // Codex counts what was in its cache among them.
        input_tokens: count(tokens, "inputTokens").saturating_sub(cached),
        output_tokens: count(tokens, "outputTokens"),
        cache_read_tokens: cached,
        cache_write_tokens: count(tokens, "cacheWriteInputTokens"),
    }
}

fn less(all: Usage, part: Usage) -> Usage {
    Usage {
        input_tokens: all.input_tokens.saturating_sub(part.input_tokens),
        output_tokens: all.output_tokens.saturating_sub(part.output_tokens),
        cache_read_tokens: all.cache_read_tokens.saturating_sub(part.cache_read_tokens),
        cache_write_tokens: all
            .cache_write_tokens
            .saturating_sub(part.cache_write_tokens),
    }
}
