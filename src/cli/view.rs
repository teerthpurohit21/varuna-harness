//! What a turn looks like. Events go in, and lines for the conversation come out. No terminal and no
//! window here, so all of it can be tested.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::Value;

use super::attach;
use super::line::{Line, Lines};
use super::logo::{self, Colours, SMALL_WIDTH};
use super::reply::{MARGIN, Reply};
use super::step::{Kind, Running, Track, Wait, changed_lines, clock, took, totals};
use super::team::Team;
use super::text::{self, Fit};
use super::todo::Todos;
use super::ui::{Paint, helpers, plain};
use crate::engine::is_own;
use crate::protocol::{Attachment, LiveEvent, Outcome, ToolCall, ToolResult};
use crate::swarm::TaskState;
use crate::verify::{Evidence, Rung, Status, failed_tests};
use crate::workspace::without_root;

const MAX_DIFF: usize = 16;
/// Stands between two places of a file that changed.
const BETWEEN: &str = "⋮";
const MAX_FAILURE: usize = 10;
/// Lines that say why a read, an edit or the like did not work.
const MAX_REASON: usize = 2;
/// Rows of what is being written that stay below the finished lines of a terminal without a window.
const MAX_OPEN: usize = 8;
/// Lines of one command shown while it runs, with details on. A flood would bury everything else.
const MAX_OUTPUT: usize = 2_000;
/// Output without line breaks is shown in pieces of this size.
const MAX_LINE: usize = 16 << 10;
/// Columns of one line of output or of a change, before the rest is left for ctrl-o. One line of a
/// packed file can fill many windows.
const MAX_WIDE: usize = 400;
/// Columns of a step that is still told on one line.
const ONE_LINE: usize = 100;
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
    pub(super) colours: Colours,
    root: PathBuf,
    /// Who the words come from.
    speaker: String,
    turns: usize,
    /// Show thinking, whole tool output and what helpers do.
    pub details: bool,
    /// The output goes to a file or a program. It gets the reply as it was written.
    pub raw: bool,
    reply: Reply,
    /// The line of the reply that is still being written.
    open: String,
    thought: String,
    lead: Track,
    pub team: Team,
    pub todos: Todos,
    checks: Vec<String>,
    /// Checks this project does not have, already mentioned.
    told: HashSet<&'static str>,
    /// Checks that the project has not set up, until the end of the turn names them.
    missing: Vec<&'static str>,
    /// A check has run in this turn.
    checked: bool,
    unchecked: bool,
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

impl View {
    pub fn new(paint: Paint, root: &Path) -> Self {
        Self {
            paint,
            colours: paint.colours(),
            root: root.into(),
            speaker: String::new(),
            turns: 0,
            details: false,
            raw: false,
            reply: Reply::default(),
            open: String::new(),
            thought: String::new(),
            lead: Track::default(),
            team: Team::default(),
            todos: Todos::default(),
            checks: Vec::new(),
            told: HashSet::new(),
            missing: Vec::new(),
            checked: false,
            unchecked: false,
            hidden: String::new(),
            spoke: false,
            context: None,
            started: None,
            stop_key: "esc",
        }
    }

    /// The view of one agent of a team.
    pub fn of_member(name: &str, paint: Paint, root: &Path) -> Self {
        Self {
            speaker: name.into(),
            ..Self::new(paint, root)
        }
    }

    pub fn paint(&self) -> Paint {
        self.paint
    }

    pub fn begin(&mut self, now: Instant) {
        self.started = Some(now);
        self.lead = Track::default();
        self.team.begin();
        self.todos.begin();
        // Until it is known who answers, whatever is asked comes from Varuna.
        self.speaker.clear();
        self.next_reply();
        self.spoke = false;
        self.turns += 1;
    }

    /// The next words begin an answer of their own.
    pub fn next_reply(&mut self) {
        self.reply.begin();
    }

    /// Something was shown that did not come from here.
    pub fn shown(&mut self, line: &Line) {
        self.reply.shown(line.ends_open());
    }

    /// The same for something about the work, such as a question and its answer.
    pub fn stepped(&mut self) {
        self.reply.work();
    }

    /// The conversation begins anew. What the project has not set up is known still.
    pub fn clear(&mut self) {
        self.reply = Reply::default();
        self.team = Team::default();
        self.todos = Todos::default();
        self.hidden.clear();
        self.context = None;
    }

    /// The sections of a team are the last thing in the conversation now.
    pub fn team_shown(&mut self) {
        self.reply.apart();
    }

    pub fn spoke(&self) -> bool {
        self.spoke
    }

    /// Switch between the short form and everything. Turning it on also shows what was shortened last.
    pub fn toggle_details(&mut self) -> Lines {
        self.details = !self.details;
        let details = self.details;
        self.team
            .iter_mut()
            .for_each(|member| member.view.details = details);
        if !details {
            return Lines::new();
        }
        let hidden = std::mem::take(&mut self.hidden);
        let lines = hidden.lines().map(|line| self.aside(line));
        lines.collect()
    }

