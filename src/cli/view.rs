//! What a turn looks like. Events go in; finished lines for the scrollback and the lines that are still
//! moving come out. No terminal here, so all of it can be tested.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::markdown::Markdown;
use super::text;
use super::ui::{Paint, helpers, plain};
use crate::protocol::{LiveEvent, Outcome, ToolCall, ToolResult};
use crate::verify::{Evidence, Rung, Status};

const MAX_DIFF: usize = 16;
const MAX_FAILURE: usize = 10;
/// Lines of the paragraph being written that stay on screen before it is finished.
const MAX_OPEN: usize = 8;
/// Lines of one command shown while it runs, with details on. A flood would bury everything else.
const MAX_OUTPUT: usize = 2_000;
/// Output without line breaks is shown in pieces of this size.
const MAX_LINE: usize = 16 << 10;
const STARTING: &str = "starting";
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub struct View {
    paint: Paint,
    width: usize,
    root: PathBuf,
    /// Show thinking, whole tool output and what helpers do.
    pub details: bool,
    markdown: Markdown,
    /// The line of the reply that is still being written.
    open: String,
    thought: String,
    /// The last line in the scrollback was an empty one.
    spaced: bool,
    after: After,
    lead: Track,
    team: Vec<(String, Track)>,
    checks: Vec<String>,
    /// Checks this project does not have, already mentioned.
    told: HashSet<&'static str>,
    /// The last thing that was shortened, in full.
    hidden: String,
    /// Whether the reply had any text.
    spoke: bool,
    started: Option<Instant>,
}

/// What was printed last, to know where a blank line belongs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum After {
    Words,
    Work,
}

/// What one agent is doing.
#[derive(Default)]
struct Track {
    running: Vec<Running>,
    /// Finished steps not worth a line each.
    quiet: BTreeMap<&'static str, usize>,
    doing: String,
    since: Option<Instant>,
    done: Option<Duration>,
    failed: bool,
}

struct Running {
    call: ToolCall,
    since: Instant,
    last: String,
    /// The line of output that is still being written.
    open: String,
    /// Lines of output already in the scrollback.
    shown: usize,
}

impl Track {
    fn end(&mut self, id: &str) -> Option<Running> {
        let at = self.running.iter().position(|r| r.call.id == id)?;
        Some(self.running.remove(at))
    }
}

/// What kind of step a tool call is, whoever's tool it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Read,
    Search,
    Change,
    Run,
    Team,
    Other,
}

impl Kind {
    fn of(call: &ToolCall) -> Self {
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
            _ => Self::Other,
        }
    }

    fn doing(self) -> &'static str {
        match self {
            Self::Read => "reading",
            Self::Search => "searching",
            Self::Change => "editing",
            Self::Run => "running",
            Self::Team => "waiting for",
            Self::Other => "using",
        }
    }
}

impl View {
    pub fn new(paint: Paint, width: usize, root: &Path) -> Self {
        Self {
            paint,
            width,
            root: root.into(),
            details: false,
            markdown: Markdown::default(),
            open: String::new(),
            thought: String::new(),
            spaced: true,
            after: After::Words,
            lead: Track::default(),
            team: Vec::new(),
            checks: Vec::new(),
            told: HashSet::new(),
            hidden: String::new(),
            spoke: false,
            started: None,
        }
    }

    pub fn resize(&mut self, width: usize) {
        self.width = width;
    }

    pub fn begin(&mut self, now: Instant) {
        self.started = Some(now);
        self.lead = Track::default();
        self.team.clear();
        self.markdown = Markdown::default();
        self.after = After::Words;
        self.spoke = false;
    }

    /// How many agents work at the same time.
    pub fn team_size(&self) -> usize {
        self.team.len()
    }

    pub fn spoke(&self) -> bool {
        self.spoke
    }

    /// Switch between the short form and everything. Turning it on also shows what was shortened last.
    pub fn toggle_details(&mut self) -> String {
        self.details = !self.details;
        if !self.details {
            return String::new();
        }
        let hidden = std::mem::take(&mut self.hidden);
        let lines = hidden
            .lines()
            .map(|l| format!("    {}\n", self.paint.dim(l)));
        lines.collect()
    }

