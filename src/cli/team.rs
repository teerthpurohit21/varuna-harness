//! The agents that work at the same time. Each has a page of its own with all it says and does, and a
//! section under its name in the conversation: the last rows while it works, then its answer.

use std::path::Path;
use std::time::{Duration, Instant};

use super::line::{Line, Lines};
use super::page::{Page, Pane};
use super::reply::{MARGIN, Reply};
use super::step::clock;
use super::text::{self, Fit, Row};
use super::ui::{Paint, plain};
use super::view::View;
use crate::protocol::LiveEvent;

/// Rows of what an agent says that stay in view while it works. Sections that kept growing would push
/// each other around.
const MAX_TAIL: usize = 6;
/// The name of a section and the blank row above it.
const AROUND: usize = 2;
const BAR: &str = "│ ";

#[derive(Default)]
pub struct Team {
    /// Of all turns, because an earlier one can still be opened.
    members: Vec<Member>,
    /// Where those of the newest team begin.
    first: usize,
}

pub struct Member {
    pub name: String,
    pub view: View,
    pub page: Page,
    since: Instant,
    /// Its task was given to it. Until then it waits, for others to finish or for its turn.
    started: bool,
    /// It has said or done something.
    begun: bool,
    done: Option<Duration>,
    /// The turn ended before it did.
    stopped: bool,
    failed: bool,
    /// The user named it, and gets an answer from it. Otherwise that goes to whoever gave it the work.
    pub named: bool,
    /// Its answer stands under its name, and has all that is worth keeping of what it wrote.
    answered: bool,
    message: Message,
}

/// The last thing an agent said in one piece, and which lines of its page that is.
#[derive(Default)]
struct Message {
    from: usize,
    to: usize,
    said: String,
    open: bool,
}

impl Team {
    /// Whoever joins from now on is of a new team.
    pub fn begin(&mut self) {
        self.first = self.members.len();
    }

    /// How many work at the same time.
    pub fn size(&self) -> usize {
        self.members.len() - self.first
    }

    /// All there ever were.
    pub fn len(&self) -> usize {
        self.members.len()
    }

    pub fn first(&self) -> usize {
        self.first
    }

    pub fn get(&self, at: usize) -> Option<&Member> {
        self.members.get(at)
    }

