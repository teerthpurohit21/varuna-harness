//! What a turn looks like. Events go in; finished lines for the scrollback and the lines that are still
//! moving come out. No terminal here, so all of it can be tested.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::logo::{self, Colours, SMALL_WIDTH};
use super::markdown::Markdown;
use super::text;
use super::ui::{Paint, helpers, plain};
use crate::protocol::{LiveEvent, Outcome, ToolCall, ToolResult};
use crate::verify::{Evidence, Rung, Status};
use crate::workspace::without_root;

const MAX_DIFF: usize = 16;
const MAX_FAILURE: usize = 10;
/// Lines that say why a read, an edit or the like did not work.
const MAX_REASON: usize = 2;
/// Lines of the paragraph being written that stay on screen before it is finished.
const MAX_OPEN: usize = 8;
/// Lines of one command shown while it runs, with details on. A flood would bury everything else.
const MAX_OUTPUT: usize = 2_000;
/// Output without line breaks is shown in pieces of this size.
const MAX_LINE: usize = 16 << 10;
const STARTING: &str = "starting";
/// Everything in the chat keeps this much room on the left, for the marks.
pub const MARGIN: usize = 2;
/// The picture beside the work needs a window at least this large.
const ROOM: (usize, usize) = (50, 18);
const BUSY: [&str; 8] = [
    "rippling",
    "flowing",
    "bubbling",
    "drifting",
    "making waves",
    "swirling",
    "splashing",
    "diving deep",
];
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub struct View {
    paint: Paint,
    colours: Colours,
    width: usize,
    rows: usize,
    root: PathBuf,
    /// Who the words come from.
    speaker: String,
    /// The next words begin a new part of the reply, which gets the speaker's mark.
    fresh: bool,
    turns: usize,
    /// The user named who works, so every answer stands under its agent's name.
    named: bool,
    /// Show thinking, whole tool output and what helpers do.
    pub details: bool,
    /// The output goes to a file or a program. It gets the reply as it was written.
    pub raw: bool,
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
    /// Tokens of the conversation, and how many fit.
    pub context: Option<(u64, u64)>,
    started: Option<Instant>,
    /// What the user presses to stop the work.
    pub stop_key: &'static str,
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
    /// Its model cannot be reached, and it will be asked again.
    wait: Option<Wait>,
}

struct Wait {
    reason: String,
    until: Instant,
    attempt: u32,
}

struct Running {
    call: ToolCall,
    since: Instant,
    last: String,
    /// The line of output that is still being written.
    open: String,
    /// Lines of output already in the scrollback.
    shown: usize,
    /// The user was asked about it, so what it does is in the scrollback.
    asked: bool,
}

/// The bar on the left of what belongs to one step.
#[derive(Clone, Copy)]
enum Rail {
    Quiet,
    Failed,
}

impl Rail {
    fn tint(self, paint: Paint, sign: &str) -> String {
        match self {
            Self::Quiet => paint.dim(sign),
            Self::Failed => paint.red(sign),
        }
    }
}

impl Track {
    fn end(&mut self, id: &str) -> Option<Running> {
        let at = self.running.iter().position(|r| r.call.id == id)?;
        Some(self.running.remove(at))
    }