    /// The user has allowed this call, and only now does it start.
    pub fn allowed(&mut self, call_id: &str, now: Instant) {
        let tracks = self.team.iter_mut().map(|(_, track)| track);
        let calls = tracks.chain([&mut self.lead]).flat_map(|t| &mut t.running);
        calls
            .filter(|running| running.call.id == call_id)
            .for_each(|running| running.since = now);
    }

    /// A finished reply that did not arrive piece by piece.
    pub fn reply(&mut self, text: &str) -> String {
        let mut out = self.close_work();
        for line in text.trim().lines() {
            out += &self.words(line.trim_end());
        }
        out
    }

    /// Close whatever is still open. Returns the last lines of the turn.
    pub fn end(&mut self) -> String {
        let mut out = self.close_thought();
        out += &self.close_words();
        out += &self.close_work();
        self.started = None;
        self.lead = Track::default();
        self.team.clear();
        out
    }

    /// The lines this event adds to the scrollback.
    pub fn event(&mut self, event: &LiveEvent, now: Instant) -> String {
        let paint = self.paint;
        match event {
            LiveEvent::Text { text } => {
                let mut out = self.close_thought();
                out += &self.close_work();
                self.spoke = true;
                self.lead.doing = "writing".into();
                self.open += text;
                while let Some(end) = self.open.find('\n') {
                    let line: String = self.open.drain(..=end).collect();
                    out += &self.words(line.trim_end());
                }
                out
            }
            LiveEvent::Thinking { text } => {
                self.lead.doing = "thinking".into();
                if !self.details {
                    return String::new();
                }
                self.thought += text;
                let Some(end) = self.thought.rfind('\n') else {
                    return String::new();
                };
                let lines: String = self.thought.drain(..=end).collect();
                self.dim_lines(&lines, usize::MAX)
            }
            LiveEvent::ToolStart { call } => {
                let out = self.close_thought() + &self.close_words();
                self.start(None, call, now);
                out
            }
            LiveEvent::ToolOutput { call_id, chunk } => {
                let mut running = self.lead.running.iter_mut();
                let Some(running) = running.find(|r| r.call.id == *call_id) else {
                    return String::new();
                };
                running.open += chunk;
                let end = match running.open.rfind('\n') {
                    _ if running.open.len() > MAX_LINE => running.open.len(),
                    end => end.map_or(0, |at| at + 1),
                };
                // In one piece: a flood of output is hundreds of megabytes.
                let rest = running.open.split_off(end);
                let lines = std::mem::replace(&mut running.open, rest);
                let mut newest = running.open.lines().rev().chain(lines.lines().rev());
                if let Some(line) = newest.find(|l| !l.trim().is_empty()) {
                    running.last = plain(line);
                }
                if !self.details || running.shown > MAX_OUTPUT {
                    return String::new();
                }
                running.shown += lines.lines().count();
                if running.shown > MAX_OUTPUT {
                    return self.dim_lines("the rest of this output is not shown here", 1);
                }
                self.dim_lines(&lines, usize::MAX)
            }
            LiveEvent::ToolEnd { result } => {
                let running = self.lead.end(&result.call_id);
                self.lead.doing.clear();
                match running {
                    Some(running) => self.finished(&running, result, now),
                    None => String::new(),
                }
            }
            LiveEvent::Routing {
                backend, trigger, ..
            } => match trigger.as_str() {
                "default" => String::new(),
                "named_by_user" => {
                    backend.split(" + ").for_each(|name| self.join(name, now));
                    String::new()
                }
                "verify_failure" => {
                    let line = format!(
                        "↑ stronger model: {}, because the checks kept failing",
                        plain(backend)
                    );
                    self.work(&paint.yellow(&line))
                }
                // Not a stronger model, so no arrow.
                _ => {
                    let line = format!(
                        "now using {}, the other one is not answering",
                        plain(backend)
                    );
                    self.work(&paint.yellow(&line))
                }
            },
            // Whatever was being said is finished, and belongs above the checks.
            LiveEvent::Checking { what } => {
                self.lead.doing.clone_from(what);
                self.close_words()
            }
            LiveEvent::Verify { evidence } => {
                self.lead.doing.clear();
                self.check(evidence)
            }
            LiveEvent::Recovery { action } => self.work(&paint.yellow(&plain(action))),
            LiveEvent::Notice { text } => self.work(&paint.dim(&plain(text))),
            LiveEvent::Error { message } => {
                let mut out = self.close_words();
                out += &self.work(&paint.red(&plain(message)));
                out
            }
            LiveEvent::Agent { agent, event } => self.helper(agent, event, now),
            // The answer or the table at the end gives the reason.
            LiveEvent::Task { id, state } => {
                let fine = ["Merged", "NoChange"].contains(&state.as_str());
                if let Some((_, track)) = self.team.iter_mut().find(|(name, _)| same(name, id)) {
                    track.failed = !fine && !state.starts_with("started");
                }
                String::new()
            }
            LiveEvent::Usage { .. } | LiveEvent::TurnEnd => String::new(),
        }
    }