    pub fn get_mut(&mut self, at: usize) -> Option<&mut Member> {
        self.members.get_mut(at)
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut Member> {
        self.members[self.first..].iter_mut()
    }

    pub fn find(&self, name: &str) -> Option<usize> {
        let mut now = self.members.iter().enumerate().skip(self.first);
        now.find(|(_, member)| same(&member.name, name))
            .map(|(at, _)| at)
    }

    /// Events carry an agent's name in the form that also names its branch.
    pub fn join(&mut self, name: &str, paint: Paint, root: &Path, now: Instant) -> usize {
        self.find(name).unwrap_or_else(|| {
            let name = plain(name);
            self.members.push(Member {
                view: View::of_member(&name, paint, root),
                name,
                page: Page::default(),
                since: now,
                started: false,
                begun: false,
                done: None,
                stopped: false,
                failed: false,
                named: false,
                answered: false,
                message: Message::default(),
            });
            self.members.len() - 1
        })
    }

    /// Whose tool call this is. Agents number their calls themselves, so it can be of more than one.
    pub fn asks(&self, call_id: &str) -> Vec<&str> {
        let now = self.members[self.first..].iter();
        let asking = now.filter(|member| member.view.runs(call_id));
        asking.map(|member| member.name.as_str()).collect()
    }

    /// The turn is over, and nobody works any more.
    pub fn end(&mut self, now: Instant) {
        for member in self.iter_mut() {
            member.stopped |= member.works();
            member.end(now);
        }
    }

    /// One line for each: its name, what it does, and for how long.
    pub fn roster(
        &self,
        paint: Paint,
        columns: usize,
        now: Instant,
        pointed: Option<usize>,
    ) -> Vec<String> {
        let team = &self.members[self.first..];
        let wide = team.iter().map(|member| text::width(&member.name)).max();
        let wide = wide.unwrap_or(0).min(columns / 2);
        let rows = team.iter().enumerate().map(|(n, member)| {
            let branch = if n + 1 < team.len() { "├" } else { "╰" };
            let here = pointed == Some(self.first + n);
            let mark = if here {
                paint.accent("›")
            } else {
                " ".into()
            };
            let time = clock(member.time(now));
            let name = text::pad(&member.name, wide);
            let room = columns.saturating_sub(text::width(&name) + time.len() + 8);
            let doing = text::cut(&member.doing(), room);
            let name = match member.done {
                Some(_) if !here => paint.dim(&name),
                _ => paint.agent(&name, &name),
            };
            format!(
                " {mark}{} {name}  {}  {}",
                paint.dim(branch),
                paint.dim(&doing),
                paint.dim(&time)
            )
        });
        rows.collect()
    }

    /// The section of one agent, in a part of the window this high that all of them share.
    pub fn section(&self, at: usize, paint: Paint, room: usize, height: usize) -> Vec<Row> {
        self.part(at, paint, room, height, ", open it to read all")
    }

    fn part(&self, at: usize, paint: Paint, room: usize, height: usize, how: &str) -> Vec<Row> {
        let Some(member) = self.members.get(at) else {
            return Vec::new();
        };
        let share = height / self.size().max(1);
        let tail = share.saturating_sub(AROUND).clamp(1, MAX_TAIL);
        member.section(paint, room, tail, how)
    }

    /// The sections of those that still work, for a terminal that keeps finished ones by itself.
    pub fn working(&self, paint: Paint, room: usize, height: usize) -> Vec<Row> {
        let now = (self.first..self.members.len()).filter(|at| self.members[*at].works());
        now.flat_map(|at| {
            let gap = [Row::default()];
            // Nothing can be opened there. The whole answer is printed when it is finished.
            gap.into_iter()
                .chain(self.part(at, paint, room, height, ""))
        })
        .collect()
    }
}

impl Member {
    pub fn hear(&mut self, event: &LiveEvent, now: Instant) {
        if !self.begun {
            // The user may have been asked first, and that is not the agent's time.
            self.since = now;
            self.begun = true;
        }
        match event {
            LiveEvent::TurnEnd => return self.end(now),
            LiveEvent::Usage { .. } => return,
            LiveEvent::Text { text } => {
                if !self.message.open {
                    let steps = self.view.close_steps();
                    self.add(steps);
                    let at = self.page.len();
                    self.message = Message {
                        from: at,
                        to: at,
                        said: String::new(),
                        open: true,
                    };
                }
                self.message.said += text;
            }
            _ => self.end_message(),
        }
        self.done = None;
        let lines = self.view.event(event, now);
        self.add_words(lines);
    }

    /// Its final answer. It takes the place of what was shown while it wrote. Returns the lines for the
    /// conversation.
    pub fn answer(&mut self, text: &str, paint: Paint, now: Instant) -> Lines {
        self.end(now);
        let said = self.message.said.trim_end();
        let unfinished = self.stopped || self.failed;
        // The reason why it did not finish says nothing of what it had written by then.
        let lost = unfinished && !text.contains(said.lines().last().unwrap_or_default());
        self.answered = !lost && !text.trim().is_empty();
        // What it said before it failed, or before its last step, is no draft of this.
        let draft = !unfinished && !said.is_empty() && self.message.to == self.page.len();
        if said.is_empty() || !said.ends_with(text.trim_end()) {
            if draft {
                let mark = format!("{} ", paint.agent(&self.name, "●"));
                let lines = Reply::whole(text, &mark, paint);
                self.page.replace(self.message.from..self.message.to, lines);
            } else {
                let lines = self.view.reply(text);
                self.add(lines);
            }
        }
        // Its name stands above, so no mark.
        Reply::whole(text, MARGIN, paint)
    }

    /// What it wrote, when its answer does not have it.
    pub fn unanswered(&self) -> &str {
        match self.answered {
            true => "",
            false => self.message.said.trim(),
        }
    }