    /// The user has answered the question of `who` about this call. Only now does it start, or it never
    /// does. Agents number their calls themselves, so the number alone can be of another one.
    pub fn answered(&mut self, who: Option<&str>, call_id: &str, allowed: bool, now: Instant) {
        // The question stood between what came before and what follows.
        self.reply.work();
        let member = who.and_then(|who| self.team.find(who));
        if let Some(member) = member.and_then(|at| self.team.get_mut(at)) {
            // The question was not on its page.
            return member.view.lead.restart(call_id, now, false);
        }
        // The question was on the terminal, so a file knows nothing of it.
        let seen = !self.raw;
        // The question has said already that it was not allowed.
        self.lead
            .running
            .retain(|r| allowed || !seen || r.call.id != call_id);
        self.lead.restart(call_id, now, seen);
    }

    /// This step of `who` has waited until now, and its question is not in view.
    pub fn waited(&mut self, who: Option<&str>, call_id: &str, now: Instant) {
        let member = who.and_then(|who| self.team.find(who));
        let track = match member.and_then(|at| self.team.get_mut(at)) {
            Some(member) => &mut member.view.lead,
            None => &mut self.lead,
        };
        track.restart(call_id, now, false);
    }

    /// The name of whoever asks. `None` is the one that leads the turn.
    pub fn asker<'a>(&'a self, who: Option<&'a str>) -> &'a str {
        match (who, self.speaker.as_str()) {
            (Some(who), _) => who,
            (None, "") => "varuna",
            (None, speaker) => speaker,
        }
    }

    /// A finished reply that did not arrive piece by piece.
    pub fn reply(&mut self, text: &str) -> Lines {
        let mut out = self.pause();
        for line in text.trim().lines() {
            out.extend(self.words(line));
        }
        out.extend(self.reply.close(&self.mark(), self.paint));
        out
    }

    /// Write out whatever is still open, before something else is shown.
    pub fn pause(&mut self) -> Lines {
        [self.close_thought(), self.close_words(), self.close_work()].concat()
    }

    /// Returns the last lines of the turn. A step that has not ended was stopped with it.
    pub fn end(&mut self, now: Instant) -> Lines {
        self.name_missing();
        let mut out = self.pause();
        for running in std::mem::take(&mut self.lead.running) {
            let result = ToolResult::unfinished(running.call.id.clone());
            out.extend(self.finished(&running, &result, now));
        }
        self.team.end(now);
        self.started = None;
        self.lead = Track::default();
        out
    }

    /// Whether this is about one agent of a team, which joins it now if it had not been named before.
    pub fn meet(&mut self, event: &LiveEvent, now: Instant) -> bool {
        let Some(agent) = event.member() else {
            return false;
        };
        self.join(agent, now);
        true
    }

    /// The final answer of one agent of the team, and which one that is.
    pub fn answer(&mut self, agent: &str, text: &str, now: Instant) -> (usize, Lines) {
        let at = self.join(agent, now);
        self.spoke = true;
        let member = self.team.get_mut(at);
        let lines = member.map(|member| member.answer(text, self.paint, now));
        (at, lines.unwrap_or_default())
    }