    /// The lines that are still moving: the open paragraph, one line per helper, and what is going on.
    pub fn live(&self, now: Instant) -> Vec<String> {
        let paint = self.paint;
        // The screen keeps the last column free.
        let width = self.width.saturating_sub(1);
        let mut lines = Vec::new();
        if !self.open.is_empty() {
            if !self.spaced && self.after == After::Work {
                lines.push(String::new());
            }
            // A copy, because the line will be read again once it is whole.
            let mut markdown = Markdown::default();
            // Only the end is shown, and working through a whole long line for each picture is slow.
            let mut from = self.open.len().saturating_sub(MAX_OPEN * width * 4);
            while !self.open.is_char_boundary(from) {
                from += 1;
            }
            let open = markdown.line(&self.open[from..], paint, width);
            let skip = open.len().saturating_sub(MAX_OPEN);
            lines.extend(open.into_iter().skip(skip));
        }
        let Some(started) = self.started else {
            return lines;
        };
        lines.push(String::new());
        let wide = self.team.iter().map(|(name, _)| text::width(name)).max();
        let wide = wide.unwrap_or(0).min(width / 2);
        for (name, track) in &self.team {
            let doing = match track.done {
                Some(_) if track.failed => "failed".into(),
                Some(_) => "done".into(),
                None => self.doing(track),
            };
            let time = track.done.or(track.since.map(|s| now - s));
            let time = clock(time.unwrap_or_default());
            let name = text::pad(name, wide);
            let room = width.saturating_sub(text::width(&name) + time.len() + 6);
            let doing = text::cut(&doing, room);
            let name = if track.done.is_some() {
                paint.dim(&name)
            } else {
                paint.accent(&name)
            };
            lines.push(format!(
                "  {name}  {}  {}",
                paint.dim(&doing),
                paint.dim(&time)
            ));
        }
        let turn = (now - started).as_millis() / 100;
        let mark = SPINNER[usize::try_from(turn).unwrap_or(0) % SPINNER.len()];
        let mut doing = self.doing(&self.lead);
        if doing.is_empty() {
            doing = "working".into();
        }
        let quiet = self.counts();
        let extra = if quiet.is_empty() {
            String::new()
        } else {
            format!("  {quiet}")
        };
        let clock = clock(now - started);
        let hint = "esc to stop";
        let room = width.saturating_sub(clock.len() + hint.len() + 8 + text::width(&extra));
        lines.push(format!(
            "{} {}{}  {}",
            paint.accent(mark),
            text::cut(&doing, room),
            paint.dim(&extra),
            paint.dim(&format!("{clock}  {hint}"))
        ));
        lines.iter().map(|l| text::cut(l, width)).collect()
    }

    fn doing(&self, track: &Track) -> String {
        let Some(running) = track.running.last() else {
            return track.doing.clone();
        };
        let what = self.headline(&running.call);
        let more = match track.running.len() {
            1 => String::new(),
            n => format!(" and {} more", n - 1),
        };
        let kind = Kind::of(&running.call);
        let mut line = format!("{} {what}{more}", kind.doing());
        if kind == Kind::Run && !running.last.is_empty() {
            line += &format!("  {}", running.last);
        }
        line
    }

    fn start(&mut self, helper: Option<usize>, call: &ToolCall, now: Instant) {
        if Kind::of(call) == Kind::Team
            && let Some(names) = helpers(call)
        {
            names.split(", ").for_each(|name| self.join(name, now));
        }
        let track = match helper {
            Some(at) => &mut self.team[at].1,
            None => &mut self.lead,
        };
        track.running.push(Running {
            call: call.clone(),
            since: now,
            last: String::new(),
            open: String::new(),
            shown: 0,
        });
    }

