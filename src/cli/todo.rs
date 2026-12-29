//! The list of tasks that a model or an agent keeps: what is done, what is being done, what remains.
//!
//! The signs, the colours and the folding are translated from opencode (MIT, `licenses/opencode.txt`):
//! `packages/tui/src/component/todo-item.tsx`, and in `packages/cli-rs/crates` the files
//! `ui/src/tool_info.rs` and `tui/src/plugins/sidebar_todo.rs`.

use std::collections::HashMap;

use serde_json::Value;

use super::line::Line;
use super::reply::MARGIN;
use super::text;
use super::ui::{Paint, plain};
use crate::protocol::{Outcome, ToolCall, ToolResult};
use crate::session::Event;

/// Rows of an open list, unless the user asked to see it.
const MAX_ROWS: usize = 6;
/// A window with fewer rows shows one row of it.
const SMALL: usize = 24;
/// A narrower window has no room for the key beside the task.
const NARROW: usize = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Waiting,
    Now,
    Done,
}

impl State {
    fn read(word: &str) -> Self {
        match word {
            "done" | "completed" => Self::Done,
            "in_progress" => Self::Now,
            _ => Self::Waiting,
        }
    }

    fn sign(self) -> &'static str {
        match self {
            Self::Done => "[✓]",
            Self::Now => "[•]",
            Self::Waiting => "[ ]",
        }
    }

    fn tint(self, paint: Paint, text: &str) -> String {
        match self {
            Self::Now => paint.yellow(text),
            _ => paint.dim(text),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Item {
    /// Claude changes one task at a time and names it by this.
    id: String,
    text: String,
    state: State,
    /// What was run to know that it is done.
    proof: String,
}

#[derive(Default)]
pub struct Todos {
    items: Vec<Item>,
    /// It changed in this turn.
    fresh: bool,
    /// The user opened it or folded it.
    open: Option<bool>,
}

impl Todos {
    /// The list as an earlier chat left it.
    pub fn of<'a>(events: impl IntoIterator<Item = &'a Event>) -> Self {
        let mut list = Self::default();
        let mut calls: HashMap<String, ToolCall> = HashMap::new();
        for event in events {
            let payload = || event.payload.clone();
            // An event that this version cannot read says nothing about the list.
            match event.kind.as_str() {
                "tool_call_emitted" => {
                    let call = serde_json::from_value::<ToolCall>(payload());
                    calls.extend(call.ok().map(|call| (call.id.clone(), call)));
                }
                "tool_result_recorded" => {
                    let result = serde_json::from_value::<ToolResult>(payload()).ok();
                    let result = result.filter(|result| result.outcome == Outcome::Success);
                    let call = result.as_ref().and_then(|r| calls.remove(&r.call_id));
                    if let (Some(call), Some(result)) = (call, result) {
                        list.hear(&call, &result);
                    }
                }
                _ => {}
            }
        }
        list.begin();
        list
    }

    /// A new turn begins. An older list may have nothing to do with it.
    pub fn begin(&mut self) {
        self.fresh = false;
    }

    /// Take over what a finished step says about the list. `false` when that is nothing new.
    pub fn hear(&mut self, call: &ToolCall, result: &ToolResult) -> bool {
        let args = &call.arguments;
        let mut items = self.items.clone();
        match call.name.to_lowercase().as_str() {
            "todo" | "todowrite" => {
                // Varuna's own tool says what it made of what the model wrote.
                let ours = result.data["todos"].as_array();
                let Some(all) = ours.or(args["todos"].as_array()) else {
                    return false;
                };
                items = all.iter().map(Item::read).collect();
            }
            "taskcreate" => {
                // A list where all is done belongs to earlier work.
                if self.is_over() {
                    items.clear();
                }
                let id = &result.data["task"]["id"];
                items.push(Item {
                    id: word(id),
                    ..Item::read(args)
                });
            }
            "taskupdate" => {
                // Claude mends these names itself, and the stream has them as the model wrote them.
                let id = ["taskId", "id", "task_id"].map(|key| word(&args[key]));
                let id = id.into_iter().find(|id| !id.is_empty());
                let at = items.iter().position(|item| Some(&item.id) == id.as_ref());
                let Some(at) = at else { return false };
                match args["status"].as_str() {
                    Some("deleted") => {
                        items.remove(at);
                    }
                    Some(status) => items[at].state = State::read(status),
                    None => {}
                }
                if let (Some(item), Some(text)) = (items.get_mut(at), args["subject"].as_str()) {
                    item.text = one_line(text);
                }
            }
            _ => return false,
        }
        let changed = items != self.items;
        self.fresh |= changed;
        self.items = items;
        changed
    }

    /// Nothing remains, or there never was a list.
    pub fn is_over(&self) -> bool {
        self.done() == self.items.len()
    }

    /// `2 of 5 done`, or nothing when nothing remains.
    pub fn progress(&self) -> Option<String> {
        let line = || format!("{} of {} done", self.done(), self.items.len());
        (!self.is_over()).then(line)
    }

    fn done(&self) -> usize {
        let done = |item: &&Item| item.state == State::Done;
        self.items.iter().filter(done).count()
    }

    /// Open it, or fold it when it `is_open`.
    pub fn fold(&mut self, is_open: bool) {
        self.open = Some(!is_open);
    }

    /// How many rows it may take in a window with this many. By itself it opens only while there is
    /// work on it.
    pub fn most(&self, busy: bool, high: usize) -> usize {
        match self.open {
            Some(true) => (high / 2).max(1),
            None if busy && self.fresh && high >= SMALL => MAX_ROWS,
            _ => 1,
        }
    }

    /// Below the conversation while something remains: how far it is, and the tasks around the one that is
    /// being done. `key` opens and folds it.
    pub fn rows(&self, paint: Paint, wide: usize, most: usize, key: &str) -> Vec<String> {
        let (Some(progress), Some(now)) = (self.progress(), self.next()) else {
            return Vec::new();
        };
        let head = format!("{MARGIN}{}  {}", paint.bold("Tasks"), paint.dim(&progress));
        let key = match key {
            "" => String::new(),
            _ if wide < NARROW => String::new(),
            key if most > 1 => paint.dim(&format!("   {key} folds")),
            key => paint.dim(&format!("   {key} opens")),
        };
        match most {
            0 => Vec::new(),
            1 => {
                let used = text::width(&head) + text::width(&key) + MARGIN.len();
                let task = self.items[now].row(paint);
                let task = text::cut(&task, wide.saturating_sub(used));
                vec![text::cut(&format!("{head}{MARGIN}{task}{key}"), wide)]
            }
            most => {
                let (shown, left) = self.around(now, most - 1);
                let items = self.items[shown].iter();
                let items = items.map(|item| format!("{MARGIN}{}", item.row(paint)));
                let left = (left > 0).then(|| paint.dim(&format!("{MARGIN}    and {left} more")));
                let rows = std::iter::once(head + &key).chain(items).chain(left);
                rows.map(|row| text::cut(&row, wide)).collect()
            }
        }
    }

    /// The whole list, for the conversation.
    pub fn listed(&self, paint: Paint) -> Vec<Line> {
        let done = format!("{} of {} done", self.done(), self.items.len());
        let head = Line::words(format!("{}  {}", paint.bold("Tasks"), paint.dim(&done)));
        let items = self.items.iter().map(|item| {
            let proof = match item.proof.as_str() {
                "" => String::new(),
                proof => format!("  ({proof})"),
            };
            let sign = item.state.tint(paint, item.state.sign());
            let text = item.state.tint(paint, &format!("{}{proof}", item.text));
            Line::words(text).behind(&format!("{MARGIN}{sign} "), &format!("{MARGIN}    "))
        });
        let head = head.behind(MARGIN, MARGIN);
        std::iter::once(head).chain(items).collect()
    }

    /// The task that is being done, or else the first that remains.
    fn next(&self) -> Option<usize> {
        let first = |state| self.items.iter().position(|item| item.state == state);
        first(State::Now).or_else(|| first(State::Waiting))
    }

    /// Which tasks fit in so many rows, and how many that remain do not.
    fn around(&self, now: usize, rows: usize) -> (std::ops::Range<usize>, usize) {
        let part = |rows: usize| {
            let rows = rows.min(self.items.len());
            // One before it shows what was just finished.
            let from = now.saturating_sub(usize::from(rows > 1));
            let from = from.min(self.items.len() - rows);
            from..from + rows
        };
        let left = |shown: &std::ops::Range<usize>| {
            let items = self.items.iter().enumerate();
            let left = items.filter(|(at, item)| !shown.contains(at) && item.state != State::Done);
            left.count()
        };
        let all = part(rows);
        if left(&all) == 0 || rows < 2 {
            return (all, 0);
        }
        // The last row says how many there are.
        let fewer = part(rows - 1);
        let left = left(&fewer);
        (fewer, left)
    }
}

impl Item {
    fn read(value: &Value) -> Self {
        let texts = ["text", "content", "subject"].map(|key| value[key].as_str());
        Self {
            id: word(&value["id"]),
            text: one_line(texts.into_iter().flatten().next().unwrap_or_default()),
            state: State::read(value["status"].as_str().unwrap_or_default()),
            proof: one_line(value["evidence"].as_str().unwrap_or_default()),
        }
    }

    fn row(&self, paint: Paint) -> String {
        self.state
            .tint(paint, &format!("{} {}", self.state.sign(), self.text))
    }
}

/// A number or a word, as a word.
fn word(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    }
}

fn one_line(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    plain(&words.join(" "))
}

#[cfg(test)]
#[path = "todo_tests.rs"]
mod tests;