    /// The lines this event adds to the conversation.
    pub fn event(&mut self, event: &LiveEvent, now: Instant) -> Lines {
        let paint = self.paint;
        if event.member().is_none() && !matches!(event, LiveEvent::Waiting { .. }) {
            self.lead.wait = None;
        }
        match event {
            LiveEvent::Text { text } => {
                let mut out = self.close_steps();
                self.spoke = true;
                self.lead.doing = "writing".into();
                self.open += text;
                while let Some(end) = self.open.find('\n') {
                    let line: String = self.open.drain(..=end).collect();
                    out.extend(self.words(&line));
                }
                if self.open.len() > MAX_LINE {
                    let line = std::mem::take(&mut self.open);
                    out.extend(self.words(&line));
                }
                out
            }
            LiveEvent::Thinking { text } => {
                self.lead.doing = "thinking".into();
                if !self.details {
                    return Lines::new();
                }
                self.thought += text;
                let Some(end) = self.thought.rfind('\n') else {
                    return Lines::new();
                };
                let lines: String = self.thought.drain(..=end).collect();
                self.thoughts(&lines)
            }
            LiveEvent::ToolStart { call } => {
                let out = self.close_message();
                self.start(call, now);
                out
            }
            LiveEvent::ToolOutput { call_id, chunk } => self.printed(call_id, chunk),
            LiveEvent::ToolEnd { result } => {
                let running = self.lead.end(&result.call_id);
                self.lead.doing.clear();
                match running {
                    Some(running) => self.finished(&running, result, now),
                    None => Lines::new(),
                }
            }
            LiveEvent::Routing {
                backend, trigger, ..
            } => self.routed(&plain(backend), trigger, now),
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
            LiveEvent::Waiting {
                reason,
                seconds,
                attempt,
            } => {
                let told = self.lead.waits_for(reason);
                self.lead.wait = Some(Wait::new(reason, *seconds, *attempt, now));
                match told {
                    true => Lines::new(),
                    false => self.remark(&self.unreached(reason)),
                }
            }
            LiveEvent::Notice { text } => self.remark(&paint.dim(&plain(text))),
            LiveEvent::Error { message } => self.remark(&paint.red(&plain(message))),
            LiveEvent::Message { text, files, .. } => {
                let (before, said) = self.heard(text, files);
                before.into_iter().chain(said).collect()
            }
            LiveEvent::Agent { agent, event } => self.helper(agent, event, now),
            LiveEvent::Answer { agent, text } => {
                let before = self.pause();
                let (at, _) = self.answer(agent, text, now);
                [before, self.named(at, text)].concat()
            }
            // The answer or the table at the end gives the reason.
            LiveEvent::Task { id, state } => {
                let at = self.team.find(id);
                let member = at.and_then(|at| self.team.get_mut(at));
                let name = member.map(|member| {
                    member.became(state, now);
                    member.name.clone()
                });
                if !self.details {
                    return Lines::new();
                }
                let name = name.unwrap_or_else(|| plain(id));
                let state = paint.dim(&plain(TaskState::told_of(state)));
                self.work(&format!("{}  {state}", paint.agent(&name, &name)))
            }
            LiveEvent::Context { used, window } => {
                self.context = Some((*used, *window));
                Lines::new()
            }
            LiveEvent::Usage { .. } | LiveEvent::TurnEnd => Lines::new(),
        }
    }

    /// What is still being written, as it will look when it is finished.
    pub fn open(&self) -> Lines {
        if self.raw {
            return Lines::new();
        }
        self.reply.unfinished(&self.open, &self.mark(), self.paint)
    }

    /// Everything that still moves, in the last rows of a terminal that keeps the finished lines itself.
    pub fn live(&self, now: Instant, (columns, rows): (usize, usize)) -> Vec<String> {
        // The screen keeps the last column free.
        let width = columns.saturating_sub(1);
        let fit = Fit {
            room: width,
            edge: None,
        };
        let open = self.open();
        let open: Vec<_> = open.iter().flat_map(|l| l.rows(self.paint, fit)).collect();
        let skip = open.len().saturating_sub(MAX_OPEN);
        let rest = self.team.working(self.paint, width, rows / 2);
        let texts = open.into_iter().skip(skip).chain(rest).map(|row| row.text);
        let mut lines: Vec<String> = texts.collect();
        if self.started.is_some() {
            lines.push(String::new());
            let most = self.todos.most(true, rows);
            lines.extend(self.todos.rows(self.paint, width, most, ""));
            lines.extend(self.team.roster(self.paint, width, now, None));
            lines.extend(self.busy(now, (width, rows)));
        }
        lines.iter().map(|l| text::cut(l, width)).collect()
    }

    /// What is going on, beside the small picture where there is room for it.
    pub fn busy(&self, now: Instant, (width, rows): (usize, usize)) -> Vec<String> {
        let Some(started) = self.started else {
            return Vec::new();
        };
        let time = now - started;
        let paint = self.paint;
        let verb = paint.ripple(&format!("{}…", BUSY[self.turns % BUSY.len()]), time);
        let clock = paint.dim(&format!("{}   {} stops", clock(time), self.stop_key));
        let parts = [self.doing(now), self.lead.counts()];
        let parts: Vec<String> = parts.into_iter().filter(|p| !p.is_empty()).collect();
        let doing = parts.join(" · ");
        if self.colours == Colours::Few || width < ROOM.0 || rows < ROOM.1 {
            let at = usize::try_from(time.as_millis() / 100).unwrap_or(0);
            let mark = paint.accent(SPINNER[at % SPINNER.len()]);
            let used = text::width(&verb) + text::width(&clock) + 8;
            let doing = text::cut(&doing, width.saturating_sub(used));
            let line = format!("{mark} {verb}  {}  {clock}", paint.dim(&doing));
            return vec![text::cut(&line, width)];
        }
        let room = width.saturating_sub(SMALL_WIDTH + MARGIN.len() + 3);
        let beside = [
            String::new(),
            format!("{verb}  {clock}"),
            paint.dim(&text::cut(&doing, room)),
        ];
        let picture = logo::small(self.colours, time);
        let lines = picture.iter().zip(beside);
        lines
            .map(|(picture, text)| format!("{MARGIN}{picture}  {text}"))
            .collect()
    }

    /// What stands before the first words of whoever speaks.
    fn mark(&self) -> String {
        format!("{} ", self.paint.agent(&self.speaker, "●"))
    }