    fn finished(&mut self, running: &Running, result: &ToolResult, now: Instant) -> String {
        let paint = self.paint;
        let what = self.headline(&running.call);
        let time = took(now - running.since);
        let kind = Kind::of(&running.call);
        let failed = result.outcome != Outcome::Success;
        if !failed {
            match kind {
                Kind::Read => return self.quietly("read"),
                Kind::Search => return self.quietly("searched"),
                Kind::Other => return self.quietly("other"),
                Kind::Team => return String::new(),
                Kind::Change => {
                    let mut out = self.work(&format!("± {what}{}", totals(paint, result)));
                    if let Some(diff) = &result.diff {
                        let most = if self.details { usize::MAX } else { MAX_DIFF };
                        out += &self.diff(diff, most);
                    }
                    return out;
                }
                Kind::Run => {
                    let out = self.work(&format!("$ {what}  {}", paint.dim(&time)));
                    return match self.details {
                        true => out + &self.unshown(running, &result.content),
                        false => out,
                    };
                }
            }
        }
        let how = match result.outcome {
            Outcome::Denied => "not allowed",
            Outcome::Cancelled => "stopped",
            _ => "failed",
        };
        let sign = if kind == Kind::Run { "$ " } else { "" };
        let name = match kind {
            Kind::Run | Kind::Change => String::new(),
            _ => format!("{} ", plain(&running.call.name)),
        };
        let how = match result.outcome {
            // It never ran, so the time is only how long the user took to say so.
            Outcome::Denied => how.into(),
            _ => format!("{how} {time}"),
        };
        let out = self.work(&format!("{sign}{name}{what}  {}", paint.red(&how)));
        if self.details {
            return out + &self.unshown(running, &result.content);
        }
        if kind != Kind::Run {
            return out + &self.dim_lines(&result.content, 2);
        }
        out + &self.last_lines(&result.content)
    }

    /// The output that has not been in the scrollback yet. Only Varuna's own commands send theirs while they run.
    fn unshown(&mut self, running: &Running, output: &str) -> String {
        let rest = match running.shown {
            0 => output,
            1..=MAX_OUTPUT => &running.open,
            _ => "",
        };
        self.dim_lines(rest, usize::MAX)
    }

    /// The end of what a command or a test run printed, which is where the reason is.
    fn last_lines(&mut self, output: &str) -> String {
        let lines: Vec<&str> = output.trim_end().lines().collect();
        let from = lines.len().saturating_sub(MAX_FAILURE);
        if self.details || from == 0 {
            return self.dim_lines(output, usize::MAX);
        }
        let end = self.dim_lines(&lines[from..].join("\n"), MAX_FAILURE);
        self.shorten(output, from) + &end
    }

    fn check(&mut self, evidence: &Evidence) -> String {
        let paint = self.paint;
        let name = match evidence.rung {
            Rung::Syntax => "syntax",
            Rung::Format => "format",
            Rung::Lint => "lint",
            Rung::Diagnostics => "types",
            Rung::Test => "tests",
        };
        match evidence.status {
            // Said once: the project will not get a linter during the chat.
            Status::Skipped => {
                if self.told.insert(name) {
                    let line = format!("? {name} not checked, none set up here");
                    self.checks.push(paint.dim(&line));
                }
                String::new()
            }
            Status::Passed => {
                // So a later run with nothing to look at does not say that it is not set up.
                self.told.insert(name);
                self.checks.push(paint.green(&format!("✓ {name}")));
                String::new()
            }
            Status::Failed => {
                self.checks.push(paint.red(&format!("✗ {name} failed")));
                let mut out = self.close_words();
                out += &self.close_work();
                out += &match evidence.rung {
                    Rung::Test => self.last_lines(&evidence.output),
                    _ => self.dim_lines(&evidence.output, MAX_FAILURE),
                };
                out
            }
            other => {
                let why = match other {
                    Status::Unavailable if evidence.command.contains("varuna trust") => {
                        "this folder is not trusted"
                    }
                    Status::Unavailable => "tool missing",
                    Status::TimedOut => "took too long",
                    _ => "no clear result",
                };
                let line = paint.yellow(&format!("? {name} not checked, {why}"));
                self.checks.push(line);
                String::new()
            }
        }
    }