    /// What became of its task.
    pub fn became(&mut self, state: &str, now: Instant) {
        if state.starts_with("started") {
            self.started = true;
            self.failed = false;
            // The time it waited is not its own.
            self.since = now;
            self.done = None;
            return;
        }
        self.end(now);
        self.stopped = state == "Cancelled";
        self.failed = !["Merged", "NoChange", "Cancelled"].contains(&state);
    }

    /// What it writes now, below its page.
    pub fn open(&self) -> Lines {
        self.view.open()
    }

    pub fn doing(&self) -> String {
        match self.done {
            Some(_) if self.stopped => return "stopped".into(),
            Some(_) if self.failed => return "failed".into(),
            Some(_) => return "done".into(),
            None if self.begun => {}
            None if self.started => return "starting".into(),
            None => return "waiting".into(),
        }
        let doing = match self.view.doing() {
            doing if doing.is_empty() => "thinking".into(),
            doing => doing,
        };
        match self.view.todos.progress() {
            Some(progress) => format!("{progress} · {doing}"),
            None => doing,
        }
    }

    pub fn time(&self, now: Instant) -> Duration {
        let waits = !self.started && !self.begun;
        let so_far = if waits {
            Duration::ZERO
        } else {
            now - self.since
        };
        self.done.unwrap_or(so_far)
    }

    pub fn works(&self) -> bool {
        self.done.is_none() && !self.answered
    }

    fn end(&mut self, now: Instant) {
        self.end_message();
        let rest = self.view.end(now);
        self.add(rest);
        self.done = Some(self.time(now));
    }

    fn end_message(&mut self) {
        if std::mem::take(&mut self.message.open) {
            let rest = self.view.close_words();
            self.add_words(rest);
            self.message.to = self.page.len();
        }
    }

    /// The blank line above a message is not part of it.
    fn add_words(&mut self, lines: Lines) {
        let begins = self.message.open || self.message.to == self.message.from;
        let gap = begins
            && self.page.len() == self.message.from
            && lines.first().is_some_and(Line::is_blank);
        self.add(lines);
        self.message.from += usize::from(gap);
    }

    fn add(&mut self, lines: Lines) {
        let old = self.page.add(lines);
        self.message.from = self.message.from.saturating_sub(old);
        self.message.to = self.message.to.saturating_sub(old);
    }

    /// Its name, and the last rows of its page until there is an answer to read. `how` to see the others.
    fn section(&self, paint: Paint, room: usize, tail: usize, how: &str) -> Vec<Row> {
        let mark = paint.agent(&self.name, "●");
        let mut name = format!("{mark} {}", paint.agent(&self.name, &self.name));
        if self.stopped || self.failed {
            name += &paint.red(&format!("  {}", self.doing()));
        } else if self.done.is_some() && !self.answered {
            name += &paint.dim("  done");
        }
        // Its last rows stay until the answer is here, or for good when it did not get that far.
        let kept = self.named || self.stopped || self.done.is_none();
        if self.answered || !kept {
            return vec![Row::new(text::cut(&name, room))];
        }
        let open = self.open();
        let bar = paint.agent(&self.name, BAR);
        let none = |_| Vec::new();
        let sight = self.page.sight(&Pane {
            paint,
            fit: Fit {
                room: room.saturating_sub(BAR.chars().count()),
                edge: None,
            },
            height: tail,
            open: &open,
            agent: &none,
        });
        let lines = self.page.len() + open.len();
        let note = match (lines, lines.saturating_sub(sight.rows.len())) {
            (0, _) if self.stopped => String::new(),
            (0, _) if !self.started && !self.begun => "  waiting for its turn".into(),
            (0, _) => "  nothing written yet".into(),
            (_, 0) => String::new(),
            (_, more) => format!("  {more} more above{how}"),
        };
        name += &paint.dim(&note);
        let marked = format!("{mark} ");
        let rows = sight.rows.into_iter().map(|(_, row)| {
            // Its name stands above already.
            let words = match row.text.strip_prefix(&marked) {
                Some(words) => format!("{MARGIN}{words}"),
                None => row.text,
            };
            Row {
                text: format!("{bar}{words}"),
                lead: row.lead + BAR.chars().count(),
                joint: row.joint,
            }
        });
        [Row::new(text::cut(&name, room))]
            .into_iter()
            .chain(rows)
            .collect()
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