    pub fn doing(&self, now: Instant) -> String {
        if let Some(wait) = &self.lead.wait {
            return wait.doing(now);
        }
        let Some(running) = self.lead.running.last() else {
            return self.lead.doing.clone();
        };
        let what = self.headline(&running.call);
        let more = match self.lead.running.len() {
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

    fn start(&mut self, call: &ToolCall, now: Instant) {
        if Kind::of(call) == Kind::Team
            && let Some(names) = helpers(call)
        {
            for name in names.split(", ") {
                self.join(name, now);
            }
        }
        self.lead.running.push(Running::new(call, now));
    }

    fn routed(&mut self, backend: &str, trigger: &str, now: Instant) -> Lines {
        let line = match trigger {
            // The name of the model is in view all the time, and `run` tells about the variable itself.
            _ if ["default", "named_for_this_turn"].contains(&trigger)
                || trigger.starts_with("env:") =>
            {
                self.speaker = backend.into();
                return Lines::new();
            }
            "named_by_user" => {
                for name in backend.split(" + ") {
                    let at = self.join(name, now);
                    if let Some(member) = self.team.get_mut(at) {
                        member.named = true;
                    }
                }
                return Lines::new();
            }
            "verify_failure" => {
                format!("↑ stronger model: {backend}, because the checks kept failing")
            }
            // Not a stronger model, so no arrow.
            _ => format!("now using {backend}, the other one is not answering"),
        };
        self.remark(&self.paint.yellow(&line))
    }

    /// The user's own words, at the place where whoever works has read them, and what was still to be
    /// shown before them.
    pub fn heard(&mut self, message: &str, files: &[Attachment]) -> (Lines, Lines) {
        let before = self.pause();
        let gap = self.reply.apart().then(Line::blank);
        let message = Line::message(message);
        self.shown(&message);
        self.next_reply();
        let said = gap.into_iter().chain([message]);
        (
            before,
            said.chain(attach::lines(self.paint, files)).collect(),
        )
    }

    /// Why a model is not answering. Without a live row this has to say that it goes on by itself.
    fn unreached(&self, reason: &str) -> String {
        let goes_on = if self.raw { "; trying again" } else { "" };
        self.paint.yellow(&format!("{}{goes_on}", plain(reason)))
    }

    /// A piece of what a command prints while it runs.
    fn printed(&mut self, call_id: &str, chunk: &str) -> Lines {
        let mut running = self.lead.running.iter_mut();
        let Some(running) = running.find(|r| r.call.id == call_id) else {
            return Lines::new();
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
        let wanted = self.details || is_own(&running.call);
        if !wanted || lines.is_empty() || running.shown > MAX_OUTPUT {
            return Lines::new();
        }
        let first = running.shown == 0;
        running.shown += lines.lines().count();
        let full = running.shown > MAX_OUTPUT;
        let call = running.call.clone();
        let mut out = Lines::new();
        if first {
            out.extend(self.open_frame(Rail::Quiet, &self.head(&call)));
        }
        let lines = match full {
            true => "the rest of this output is not shown here",
            false => &lines,
        };
        out.extend(self.body(Rail::Quiet, lines, usize::MAX).0);
        out
    }

    fn finished(&mut self, running: &Running, result: &ToolResult, now: Instant) -> Lines {
        let paint = self.paint;
        let head = self.head(&running.call);
        let time = match result.data["background"].as_str() {
            Some(name) => format!("goes on in the background as {}", plain(name)),
            None => took(now - running.since),
        };
        let kind = Kind::of(&running.call);
        if result.outcome == Outcome::Success {
            return match kind {
                _ if !result.attachments.is_empty() => self.saw(&head, &result.attachments),
                Kind::Read => self.quietly("read"),
                Kind::Search => self.quietly("searched"),
                Kind::Other => self.quietly("other"),
                Kind::Team => Lines::new(),
                Kind::Todo => self.planned(&running.call, result),
                // The question has shown it, and said yes.
                Kind::Change if running.asked => Lines::new(),
                Kind::Change => self.change(&head, result),
                Kind::Run if self.details || is_own(&running.call) => {
                    self.output(running, result, &paint.dim(&time))
                }
                Kind::Run => self.work(&joined(&[&head, &paint.dim(&time)])),
            };
        }
        if kind == Kind::Todo && !self.details {
            return self.work(&paint.dim("the list of tasks stays as it was"));
        }
        let how = match result.outcome {
            // It never ran, so the time is only how long the user took to say so.
            Outcome::Denied => "not allowed".into(),
            Outcome::Cancelled => format!("stopped {time}"),
            // Nobody knows when.
            Outcome::Interrupted => "stopped".into(),
            _ => format!("failed {time}"),
        };
        self.output(running, result, &paint.red(&how))
    }

    /// The model has looked at these. Each has a line of its own, for a click.
    fn saw(&mut self, head: &str, files: &[Attachment]) -> Lines {
        let mut lines = self.close_work();
        for file in files {
            let seen = self.paint.dim(&attach::kind_and_size(file));
            let line = self.indented(&joined(&[head, &seen])).into_iter();
            lines.extend(line.map(|line| line.of_file(file)));
        }
        lines
    }

    /// The list of tasks stands below the conversation, and goes into it once everything is done.
    fn planned(&mut self, call: &ToolCall, result: &ToolResult) -> Lines {
        let changed = self.todos.hear(call, result);
        if !changed || !(self.details || self.todos.is_over()) {
            return Lines::new();
        }
        let before = self.close_work();
        let gap = self.reply.work().then(Line::blank);
        let list = self.todos.listed(self.paint);
        before.into_iter().chain(gap).chain(list).collect()
    }

    /// What a step printed, between what it was and how it ended.
    fn output(&mut self, running: &Running, result: &ToolResult, foot: &str) -> Lines {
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
            return [rest, vec![self.close_frame(rail, foot)]].concat();
        }
        let content = result.content.trim_end();
        if kind == Kind::Run && result.outcome == Outcome::Denied {
            return self.refused(&running.call, content, foot);
        }
        if content.is_empty() {
            return self.work(&joined(&[&head, foot]));
        }
        let short = joined(&[&head, foot, &paint.dim(&plain(content))]);
        if kind != Kind::Run && !content.contains('\n') && text::width(&short) < ONE_LINE {
            return self.work(&short);
        }
        let out = self.open_frame(rail, &head);
        // The reason stands at the end of what a command printed, and at the start of anything else.
        let (body, more) = match kind {
            Kind::Run => self.ending(rail, content),
            _ => self.body(rail, content, MAX_REASON),
        };
        let foot = self.close_frame(rail, &joined(&[foot, &more]));
        [out, body, vec![foot]].concat()
    }

    /// All of a command that never ran: what was wrong with it can stand in its last line.
    fn refused(&mut self, call: &ToolCall, why: &str, foot: &str) -> Lines {
        let command = &about(call);
        let mut lines = command.lines().filter(|line| !line.trim().is_empty());
        let first = self.fitted(lines.next().unwrap_or_default(), command);
        let mut out = self.open_frame(Rail::Failed, &format!("$ {}", first.trim_start()));
        for line in lines.by_ref().take(MAX_OUTPUT) {
            let line = self.fitted(line, command);
            out.push(self.railed(Rail::Failed, &line));
        }
        let more = match lines.count() {
            0 => String::new(),
            left_out => self.shorten(command, left_out),
        };
        out.extend(self.body(Rail::Failed, why, MAX_REASON).0);
        out.push(self.close_frame(Rail::Failed, &joined(&[foot, &more])));
        out
    }

    /// The end of what a command or a test run printed, and a word on what was left out before it.
    fn ending(&mut self, rail: Rail, output: &str) -> (Lines, String) {
        let lines: Vec<&str> = output.trim_end().lines().collect();
        let from = lines.len().saturating_sub(MAX_FAILURE);
        if self.details || from == 0 {
            return self.body(rail, output, usize::MAX);
        }
        let end = self.body(rail, &lines[from..].join("\n"), MAX_FAILURE).0;
        (end, self.shorten(output, from))
    }

    fn change(&mut self, head: &str, result: &ToolResult) -> Lines {
        let paint = self.paint;
        let Some(diff) = &result.diff else {
            return self.work(head);
        };
        let totals = totals(paint, diff);
        let lines = changed_lines(diff).map(|line| match line.starts_with("@@") {
            true => BETWEEN,
            false => line,
        });
        let lines = lines.enumerate().filter(|line| *line != (0, BETWEEN));
        let lines: Vec<&str> = lines.map(|(_, line)| line).collect();
        let most = if self.details { usize::MAX } else { MAX_DIFF };
        let mut out = self.open_frame(Rail::Quiet, head);
        for line in lines.iter().take(most) {
            let shown = self.fitted(line, diff);
            let shown = match line.as_bytes().first() {
                Some(b'+') => paint.green(&shown),
                Some(b'-') => paint.red(&shown),
                _ => paint.dim(&shown),
            };
            out.push(self.railed(Rail::Quiet, &shown));
        }
        let more = match lines.len().saturating_sub(most) {
            0 => String::new(),
            left_out => self.shorten(&lines.join("\n"), left_out),
        };
        out.push(self.close_frame(Rail::Quiet, &joined(&[&totals, &more])));
        out
    }

    /// The first line of something with a body. The bar down its left side ends with `close_frame`.
    fn open_frame(&mut self, rail: Rail, head: &str) -> Lines {
        let mut out = self.close_work();
        out.extend(self.reply.work().then(Line::blank));
        let [first, next] = ["╭", "│"].map(|sign| format!("{} ", rail.tint(self.paint, sign)));
        out.push(Line::words(head).hanging(2).behind(&first, &next));
        out
    }

    fn close_frame(&self, rail: Rail, foot: &str) -> Line {
        let first = format!("{} ", rail.tint(self.paint, "╰"));
        Line::words(foot).behind(&first, "    ")
    }

    fn railed(&self, rail: Rail, line: &str) -> Line {
        let bar = format!("{} ", rail.tint(self.paint, "│"));
        Line::code(line).behind(&bar, &bar)
    }

    /// Lines inside a frame, and a word on what was left out after them.
    fn body(&mut self, rail: Rail, lines: &str, most: usize) -> (Lines, String) {
        let most = if self.details { usize::MAX } else { most };
        let all: Vec<&str> = lines.lines().filter(|l| !l.trim().is_empty()).collect();
        let mut out = Lines::new();
        for line in all.iter().take(most) {
            let line = self.fitted(line, lines);
            out.push(self.railed(rail, &self.paint.dim(&line)));
        }
        let more = match all.len().saturating_sub(most) {
            0 => String::new(),
            left_out => self.shorten(&all.join("\n"), left_out),
        };
        (out, more)
    }

    /// The last turn has ended with the words that nothing checked it.
    pub fn unchecked(&self) -> bool {
        self.unchecked
    }

    /// Said once: the project will not get a linter during the chat.
    fn name_missing(&mut self) {
        let missing = std::mem::take(&mut self.missing);
        let checked = std::mem::take(&mut self.checked);
        self.unchecked = !checked && !missing.is_empty();
        let names = match missing.as_slice() {
            [] => return,
            all if checked => all.join(", "),
            [one] => (*one).into(),
            [most @ .., last] => format!("{} or {last}", most.join(", ")),
        };
        self.checks.push(match checked {
            true => self.paint.dim(&format!("? not set up here: {names}")),
            false => {
                let line = format!("? nothing checked it: no {names} set up here");
                self.paint.yellow(&line)
            }
        });
        self.told.extend(missing);
    }

    fn check(&mut self, evidence: &Evidence) -> Lines {
        let paint = self.paint;
        let name = match evidence.rung {
            Rung::Syntax => "syntax",
            Rung::Format => "format",
            Rung::Lint => "lint",
            Rung::Diagnostics => "types",
            Rung::Test => "tests",
        };
        self.checked |= evidence.status != Status::Skipped;
        match evidence.status {
            Status::Skipped => {
                if !self.told.contains(name) && !self.missing.contains(&name) {
                    self.missing.push(name);
                }
                Lines::new()
            }
            Status::Passed => {
                // So another run with nothing to look at does not say that it is not set up.
                self.told.insert(name);
                self.missing.retain(|missing| *missing != name);
                self.checks.push(paint.green(&format!("✓ {name}")));
                Lines::new()
            }
            // As `Evidence::rejects` has it.
            Status::Failed | Status::TimedOut | Status::Signalled => {
                let how = match evidence.status {
                    Status::TimedOut => "took too long",
                    Status::Signalled => "crashed",
                    _ => "failed",
                };
                let mut out = self.close_words();
                let which = match evidence.status {
                    Status::Failed => which(evidence),
                    _ => String::new(),
                };
                let head = paint.red(&format!("✗ {name} {how}{which}"));
                out.extend(self.open_frame(Rail::Failed, &head));
                let (body, more) = match evidence.rung {
                    Rung::Test => self.ending(Rail::Failed, &evidence.output),
                    _ => self.body(Rail::Failed, &evidence.output, MAX_FAILURE),
                };
                out.extend(body);
                let command = paint.dim(&plain(&evidence.command));
                out.push(self.close_frame(Rail::Failed, &joined(&[&command, &more])));
                out
            }
            // Both ran, so "not checked" would be wrong. The first line says what is known.
            Status::FailedBefore => {
                let how = format!("failed before this change too{}", which(evidence));
                let (body, more) = self.body(Rail::Quiet, &evidence.output, 1);
                self.unblamed(&format!("{name} {how}"), body, &evidence.command, &more)
            }
            Status::Inconclusive if evidence.is_unclear() => {
                let which = which(evidence);
                let how = format!("fail, unclear whether before this change too{which}");
                let output = evidence.output.as_str();
                let (why, said) = output.split_once('\n').unwrap_or((output, ""));
                let (mut body, _) = self.body(Rail::Quiet, why, 1);
                let (end, more) = self.ending(Rail::Quiet, said);
                body.extend(end);
                self.unblamed(&format!("{name} {how}"), body, &evidence.command, &more)
            }
            other => {
                let why = match other {
                    Status::Unavailable if evidence.command.contains("varuna trust") => {
                        match self.told.insert("trust") {
                            true => "this folder is not trusted (`varuna trust` changes that)",
                            false => "this folder is not trusted",
                        }
                    }
                    Status::Unavailable => "tool missing",
                    _ => "no clear result",
                };
                let line = paint.yellow(&format!("? {name} not checked, {why}"));
                self.checks.push(line);
                Lines::new()
            }
        }
    }

    /// A failed check that is not held against the change.
    fn unblamed(&mut self, what: &str, body: Lines, command: &str, more: &str) -> Lines {
        let paint = self.paint;
        let mut out = self.close_words();
        out.extend(self.open_frame(Rail::Quiet, &paint.yellow(&format!("! {what}"))));
        out.extend(body);
        let command = paint.dim(&plain(command));
        out.push(self.close_frame(Rail::Quiet, &joined(&[&command, more])));
        out
    }

    /// One agent of the team goes on. All of it is on its own page; here stands what changed and what
    /// went wrong.
    fn helper(&mut self, agent: &str, event: &LiveEvent, now: Instant) -> Lines {
        let at = self.join(agent, now);
        let Some(member) = self.team.get_mut(at) else {
            return Lines::new();
        };
        let call = match event {
            LiveEvent::ToolEnd { result } => member.view.lead.find(&result.call_id),
            _ => None,
        };
        let call = call.map(|running| running.call.clone());
        let told = matches!(event, LiveEvent::Waiting { reason, .. } if member.view.lead.waits_for(reason));
        member.hear(event, now);
        let paint = self.paint;
        let name = paint.agent(&member.name, &member.name);
        let line = match event {
            LiveEvent::ToolEnd { result } => {
                let fine = result.outcome == Outcome::Success;
                let call =
                    call.filter(|call| self.details || fine && Kind::of(call) == Kind::Change);
                let Some(call) = call else {
                    return Lines::new();
                };
                let totals = result.diff.as_ref().map(|diff| totals(paint, diff));
                let reason = result.content.lines().next().filter(|_| !fine);
                joined(&[
                    &self.head(&call),
                    &totals.unwrap_or_default(),
                    &paint.red(&plain(reason.unwrap_or_default())),
                ])
            }
            LiveEvent::Verify { evidence } if self.details && evidence.status == Status::Failed => {
                let line = self.work(&format!("{name}  {}", paint.red("checks failed")));
                return [line, self.check(evidence)].concat();
            }
            LiveEvent::Notice { text } => paint.dim(&plain(text)),
            LiveEvent::Recovery { action } => paint.yellow(&plain(action)),
            LiveEvent::Waiting { reason, .. } if !told => self.unreached(reason),
            LiveEvent::Error { message } => paint.red(&plain(message)),
            _ => return Lines::new(),
        };
        self.work(&format!("{name}  {line}"))
    }

    fn join(&mut self, name: &str, now: Instant) -> usize {
        let at = self.team.join(name, self.paint, &self.root, now);
        if let Some(member) = self.team.get_mut(at) {
            member.view.details = self.details;
        }
        at
    }

    /// The answer of one agent under its name, for output that has no sections.
    fn named(&mut self, at: usize, answer: &str) -> Lines {
        let Some(member) = self.team.get(at) else {
            return Lines::new();
        };
        let paint = self.paint;
        let name = &member.name;
        let text = format!("{}\n\n{answer}", member.unanswered());
        let (head, lines) = match self.raw {
            true => {
                let lines = text.trim().lines().map(|line| Line::words(plain(line)));
                (format!("## {name}"), lines.collect())
            }
            false => (
                format!("{} {}", paint.agent(name, "●"), paint.agent(name, name)),
                Reply::whole(&text, MARGIN, paint),
            ),
        };
        let gap = self.reply.apart().then(Line::blank);
        let head = gap.into_iter().chain([Line::words(head)]);
        head.chain(lines).collect()
    }

    fn quietly(&mut self, what: &'static str) -> Lines {
        *self.lead.quiet.entry(what).or_default() += 1;
        Lines::new()
    }

    /// Write out the counted steps and the row of checks before anything else follows them.
    pub fn close_work(&mut self) -> Lines {
        let mut out = Lines::new();
        let counts = self.lead.counts();
        if !counts.is_empty() {
            self.lead.quiet.clear();
            out.extend(self.indented(&self.paint.dim(&counts)));
        }
        let checks = std::mem::take(&mut self.checks);
        if !checks.is_empty() {
            out.extend(self.reply.work().then(Line::blank));
            out.push(Line::items(checks).behind(MARGIN, MARGIN));
        }
        out
    }

    /// Whatever goes before the next words.
    pub fn close_steps(&mut self) -> Lines {
        [self.close_thought(), self.close_work()].concat()
    }

    fn close_thought(&mut self) -> Lines {
        let thought = std::mem::take(&mut self.thought);
        self.thoughts(&thought)
    }

    /// What is being said is finished. The next words begin a message of their own.
    pub fn close_message(&mut self) -> Lines {
        let out = [self.close_thought(), self.close_words()].concat();
        self.reply.part();
        out
    }

    pub fn close_words(&mut self) -> Lines {
        let open = std::mem::take(&mut self.open);
        let mut out = match open.trim().is_empty() {
            true => Lines::new(),
            false => self.words(&open),
        };
        out.extend(self.reply.close(&self.mark(), self.paint));
        out
    }

    /// A line from Varuna itself, below what was said before it.
    fn remark(&mut self, line: &str) -> Lines {
        [self.close_words(), self.work(line)].concat()
    }

    /// A line about the work, after anything counted before it.
    fn work(&mut self, line: &str) -> Lines {
        [self.close_work(), self.indented(line)].concat()
    }

    fn indented(&mut self, text: &str) -> Lines {
        let gap = self.reply.work().then(Line::blank);
        let lines = text.lines();
        let lines = lines.map(|line| Line::words(line).hanging(2).behind(MARGIN, MARGIN));
        gap.into_iter().chain(lines).collect()
    }

    fn words(&mut self, line: &str) -> Lines {
        if self.raw {
            let gap = self.reply.written().then(Line::blank);
            let line = Line::words(plain(line.trim_end_matches(['\r', '\n'])));
            return gap.into_iter().chain([line]).collect();
        }
        self.reply.line(line, &self.mark(), self.paint)
    }

    fn thoughts(&mut self, lines: &str) -> Lines {
        let wanted = lines.lines().filter(|l| !l.trim().is_empty());
        let mut out = Lines::new();
        for line in wanted {
            let line = self.fitted(line, lines);
            out.push(self.aside(&line));
        }
        if !out.is_empty() {
            self.reply.work();
        }
        out
    }

    /// Something quieter than the rest, further in.
    fn aside(&self, line: &str) -> Line {
        const INDENT: &str = "    ";
        Line::code(self.paint.dim(line)).behind(INDENT, INDENT)
    }

    /// One line of `whole`, cut when it is very long, unless everything is wanted.
    fn fitted(&mut self, line: &str, whole: &str) -> String {
        let line = plain(line).replace('\t', "    ");
        if self.details || text::width(&line) <= MAX_WIDE {
            return line;
        }
        self.hidden = plain(whole).replace('\t', "    ");
        text::cut(&line, MAX_WIDE)
    }

    fn shorten(&mut self, whole: &str, left_out: usize) -> String {
        self.hidden = plain(whole).replace('\t', "    ");
        let more = match left_out {
            1 => "1 more line, ctrl-o shows it".into(),
            _ => format!("{left_out} more lines, ctrl-o shows them"),
        };
        self.paint.dim(&more)
    }

    /// What a step is: `$ ls`, `± a.rs` or `read a.rs`.
    fn head(&self, call: &ToolCall) -> String {
        let what = self.headline(call);
        match Kind::of(call) {
            Kind::Run => {
                let command = about(call);
                let lines = command.lines().filter(|line| !line.trim().is_empty());
                let more = match lines.count() {
                    0 | 1 => String::new(),
                    2 => "+1 line".into(),
                    n => format!("+{} lines", n - 1),
                };
                joined(&[&format!("$ {what}"), &self.paint.dim(&more)])
            }
            Kind::Change => format!("± {what}"),
            _ => format!("{} {what}", plain(&call.name).to_lowercase()),
        }
    }

    /// What a call is about on one line, with paths as the user knows them.
    fn headline(&self, call: &ToolCall) -> String {
        let main = about(call);
        let first = main.lines().find(|line| !line.trim().is_empty());
        let line = plain(first.unwrap_or_default().trim_start());
        let line = without_root(&line, &self.root);
        // Agents that work at the same time each have a copy of the project.
        let line = match line.strip_prefix(".varuna/worktrees/") {
            Some(copy) => copy.splitn(3, '/').nth(2).unwrap_or(copy).to_owned(),
            None => line,
        };
        text::cut(&line, ONE_LINE)
    }
}

/// The one argument that says what a call is about.
fn about(call: &ToolCall) -> String {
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
    main.unwrap_or_else(|| match args {
        // Another vendor's tool. Its first words say more than all its fields.
        Value::Object(fields) => {
            let mut texts = fields.values().filter_map(Value::as_str);
            texts.next().unwrap_or_default().into()
        }
        _ => String::new(),
    })
}

/// The parts that are not empty, with some room between them.
fn joined(parts: &[&str]) -> String {
    let parts = parts.iter().filter(|part| !part.is_empty());
    parts.copied().collect::<Vec<_>>().join("  ")
}

/// The names of the failed tests, to go on with after what became of them.
fn which(evidence: &Evidence) -> String {
    const SHOWN: usize = 3;
    const MAX_NAME: usize = 60;
    if evidence.rung != Rung::Test {
        return String::new();
    }
    let names = failed_tests(&evidence.output);
    if names.is_empty() {
        return String::new();
    }
    let some = names.iter().take(SHOWN);
    let some: Vec<String> = some.map(|name| text::cut(&plain(name), MAX_NAME)).collect();
    match names.len().saturating_sub(SHOWN) {
        0 => format!(": {}", some.join(", ")),
        more => format!(": {} and {more} more", some.join(", ")),
    }
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;