    fn helper(&mut self, agent: &str, event: &LiveEvent, now: Instant) -> String {
        self.join(agent, now);
        let Some(at) = self.team.iter().position(|(name, _)| same(name, agent)) else {
            return String::new();
        };
        let name = self.team[at].0.clone();
        let track = &mut self.team[at].1;
        if track.doing == STARTING {
            // The user may have been asked first, and that is not the agent's time.
            track.since = Some(now);
            track.doing.clear();
        }
        if !matches!(event, LiveEvent::TurnEnd | LiveEvent::Usage { .. }) {
            track.done = None;
        }
        let paint = self.paint;
        let told = |line: String| format!("{}  {line}", paint.accent(&name));
        match event {
            LiveEvent::Text { .. } => track.doing = "writing".into(),
            LiveEvent::Thinking { .. } => track.doing = "thinking".into(),
            LiveEvent::TurnEnd => {
                track.running.clear();
                track.done = track.since.map(|since| now - since);
            }
            LiveEvent::ToolStart { call } => self.start(Some(at), call, now),
            LiveEvent::ToolEnd { result } => {
                let running = track.end(&result.call_id);
                track.doing = "thinking".into();
                if let Some(running) = running
                    && result.outcome == Outcome::Success
                    && Kind::of(&running.call) == Kind::Change
                {
                    let what = self.headline(&running.call);
                    return self.work(&told(format!("± {what}{}", totals(paint, result))));
                }
            }
            LiveEvent::Checking { what } => track.doing.clone_from(what),
            LiveEvent::Notice { text } => {
                let line = told(paint.dim(&plain(text)));
                return self.work(&line);
            }
            LiveEvent::Recovery { action } => {
                let line = told(paint.yellow(&plain(action)));
                return self.work(&line);
            }
            LiveEvent::Error { message } => {
                let line = told(paint.red(&plain(message)));
                return self.work(&line);
            }
            _ => {}
        }
        String::new()
    }

    /// Give an agent its line. Events carry its name in the form that also names its branch.
    fn join(&mut self, name: &str, now: Instant) {
        if !self.team.iter().any(|(known, _)| same(known, name)) {
            let track = Track {
                doing: STARTING.into(),
                since: Some(now),
                ..Track::default()
            };
            self.team.push((plain(name), track));
        }
    }

    fn quietly(&mut self, what: &'static str) -> String {
        *self.lead.quiet.entry(what).or_default() += 1;
        String::new()
    }

