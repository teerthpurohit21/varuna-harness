//! The steps of a turn: what kind of work a tool call is, and which ones run now.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use super::ui::Paint;
use crate::protocol::ToolCall;

/// What one agent is doing.
#[derive(Default)]
pub struct Track {
    pub running: Vec<Running>,
    /// Finished steps not worth a line each.
    pub quiet: BTreeMap<&'static str, usize>,
    pub doing: String,
    pub wait: Option<Wait>,
}

/// Its model cannot be reached now, and is asked again by itself.
pub struct Wait {
    reason: String,
    /// `None` when nobody said when.
    until: Option<Instant>,
    attempt: u32,
}

impl Wait {
    pub fn new(reason: &str, seconds: u64, attempt: u32, now: Instant) -> Self {
        let pause = Some(seconds).filter(|seconds| *seconds > 0);
        Self {
            reason: reason.into(),
            until: pause.and_then(|seconds| now.checked_add(Duration::from_secs(seconds))),
            attempt,
        }
    }

    pub fn doing(&self, now: Instant) -> String {
        // Rounded up, as the seconds were when they were sent.
        let left =
            |until: Instant| until.saturating_duration_since(now).as_secs_f64().ceil() as u64;
        let when = match self.until.map(left) {
            None => String::new(),
            Some(0) => " now".into(),
            Some(left) => format!(" in {}", clock(Duration::from_secs(left))),
        };
        format!("trying again{when} · attempt {}", self.attempt)
    }
}

pub struct Running {
    pub call: ToolCall,
    pub since: Instant,
    /// The newest line of its output.
    pub last: String,
    /// The line of output that is still being written.
    pub open: String,
    /// Lines of output already shown.
    pub shown: usize,
    /// The user was asked about it, so what it does has been shown.
    pub asked: bool,
}

impl Running {
    pub fn new(call: &ToolCall, now: Instant) -> Self {
        Self {
            call: call.clone(),
            since: now,
            last: String::new(),
            open: String::new(),
            shown: 0,
            asked: false,
        }
    }
}

impl Track {
    pub fn find(&self, id: &str) -> Option<&Running> {
        self.running.iter().find(|r| r.call.id == id)
    }

    /// The user was asked about this step, and it begins only now.
    pub fn restart(&mut self, id: &str, now: Instant, asked: bool) {
        for running in self.running.iter_mut().filter(|r| r.call.id == id) {
            running.since = now;
            running.asked = asked;
        }
    }

    /// Whether it waits for this reason already, so that it needs no line of its own again.
    pub fn waits_for(&self, reason: &str) -> bool {
        self.wait.as_ref().is_some_and(|wait| wait.reason == reason)
    }

    pub fn end(&mut self, id: &str) -> Option<Running> {
        let at = self.running.iter().position(|r| r.call.id == id)?;
        Some(self.running.remove(at))
    }

    pub fn counts(&self) -> String {
        let count = |key: &str| self.quiet.get(key).copied().unwrap_or(0);
        let part = |n: usize, one: &str, many: &str| match n {
            0 => None,
            1 => Some(one.to_string()),
            n => Some(many.replace('#', &n.to_string())),
        };
        let parts = [
            part(count("read"), "read 1 file", "read # files"),
            part(count("searched"), "1 search", "# searches"),
            part(count("other"), "1 other step", "# other steps"),
        ];
        parts.into_iter().flatten().collect::<Vec<_>>().join(", ")
    }
}

/// What kind of step a tool call is, whoever's tool it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Read,
    Search,
    Change,
    Run,
    Team,
    /// It keeps the list of tasks, which is shown by itself.
    Todo,
    Other,
}

impl Kind {
    pub fn of(call: &ToolCall) -> Self {
        let name = call.name.rsplit("__").next().unwrap_or(&call.name);
        match name.to_lowercase().as_str() {
            "read" | "view" | "view_file" | "read_file" | "notebookread" => Self::Read,
            "grep" | "glob" | "list" | "ls" | "search" | "graph" | "find" | "websearch"
            | "web_search" | "webfetch" | "fetch" | "toolsearch" | "grep_search" | "list_dir" => {
                Self::Search
            }
            "edit"
            | "write"
            | "write_file"
            | "multiedit"
            | "apply_patch"
            | "file_change"
            | "write_to_file"
            | "replace_file_content" => Self::Change,
            "bash" | "command_execution" | "run_command" | "shell" => Self::Run,
            "agent" => Self::Team,
            // The same name on a server may be a list of something else.
            "todo" | "todowrite" | "taskcreate" | "taskupdate" | "tasklist" | "taskget"
                if name == call.name =>
            {
                Self::Todo
            }
            _ => Self::Other,
        }
    }

    pub fn doing(self) -> &'static str {
        match self {
            Self::Read => "reading",
            Self::Search => "searching",
            Self::Change => "editing",
            Self::Run => "running",
            Self::Team => "waiting for",
            Self::Todo => "planning",
            Self::Other => "using",
        }
    }
}

/// A diff without the two lines that name the file. A removed `-- x` looks the same further down.
pub fn changed_lines(diff: &str) -> impl Iterator<Item = &str> {
    diff.lines().skip(match diff.starts_with("--- ") {
        true => 2,
        false => 0,
    })
}

pub fn totals(paint: Paint, diff: &str) -> String {
    let count = |sign: char| changed_lines(diff).filter(|l| l.starts_with(sign)).count();
    format!(
        "{} {}",
        paint.green(&format!("+{}", count('+'))),
        paint.red(&format!("-{}", count('-')))
    )
}

/// For something still running: `48s`, `1m 12s`.
pub fn clock(time: Duration) -> String {
    match time.as_secs() {
        s @ 0..60 => format!("{s}s"),
        s @ 60..3600 => format!("{}m {:02}s", s / 60, s % 60),
        s => format!("{}h {:02}m", s / 3600, s / 60 % 60),
    }
}

/// For something finished: `0.4s`, then like the clock.
pub fn took(time: Duration) -> String {
    if time.as_secs() < 10 {
        format!("{:.1}s", time.as_secs_f64())
    } else {
        clock(time)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_read_naturally() {
        let shown = [48, 72, 3700].map(|s| clock(Duration::from_secs(s)));
        assert_eq!(shown, ["48s", "1m 12s", "1h 01m"]);
        assert_eq!(took(Duration::from_millis(420)), "0.4s");
    }
}