    /// Whether the reason is new, and so has to be written down.
    fn waits(&mut self, reason: &str, seconds: u64, attempt: u32, now: Instant) -> bool {
        let known = self.wait.as_ref().is_some_and(|w| w.reason == reason);
        self.wait = Some(Wait {
            reason: reason.into(),
            until: now.checked_add(Duration::from_secs(seconds)).unwrap_or(now),
            attempt,
        });
        !known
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
    pub fn new(paint: Paint, (width, rows): (usize, usize), root: &Path) -> Self {
        Self {
            paint,
            colours: paint.colours(),
            width,
            rows,
            root: root.into(),
            speaker: String::new(),
            fresh: true,
            turns: 0,
            named: false,
            details: false,
            raw: false,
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
            context: None,
            started: None,
            stop_key: "esc",
        }
    }

    pub fn resize(&mut self, (width, rows): (usize, usize)) {
        self.width = width;
        self.rows = rows;
    }

    pub fn begin(&mut self, now: Instant) {
        self.started = Some(now);
        self.lead = Track::default();
        self.team.clear();
        self.markdown = Markdown::default();
        self.after = After::Words;
        self.spoke = false;
        self.fresh = true;
        self.named = false;
        self.turns += 1;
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

    /// The user has answered the question about this call. Only now does it start, or it never does.
    pub fn answered(&mut self, call_id: &str, allowed: bool, now: Instant) {
        // The question was on the terminal, so a file knows nothing of it.
        let seen = !self.raw;
        let tracks = self.team.iter_mut().map(|(_, track)| track);
        for track in tracks.chain([&mut self.lead]) {
            // The question has said already that it was not allowed.
            track
                .running
                .retain(|r| allowed || !seen || r.call.id != call_id);
            let calls = track.running.iter_mut().filter(|r| r.call.id == call_id);
            calls.for_each(|running| {
                running.since = now;
                running.asked = seen;
            });
        }
        // The question stood between what came before and what follows.
        self.after = After::Work;
        self.spaced = false;
        self.fresh = true;
    }

    /// Who is being answered for, such as `claude`.
    pub fn speaker(&self) -> &str {
        self.speaker.split(':').next().unwrap_or_default()
    }

    /// A finished reply that did not arrive piece by piece.
    pub fn reply(&mut self, text: &str) -> String {
        let mut out = self.close_work();
        for line in text.trim().lines() {
            out += &self.words(line);
        }
        out
    }

    /// Write out whatever is still open, before something else is shown.
    pub fn pause(&mut self) -> String {
        self.close_thought() + &self.close_words() + &self.close_work()
    }

    /// Returns the last lines of the turn.
    pub fn end(&mut self) -> String {
        let out = self.pause();
        self.started = None;
        self.lead = Track::default();
        self.team.clear();
        out
    }

    /// The lines this event adds to the scrollback.
    pub fn event(&mut self, event: &LiveEvent, now: Instant) -> String {
        let paint = self.paint;
        if !matches!(event, LiveEvent::Waiting { .. } | LiveEvent::Agent { .. }) {
            self.lead.wait = None;
        }
        match event {
            LiveEvent::Text { text } => {
                let mut out = self.close_thought();
                out += &self.close_work();
                self.spoke = true;
                self.lead.doing = "writing".into();
                self.open += text;
                while let Some(end) = self.open.find('\n') {
                    let line: String = self.open.drain(..=end).collect();
                    out += &self.words(&line);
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
                self.thoughts(&lines)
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
                if !self.details || lines.is_empty() || running.shown > MAX_OUTPUT {
                    return String::new();
                }
                let first = running.shown == 0;
                running.shown += lines.lines().count();
                let full = running.shown > MAX_OUTPUT;
                let call = running.call.clone();
                let mut out = String::new();
                if first {
                    out += &self.open_frame(Rail::Quiet, &self.head(&call));
                }
                let lines = match full {
                    true => "the rest of this output is not shown here",
                    false => &lines,
                };
                out + &self.body(Rail::Quiet, lines, usize::MAX).0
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
                // The chat shows the model all the time, and `run` tells about the variable itself.
                _ if trigger == "default" || trigger.starts_with("env:") => {
                    self.speaker = plain(backend);
                    String::new()
                }
                "named_by_user" => {
                    self.named = true;
                    backend.split(" + ").for_each(|name| self.join(name, now));
                    String::new()
                }
                "verify_failure" => {
                    let line = format!(
                        "↑ stronger model: {}, because the checks kept failing",
                        plain(backend)
                    );
                    self.remark(&paint.yellow(&line))
                }
                // Not a stronger model, so no arrow.
                _ => {
                    let line = format!(
                        "now using {}, the other one is not answering",
                        plain(backend)
                    );
                    self.remark(&paint.yellow(&line))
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
            LiveEvent::Recovery { action } => self.remark(&paint.yellow(&plain(action))),
            LiveEvent::Notice { text } => self.remark(&paint.dim(&plain(text))),
            LiveEvent::Error { message } => self.remark(&paint.red(&plain(message))),
            LiveEvent::Agent { agent, event } => self.helper(agent, event, now),
            // The answer or the table at the end gives the reason.
            LiveEvent::Task { id, state } => {
                let fine = ["Merged", "NoChange"].contains(&state.as_str());
                if let Some((_, track)) = self.team.iter_mut().find(|(name, _)| same(name, id)) {
                    track.failed = !fine && !state.starts_with("started");
                }
                if !self.details {
                    return String::new();
                }
                let name = plain(id);
                let state = paint.dim(&plain(state));
                self.work(&format!("{}  {state}", paint.agent(&name, &name)))
            }
            LiveEvent::Context { used, window } => {
                self.context = Some((*used, *window));
                String::new()
            }
            LiveEvent::Waiting {
                reason,
                seconds,
                attempt,
            } => match self.lead.waits(reason, *seconds, *attempt, now) {
                true => self.remark(&paint.yellow(&plain(reason))),
                false => String::new(),
            },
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
            let inner = width - width.min(MARGIN);
            // Only the end is shown, and working through a whole long line for each picture is slow.
            let mut from = self.open.len().saturating_sub(MAX_OPEN * width * 4);
            while !self.open.is_char_boundary(from) {
                from += 1;
            }
            let open = markdown.line(&self.open[from..], paint, inner);
            let skip = open.len().saturating_sub(MAX_OPEN);
            let open = open.iter().enumerate().skip(skip);
            lines.extend(open.map(|(n, line)| {
                let mark = self.mark(self.fresh && n == 0);
                format!("{mark}{line}")
            }));
        }
        let Some(started) = self.started else {
            return lines;
        };
        lines.push(String::new());
        let wide = self.team.iter().map(|(name, _)| text::width(name)).max();
        let wide = wide.unwrap_or(0).min(width / 2);
        for (at, (name, track)) in self.team.iter().enumerate() {
            let branch = if at + 1 < self.team.len() {
                "├"
            } else {
                "╰"
            };
            let doing = match track.done {
                Some(_) if track.failed => "failed".into(),
                Some(_) => "done".into(),
                None => self.doing(track, now),
            };
            let time = track.done.or(track.since.map(|s| now - s));
            let time = clock(time.unwrap_or_default());
            let name = text::pad(name, wide);
            let room = width.saturating_sub(text::width(&name) + time.len() + 8);
            let doing = text::cut(&doing, room);
            let name = if track.done.is_some() {
                paint.dim(&name)
            } else {
                paint.agent(&name, &name)
            };
            lines.push(format!(
                "  {} {name}  {}  {}",
                paint.dim(branch),
                paint.dim(&doing),
                paint.dim(&time)
            ));
        }
        lines.extend(self.busy(started, now, width));
        lines.iter().map(|l| text::cut(l, width)).collect()
    }

    /// What is going on, beside the small picture where there is room for it.
    fn busy(&self, started: Instant, now: Instant, width: usize) -> Vec<String> {
        let paint = self.paint;
        let time = now - started;
        let verb = paint.ripple(&format!("{}…", BUSY[self.turns % BUSY.len()]), time);
        let clock = paint.dim(&format!("{}   {} stops", clock(time), self.stop_key));
        let parts = [self.doing(&self.lead, now), self.counts()];
        let parts: Vec<String> = parts.into_iter().filter(|p| !p.is_empty()).collect();
        let doing = parts.join(" · ");
        if self.colours == Colours::Few || width < ROOM.0 || self.rows < ROOM.1 {
            let at = usize::try_from(time.as_millis() / 100).unwrap_or(0);
            let mark = paint.accent(SPINNER[at % SPINNER.len()]);
            let used = text::width(&verb) + text::width(&clock) + 8;
            let doing = text::cut(&doing, width.saturating_sub(used));
            return vec![format!("{mark} {verb}  {}  {clock}", paint.dim(&doing))];
        }
        let room = width.saturating_sub(SMALL_WIDTH + MARGIN + 3);
        let beside = [
            String::new(),
            format!("{verb}  {clock}"),
            paint.dim(&text::cut(&doing, room)),
        ];
        let picture = logo::small(self.colours, time);
        let lines = picture.iter().zip(beside);
        lines
            .map(|(picture, text)| format!("{}{picture}  {text}", " ".repeat(MARGIN)))
            .collect()
    }

    /// The left edge of a line of the reply.
    fn mark(&self, first: bool) -> String {
        match first {
            true => format!("{} ", self.paint.agent(&self.speaker, "●")),
            false => " ".repeat(MARGIN),
        }
    }

    fn doing(&self, track: &Track, now: Instant) -> String {
        if let Some(wait) = &track.wait {
            // Rounded up, as the seconds were when they were sent.
            let left = wait.until.saturating_duration_since(now).as_millis();
            let left = Duration::from_secs(u64::try_from(left.div_ceil(1_000)).unwrap_or(0));
            let when = match left.is_zero() {
                true => "now".into(),
                false => format!("in {}", clock(left)),
            };
            return format!("trying again {when} · attempt {}", wait.attempt);
        }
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
            asked: false,
        });
    }

    fn finished(&mut self, running: &Running, result: &ToolResult, now: Instant) -> String {
        let paint = self.paint;
        let head = self.head(&running.call);
        let time = took(now - running.since);
        let kind = Kind::of(&running.call);
        if result.outcome == Outcome::Success {
            return match kind {
                Kind::Read => self.quietly("read"),
                Kind::Search => self.quietly("searched"),
                Kind::Other => self.quietly("other"),
                Kind::Team => String::new(),
                // The question has shown it, and said yes.
                Kind::Change if running.asked => String::new(),
                Kind::Change => self.change(&head, result),
                Kind::Run if self.details => self.output(running, result, &paint.dim(&time)),
                Kind::Run => self.work(&joined(&[&head, &paint.dim(&time)])),
            };
        }
        let how = match result.outcome {
            // It never ran, so the time is only how long the user took to say so.
            Outcome::Denied => "not allowed".into(),
            Outcome::Cancelled => format!("stopped {time}"),
            _ => format!("failed {time}"),
        };
        self.output(running, result, &paint.red(&how))
    }

    /// What a step printed, between what it was and how it ended.
    fn output(&mut self, running: &Running, result: &ToolResult, foot: &str) -> String {
        let paint = self.paint;
        let kind = Kind::of(&running.call);
        let head = self.head(&running.call);
        let rail = match result.outcome {
            Outcome::Success => Rail::Quiet,
            _ => Rail::Failed,
        };
        // Only Varuna's own commands send their output while they run.
        if running.shown > 0 {
            let rest = match running.shown {
                ..=MAX_OUTPUT => running.open.as_str(),
                _ => "",
            };
            let rest = self.body(rail, rest, usize::MAX).0;
            return rest + &self.close_frame(rail, foot);
        }
        let content = result.content.trim_end();
        if content.is_empty() {
            return self.work(&joined(&[&head, foot]));
        }
        let short = joined(&[&head, foot, &paint.dim(&plain(content))]);
        if kind != Kind::Run && !content.contains('\n') && text::width(&short) + MARGIN < self.width
        {
            return self.work(&short);
        }
        let out = self.open_frame(rail, &head);
        // The reason stands at the end of what a command printed, and at the start of anything else.
        let (body, more) = match kind {
            Kind::Run => self.ending(rail, content),
            _ => self.body(rail, content, MAX_REASON),
        };
        out + &body + &self.close_frame(rail, &joined(&[foot, &more]))
    }

    /// The end of what a command or a test run printed, and a word on what was left out before it.
    fn ending(&mut self, rail: Rail, output: &str) -> (String, String) {
        let lines: Vec<&str> = output.trim_end().lines().collect();
        let from = lines.len().saturating_sub(MAX_FAILURE);
        if self.details || from == 0 {
            return self.body(rail, output, usize::MAX);
        }
        let end = self.body(rail, &lines[from..].join("\n"), MAX_FAILURE).0;
        (end, self.shorten(output, from))
    }

    fn change(&mut self, head: &str, result: &ToolResult) -> String {
        let paint = self.paint;
        let Some(diff) = &result.diff else {
            return self.work(head);
        };
        let totals = totals(paint, diff);
        let mut hunks = 0;
        let lines = changed_lines(diff).filter(|line| {
            let hunk = line.starts_with("@@");
            hunks += usize::from(hunk);
            // Where it is matters only between two places.
            !(hunk && hunks == 1)
        });
        let lines: Vec<&str> = lines.collect();
        let most = if self.details { usize::MAX } else { MAX_DIFF };
        let mut out = self.open_frame(Rail::Quiet, head);
        for line in lines.iter().take(most) {
            let shown = self.fitted(line, diff);
            out += &self.railed(
                Rail::Quiet,
                &match line.as_bytes().first() {
                    Some(b'+') => paint.green(&shown),
                    Some(b'-') => paint.red(&shown),
                    Some(b'@') => paint.dim("⋮"),
                    _ => paint.dim(&shown),
                },
            );
        }
        let more = match lines.len().saturating_sub(most) {
            0 => String::new(),
            left_out => self.shorten(&lines.join("\n"), left_out),
        };
        out + &self.close_frame(Rail::Quiet, &joined(&[&totals, &more]))
    }

    /// The first line of something with a body. The bar down its left side ends with `close_frame`.
    fn open_frame(&mut self, rail: Rail, head: &str) -> String {
        let out = self.close_work();
        let line = self.indented(head);
        // The mark of the frame stands in the margin, so its words line up with everything else.
        let at = line.len() - line.trim_start_matches('\n').len();
        let (gap, line) = line.split_at(at);
        let line = line.strip_prefix(' ').unwrap_or(line);
        format!("{out}{gap}{}{line}", rail.tint(self.paint, "╭"))
    }

    fn close_frame(&mut self, rail: Rail, foot: &str) -> String {
        format!("{} {foot}\n", rail.tint(self.paint, "╰"))
    }

    fn railed(&self, rail: Rail, line: &str) -> String {
        format!("{} {line}\n", rail.tint(self.paint, "│"))
    }

    /// Lines inside a frame, and a word on what was left out after them.
    fn body(&mut self, rail: Rail, lines: &str, most: usize) -> (String, String) {
        let most = if self.details { usize::MAX } else { most };
        let all: Vec<&str> = lines.lines().filter(|l| !l.trim().is_empty()).collect();
        let mut out = String::new();
        for line in all.iter().take(most) {
            let line = self.fitted(line, lines);
            out += &self.railed(rail, &self.paint.dim(&line));
        }
        let more = match all.len().saturating_sub(most) {
            0 => String::new(),
            left_out => self.shorten(&all.join("\n"), left_out),
        };
        (out, more)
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
            // As `Evidence::rejects` has it.
            Status::Failed | Status::TimedOut | Status::Signalled => {
                let how = match evidence.status {
                    Status::TimedOut => "took too long",
                    Status::Signalled => "crashed",
                    _ => "failed",
                };
                let mut out = self.close_words();
                out += &self.close_work();
                out += &self.open_frame(Rail::Failed, &paint.red(&format!("✗ {name} {how}")));
                let (body, more) = match evidence.rung {
                    Rung::Test => self.ending(Rail::Failed, &evidence.output),
                    _ => self.body(Rail::Failed, &evidence.output, MAX_FAILURE),
                };
                let command = paint.dim(&plain(&evidence.command));
                out + &body + &self.close_frame(Rail::Failed, &joined(&[&command, &more]))
            }
            other => {
                let why = match other {
                    Status::Unavailable if evidence.command.contains("varuna trust") => {
                        "this folder is not trusted"
                    }
                    Status::Unavailable => "tool missing",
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
        if !matches!(event, LiveEvent::Waiting { .. }) {
            track.wait = None;
        }
        let paint = self.paint;
        let told = |line: String| format!("{}  {line}", paint.agent(&name, &name));
        match event {
            LiveEvent::Waiting {
                reason,
                seconds,
                attempt,
            } => {
                if track.waits(reason, *seconds, *attempt, now) {
                    let line = told(paint.yellow(&plain(reason)));
                    return self.work(&line);
                }
            }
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
                let fine = result.outcome == Outcome::Success;
                if let Some(running) = running
                    && (self.details || fine && Kind::of(&running.call) == Kind::Change)
                {
                    let totals = result.diff.as_ref().map(|diff| totals(paint, diff));
                    let reason = result.content.lines().next().filter(|_| !fine);
                    let line = joined(&[
                        &self.head(&running.call),
                        &totals.unwrap_or_default(),
                        &paint.red(&plain(reason.unwrap_or_default())),
                    ]);
                    return self.work(&told(line));
                }
            }
            LiveEvent::Checking { what } => track.doing.clone_from(what),
            LiveEvent::Verify { evidence } if self.details && evidence.status == Status::Failed => {
                let line = told(paint.red("checks failed"));
                return self.work(&line) + &self.check(evidence);
            }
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
        self.thoughts(&thought)
    }

    fn close_words(&mut self) -> String {
        let open = std::mem::take(&mut self.open);
        if open.trim().is_empty() {
            return String::new();
        }
        self.words(&open)
    }

    /// A line from Varuna itself, below what was said before it.
    fn remark(&mut self, line: &str) -> String {
        self.close_words() + &self.work(line)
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
        self.fresh = true;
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
        if self.raw {
            let gap = if self.after == After::Work { "\n" } else { "" };
            self.after = After::Words;
            self.spaced = false;
            return format!("{gap}{}\n", plain(line.trim_end_matches(['\r', '\n'])));
        }
        let line = line.trim_end();
        if line.is_empty() && self.spaced {
            return String::new();
        }
        // The answers of a team come one after the other, each under its agent's name.
        let heading = line.strip_prefix("## ").filter(|_| self.named);
        if let Some(name) = heading.filter(|name| self.team.iter().any(|(n, _)| same(n, name))) {
            let gap = if self.spaced { "" } else { "\n" };
            self.speaker = plain(name);
            self.spaced = false;
            self.fresh = false;
            self.after = After::Words;
            let name = self.paint.agent(&self.speaker, &self.speaker);
            return format!("{gap}{}{name}\n", self.mark(true));
        }
        let gap = if self.after == After::Work && !self.spaced && !line.is_empty() {
            "\n"
        } else {
            ""
        };
        self.after = After::Words;
        self.spaced = line.is_empty();
        if line.is_empty() {
            return "\n".into();
        }
        let room = self.width.saturating_sub(MARGIN);
        let lines = self.markdown.line(line, self.paint, room);
        let mut out = gap.to_owned();
        for line in lines {
            let first = std::mem::take(&mut self.fresh);
            out += &format!("{}{line}\n", self.mark(first));
        }
        out
    }

    fn thoughts(&mut self, lines: &str) -> String {
        let mut out = String::new();
        for line in lines.lines().filter(|l| !l.trim().is_empty()) {
            let line = self.fitted(line, lines);
            out += &format!("    {}\n", self.paint.dim(&line));
        }
        if !out.is_empty() {
            self.after = After::Work;
            self.spaced = false;
            self.fresh = true;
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
        self.paint.dim(&more)
    }

    /// What a step is: `$ ls`, `± a.rs` or `read a.rs`.
    fn head(&self, call: &ToolCall) -> String {
        let what = self.headline(call);
        match Kind::of(call) {
            Kind::Run => format!("$ {what}"),
            Kind::Change => format!("± {what}"),
            _ => format!("{} {what}", plain(&call.name).to_lowercase()),
        }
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
        let line = without_root(&line, &self.root);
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

/// A diff without the two lines that name the file. A removed `-- x` looks the same further down.
fn changed_lines(diff: &str) -> impl Iterator<Item = &str> {
    diff.lines().skip(match diff.starts_with("--- ") {
        true => 2,
        false => 0,
    })
}

fn totals(paint: Paint, diff: &str) -> String {
    let count = |sign: char| changed_lines(diff).filter(|l| l.starts_with(sign)).count();
    format!(
        "{} {}",
        paint.green(&format!("+{}", count('+'))),
        paint.red(&format!("-{}", count('-')))
    )
}

/// The parts that are not empty, with some room between them.
fn joined(parts: &[&str]) -> String {
    let parts = parts.iter().filter(|part| !part.is_empty());
    parts.copied().collect::<Vec<_>>().join("  ")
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