    fn counts(&self) -> String {
        let count = |key: &str| self.lead.quiet.get(key).copied().unwrap_or(0);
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

    /// Write out the counted steps and the row of checks before anything else follows them.
    fn close_work(&mut self) -> String {
        let mut out = String::new();
        let counts = self.counts();
        if !counts.is_empty() {
            self.lead.quiet.clear();
            out += &self.indented(&self.paint.dim(&counts));
        }
        let mut row = String::new();
        for check in std::mem::take(&mut self.checks) {
            if !row.is_empty() && text::width(&row) + text::width(&check) + 4 > self.width {
                out += &self.indented(&std::mem::take(&mut row));
            }
            if !row.is_empty() {
                row += "  ";
            }
            row += &check;
        }
        if !row.is_empty() {
            out += &self.indented(&row);
        }
        out
    }

    fn close_thought(&mut self) -> String {
        let thought = std::mem::take(&mut self.thought);
        self.dim_lines(&thought, usize::MAX)
    }

    fn close_words(&mut self) -> String {
        let open = std::mem::take(&mut self.open);
        if open.trim().is_empty() {
            return String::new();
        }
        self.words(&open)
    }

    /// A line about the work, after anything counted before it.
    fn work(&mut self, line: &str) -> String {
        let mut out = self.close_work();
        out += &self.indented(line);
        out
    }

    fn indented(&mut self, line: &str) -> String {
        let gap = if self.after == After::Words && !self.spaced {
            "\n"
        } else {
            ""
        };
        self.after = After::Work;
        self.spaced = false;
        let room = self.width.saturating_sub(2);
        let mut out = gap.to_owned();
        for line in line.lines() {
            // A web address with a line break in it cannot be clicked or copied.
            let rows = if line.split(' ').any(|word| text::width(word) > room) {
                vec![line.to_owned()]
            } else {
                text::wrap(line, room, 2)
            };
            rows.iter().for_each(|row| out += &format!("  {row}\n"));
        }
        out
    }

    fn words(&mut self, line: &str) -> String {
        if line.is_empty() && self.spaced {
            return String::new();
        }
        let gap = if self.after == After::Work && !self.spaced && !line.is_empty() {
            "\n"
        } else {
            ""
        };
        self.after = After::Words;
        self.spaced = line.is_empty();
        let lines = self.markdown.line(line, self.paint, self.width);
        let lines: String = lines.iter().map(|l| format!("{l}\n")).collect();
        format!("{gap}{lines}")
    }

    fn dim_lines(&mut self, lines: &str, most: usize) -> String {
        let most = if self.details { usize::MAX } else { most };
        let all: Vec<&str> = lines.lines().filter(|l| !l.trim().is_empty()).collect();
        let mut out = String::new();
        for line in all.iter().take(most) {
            let line = self.fitted(line, lines);
            out += &format!("    {}\n", self.paint.dim(&line));
        }
        if all.len() > most {
            out += &self.shorten(&all.join("\n"), all.len() - most);
        }
        if !out.is_empty() {
            self.after = After::Work;
            self.spaced = false;
        }
        out
    }

    /// One line of `whole`, cut at the window's edge unless everything is wanted.
    fn fitted(&mut self, line: &str, whole: &str) -> String {
        let line = plain(line).replace('\t', "    ");
        let room = self.width.saturating_sub(4);
        if self.details || text::width(&line) <= room {
            return line;
        }
        self.hidden = plain(whole).replace('\t', "    ");
        text::cut(&line, room)
    }

    fn shorten(&mut self, whole: &str, left_out: usize) -> String {
        self.hidden = plain(whole).replace('\t', "    ");
        let more = format!("{left_out} more lines, ctrl-o shows them");
        format!("    {}\n", self.paint.dim(&more))
    }

    fn diff(&mut self, diff: &str, most: usize) -> String {
        let paint = self.paint;
        let lines: Vec<&str> = diff
            .lines()
            .filter(|l| !l.starts_with("---") && !l.starts_with("+++"))
            .collect();
        let mut out = String::new();
        for line in lines.iter().take(most) {
            let shown = self.fitted(line, diff);
            let shown = match line.as_bytes().first() {
                Some(b'+') => paint.green(&shown),
                Some(b'-') => paint.red(&shown),
                _ => paint.dim(&shown),
            };
            out += &format!("    {shown}\n");
        }
        if lines.len() > most {
            out += &self.shorten(&lines.join("\n"), lines.len() - most);
        }
        out
    }

    /// The one argument that says what a call is about, with paths as the user knows them.
    fn headline(&self, call: &ToolCall) -> String {
        let args = &call.arguments;
        let keys = [
            "file_path",
            "path",
            "command",
            "pattern",
            "query",
            "question",
            "url",
            "objective",
            "name",
        ];
        let main = keys.iter().find_map(|key| args.get(*key)?.as_str());
        let main = main.map(String::from).or_else(|| helpers(call));
        let main = main.unwrap_or_else(|| match args {
            // Another vendor's tool. Its first words say more than all its fields.
            Value::Object(fields) => {
                let mut texts = fields.values().filter_map(Value::as_str);
                texts.next().unwrap_or_default().into()
            }
            _ => String::new(),
        });
        let line = plain(main.lines().next().unwrap_or_default());
        let line = line.replace(&format!("{}/", self.root.display()), "");
        // Agents that work at the same time each have a copy of the project.
        let line = match line.strip_prefix(".varuna/worktrees/") {
            Some(copy) => copy.splitn(3, '/').nth(2).unwrap_or(copy).to_owned(),
            None => line,
        };
        text::cut(&line, self.width.saturating_sub(24).clamp(20, 100))
    }
}

/// Events name an agent by its branch: `claude:opus` works on `claude-opus`, and a long name is cut there.
fn same(a: &str, b: &str) -> bool {
    const BRANCH: usize = 36;
    let plain = |c: char| {
        if c.is_ascii_alphanumeric() {
            c.to_ascii_lowercase()
        } else {
            '-'
        }
    };
    let [a, b] = [a, b].map(|name| name.chars().map(plain).take(BRANCH));
    a.eq(b)
}

fn totals(paint: Paint, result: &ToolResult) -> String {
    let Some(diff) = &result.diff else {
        return String::new();
    };
    let count = |sign: char| {
        let head = sign.to_string().repeat(3);
        let lines = diff.lines();
        lines
            .filter(|l| l.starts_with(sign) && !l.starts_with(&head))
            .count()
    };
    format!(
        "  {} {}",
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
#[path = "view_tests.rs"]
mod tests;
