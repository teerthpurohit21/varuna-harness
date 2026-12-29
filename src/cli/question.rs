//! What is asked in the chat, and what each answer means. Only a clear yes allows anything.

use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::oneshot;

use super::aside::COPY;
use super::consent::{self, Why};
use super::line::{Line, Lines};
use super::panel::{Choice, Panel, Reply};
use super::text;
use super::ui::{
    Paint, Question, beside, chosen, one_line, own_words, plain, preview, visible, why_asked,
};
use crate::backends;
use crate::permissions::trust::Seen;
use crate::permissions::{Approval, Lasts, covers_usual};
use crate::protocol::Asks;

/// Someone still typing a message must not answer a question with it. A pause this long, with the
/// question on screen, means they have seen it.
pub const SETTLE: Duration = Duration::from_millis(500);
/// Stands before each row of an agent's own words.
const QUOTE: &str = "┃ ";
const NOT_NEEDED: &str = "not needed any more";

/// An open question.
pub struct Asked {
    pub panel: Panel,
    to: To,
    /// When it was first on screen.
    since: Option<Instant>,
    /// The user has paused since, so keys are meant for it.
    ready: bool,
    /// Nothing is selected at first, because the user was in the middle of a message.
    pub careful: bool,
}

/// Who gets the answer.
enum To {
    Approver {
        question: Box<Question>,
        who: String,
        step: Step,
    },
    Model {
        lines: Lines,
        options: Vec<String>,
        answer: oneshot::Sender<String>,
    },
    Caller,
    /// Nobody waits for one: this is only to be read, or copied.
    Reader(String),
}

/// How far the user has come with a permission.
enum Step {
    /// Whether it may.
    May,
    /// What an "always" would allow, and until when.
    Always,
    /// Whether they trust the folder, which has to be so before a yes can be kept for it.
    Trust(Seen),
}

/// What an answer leads to.
pub enum After {
    /// It is still open.
    Open(Box<Asked>),
    /// It is answered. The lines tell so in the conversation.
    Done {
        lines: Lines,
        /// The call it was about, and whether that may run.
        call: Option<(String, bool)>,
        /// The user has trusted the folder on the way.
        trusted: bool,
    },
    /// Whoever called gets the answer.
    Told(Option<Reply>),
    /// It was read. This is to be copied.
    Read(Option<String>),
}

impl Asked {
    fn new(panel: Panel, to: To) -> Self {
        Self {
            // A key or a password must never land in the draft, where it can be read.
            ready: panel.hidden(),
            panel,
            to,
            since: None,
            careful: false,
        }
    }

    /// The chat itself asks.
    pub fn by_chat(panel: Panel) -> Self {
        Self::new(panel, To::Caller)
    }

    /// Something to read, with `text` for whoever wants to copy it.
    pub fn to_read(panel: Panel, text: String, careful: bool) -> Self {
        Self {
            careful,
            ..Self::new(panel, To::Reader(text))
        }
    }

    pub fn is_to_read(&self) -> bool {
        matches!(self.to, To::Reader(_))
    }

    /// `careful` when the user was typing something else as the question came.
    pub fn permission(question: Question, who: &str, careful: bool, paint: Paint) -> Self {
        let panel = permission(&question, who, careful, paint);
        let to = To::Approver {
            question: Box::new(question),
            who: who.into(),
            step: Step::May,
        };
        Self {
            careful,
            ..Self::new(panel, to)
        }
    }

    pub fn by_model(
        text: &str,
        options: Vec<String>,
        answer: oneshot::Sender<String>,
        who: &str,
        paint: Paint,
    ) -> Self {
        const TITLE: &str = "Question";
        let labels: Vec<String> = options.iter().map(|option| on_one_line(option)).collect();
        let panel = match labels.is_empty() {
            true => Panel::line(TITLE, "", false),
            false => Panel::list(TITLE, &labels),
        };
        let panel = panel.from(who).about(quoted(text, who, paint));
        let mut card = quoted(text, who, paint);
        card.extend(labels.iter().enumerate().map(|(n, label)| {
            let number = paint.accent(&(n + 1).to_string());
            Line::words(format!("{number} {label}")).hanging(2)
        }));
        Self::new(
            panel,
            To::Model {
                lines: card,
                options,
                answer,
            },
        )
    }

    /// Who asked, as in `Wish`.
    pub fn agent(&self) -> Option<String> {
        match &self.to {
            To::Approver { question, .. } => question.wish.who.clone(),
            _ => None,
        }
    }

    /// It is on screen now.
    pub fn shown(&mut self) {
        // A key that is held down goes through all parts at once, and the last one needs its time too.
        if self.panel.rest_came() {
            self.seen_anew();
        }
        self.since.get_or_insert_with(Instant::now);
    }

    /// The user comes back to it from another window. The click or key that brought them is no answer.
    pub fn seen_anew(&mut self) {
        self.since = Some(Instant::now());
        self.ready = false;
    }

    /// Whether the user has seen it: a pause this long came after it was on screen.
    pub fn settled(&mut self, quiet: Duration) -> bool {
        let seen = self.since.is_some_and(|since| since.elapsed() >= SETTLE);
        self.ready |= seen && quiet >= SETTLE;
        self.ready
    }

    /// As if it had been on screen for a while.
    #[cfg(test)]
    pub fn shown_since(&mut self, since: Instant) {
        self.since = Some(since);
    }

    /// Resolves when nobody waits for the answer any more.
    pub async fn gone(&mut self) {
        match &mut self.to {
            To::Approver { question, .. } => question.answer.closed().await,
            To::Model { answer, .. } => answer.closed().await,
            To::Caller | To::Reader(_) => std::future::pending().await,
        }
    }

    /// Nobody waits for the answer any more.
    pub fn dropped(self, paint: Paint) -> Lines {
        let lines = match &self.to {
            To::Approver { question, who, .. } => about(question, who, paint),
            To::Model { lines, .. } => lines.clone(),
            To::Caller | To::Reader(_) => return Lines::new(),
        };
        card(paint, lines, &paint.dim(NOT_NEEDED))
    }

    /// The user wants out. That is a no.
    pub fn stopped(self, paint: Paint) -> After {
        match self.to {
            To::Approver { .. } => self.denied("", paint),
            To::Model { .. } => After::Done {
                lines: self.dropped(paint),
                call: None,
                trusted: false,
            },
            To::Caller => After::Told(None),
            To::Reader(_) => After::Read(None),
        }
    }

    pub fn answered(self, reply: Reply, paint: Paint) -> After {
        match &self.to {
            To::Reader(text) => After::Read((reply == Reply::Picked(COPY)).then(|| text.clone())),
            To::Caller => After::Told((reply != Reply::Back).then_some(reply)),
            To::Model { options, .. } => {
                let reply = match reply {
                    Reply::Picked(at) => options.get(at).cloned(),
                    // A number is one of the choices here too.
                    Reply::Said(text) => chosen(&text, options),
                    // Dropping the sender is "no answer".
                    Reply::Back => None,
                };
                let To::Model { lines, answer, .. } = self.to else {
                    unreachable!("matched above");
                };
                let told = match &reply {
                    Some(reply) => paint.green(&on_one_line(reply)),
                    None => paint.dim("no answer"),
                };
                if let Some(reply) = reply {
                    // Nobody waits any more when the task was stopped meanwhile.
                    let _ = answer.send(reply);
                }
                After::Done {
                    lines: card(paint, lines, &told),
                    call: Some((String::new(), true)),
                    trusted: false,
                }
            }
            To::Approver { .. } => self.decided(reply, paint),
        }
    }

    fn decided(mut self, reply: Reply, paint: Paint) -> After {
        let To::Approver {
            question,
            who,
            step,
        } = &mut self.to
        else {
            return After::Told(None);
        };
        let wish = &question.wish;
        let mut trouble = None;
        let next = match (reply, std::mem::replace(step, Step::May), &wish.lasts) {
            (Reply::Said(why), ..) => return self.denied(&why, paint),
            (Reply::Picked(0), Step::May, _) => return self.allowed(Approval::Once, paint),
            (Reply::Picked(1), Step::May, _) if !wish.rule.is_empty() => Step::Always,
            (Reply::Picked(0), Step::Always, _) => {
                let always = wish.always();
                return self.allowed(always, paint);
            }
            (Reply::Picked(1), Step::Always, Lasts::OnceTrusted(project)) => {
                Step::Trust(project.look())
            }
            (Reply::Picked(0), Step::Trust(seen), Lasts::OnceTrusted(project)) => {
                match project.trust(seen) {
                    Ok(true) => {
                        let always = Approval::Always(wish.rule.clone());
                        return self.allowed(always, paint);
                    }
                    // Its files changed while the question was open, and the yes was not for that.
                    Ok(false) => Step::Trust(project.look()),
                    Err(error) => {
                        trouble = Some(error.to_string());
                        Step::Always
                    }
                }
            }
            (_, Step::Trust(_), _) => Step::Always,
            _ => Step::May,
        };
        let panel = match (&next, &wish.lasts) {
            (Step::Trust(seen), Lasts::OnceTrusted(project)) => {
                consent::panel(paint, project.folder(), &Why::Kept, seen)
            }
            (Step::Always, _) => always(question, who, trouble.as_deref(), paint),
            _ => permission(question, who, self.careful, paint),
        };
        *step = next;
        // Each step says something of its own, so each has to be seen first. That also keeps a second
        // Enter after a no from being a yes to the step before.
        After::Open(Box::new(Self {
            panel,
            since: None,
            ready: false,
            ..self
        }))
    }

    fn allowed(self, approval: Approval, paint: Paint) -> After {
        let To::Approver { question, who, .. } = self.to else {
            return After::Told(None);
        };
        let what = in_short(&visible(&question.wish.rule));
        let mut trusted = false;
        let told = match (&approval, &question.wish.lasts) {
            (Approval::Always(_), Lasts::ForGood) => {
                format!("yes, and always in this project: {what}")
            }
            (Approval::Always(_), Lasts::OnceTrusted(_)) => {
                trusted = true;
                format!("yes, and always in this project, which you trust now: {what}")
            }
            (Approval::Always(_) | Approval::Session(_), _) => {
                format!("yes, until this chat ends: {what}")
            }
            _ => "yes, once".into(),
        };
        let lines = card(paint, about(&question, &who, paint), &paint.green(&told));
        let id = question.wish.call.id.clone();
        // Nobody waits any more when the task was stopped meanwhile, and then nothing runs.
        let allowed = question.answer.send(approval).is_ok();
        After::Done {
            lines,
            call: Some((id, allowed)),
            trusted,
        }
    }

    fn denied(self, why: &str, paint: Paint) -> After {
        let To::Approver { question, who, .. } = self.to else {
            return After::Told(None);
        };
        let (told, answer) = match why.trim() {
            "" => ("no".to_owned(), "The user said no.".to_owned()),
            why => (
                format!("no: {}", plain(why)),
                format!("The user said no: {why}"),
            ),
        };
        let lines = card(paint, about(&question, &who, paint), &paint.red(&told));
        let id = question.wish.call.id.clone();
        // As above.
        let _ = question.answer.send(Approval::Deny(answer));
        After::Done {
            lines,
            call: Some((id, false)),
            trusted: false,
        }
    }
}

/// The words of `who`, each row behind a bar. They must not pass for a question of Varuna's own.
pub fn quoted(text: &str, who: &str, paint: Paint) -> Lines {
    let bar = paint.agent(who, QUOTE);
    let lines = plain(text);
    let lines = lines
        .lines()
        .map(|line| Line::said(line).behind(&bar, &bar));
    lines.collect()
}

/// An option of an agent. More than one line of it could look like something of ours.
pub fn on_one_line(option: &str) -> String {
    let words: Vec<String> = option.split_whitespace().map(plain).collect();
    words.join(" ")
}

fn permission(question: &Question, who: &str, careful: bool, paint: Paint) -> Panel {
    let mut choices = vec![
        Choice::new("Allow once", "y yes"),
        Choice::new("Always allow", "a always"),
        Choice::new("Reject", "n no").or_say("what should it do instead? enter alone only says no"),
    ];
    let every_time = question.wish.rule.is_empty().then(|| {
        choices.remove(1);
        Line::words(paint.dim("This is asked every time."))
    });
    let reject = choices.len() - 1;
    let sentence = wish(question);
    // The command says it all.
    let sentence = (sentence != "run this command").then(|| Line::said(&paint.bold(&sentence)));
    let lines = sentence
        .into_iter()
        .chain(subject(question, paint))
        .chain(every_time);
    Panel::new("△ Permission required", choices)
        .from(who)
        .about(lines.collect())
        .at((!careful).then_some(0))
        .escaping_to(reject)
}

/// `trouble` is why the last answer to it did not work.
fn always(question: &Question, who: &str, trouble: Option<&str>, paint: Paint) -> Panel {
    let cancel = Choice::new("Cancel", "n no");
    let lasts = &question.wish.lasts;
    let (choices, more) = match lasts {
        Lasts::OnceTrusted(_) => (
            vec![
                Choice::new("Until this chat ends", "y yes"),
                Choice::new("Keep it for this project", "k keep"),
                cancel,
            ],
            Some("To keep it, you have to trust this folder. That is asked next."),
        ),
        Lasts::ThisChat | Lasts::ForGood => (vec![Choice::new("Confirm", "y yes"), cancel], None),
    };
    let trouble = trouble.map(|why| Line::words(paint.red(&plain(why))));
    let lines = trouble
        .into_iter()
        .chain(from_now_on(question, lasts, paint));
    let lines = lines.chain(more.map(Line::words));
    Panel::new("△ Always allow?", choices)
        .from(who)
        .about(lines.collect())
}

/// Exactly what would be allowed, and how long. Where that is still open, the choices say it.
pub fn from_now_on(question: &Question, lasts: &Lasts, paint: Paint) -> Lines {
    let rule = visible(&question.wish.rule);
    let is_agent = question.wish.call.name == "agent";
    let first = match (lasts, is_agent) {
        (Lasts::ForGood, true) => "From now on, in this project and without asking:",
        (Lasts::ForGood, false) => "From now on, this runs in this project without asking:",
        (Lasts::ThisChat, true) => "Until this chat ends, without asking:",
        (Lasts::ThisChat, false) => "Until this chat ends, this runs without asking:",
        (Lasts::OnceTrusted(_), true) => "How long does this hold, without asking?",
        (Lasts::OnceTrusted(_), false) => "How long may this run without asking?",
    };
    let mut lines = vec![Line::words(first), Line::blank()];
    lines.extend(meaning(&rule).into_iter().map(|line| match line {
        Meaning::Words(text) => Line::said(&text),
        Meaning::Exact(text) => Line::code(paint.bold(&paint.yellow(&text))).behind("  ", "  "),
    }));
    if let Value::String(_) = question.wish.call.arguments["cwd"] {
        // The rule holds the command alone.
        lines.push(Line::words(
            "in any folder, not only in the one it asks for now",
        ));
    }
    lines.push(Line::blank());
    let saved = match lasts {
        Lasts::ForGood => "Saved as the rule",
        Lasts::ThisChat | Lasts::OnceTrusted(_) => "This is the rule",
    };
    lines.push(Line::words(paint.dim(&format!(
        "{saved} {}. A rule that forbids something still wins.",
        one_line(&rule)
    ))));
    lines
}

enum Meaning {
    Words(String),
    Exact(String),
}

/// A rule such as `bash(cargo test*)`, in words.
fn meaning(rule: &str) -> Vec<Meaning> {
    if rule.starts_with("agent(") {
        // One rule for each of them.
        let each = rule.split(") ").map(|one| {
            let name = one.strip_prefix("agent(").unwrap_or(one);
            let name = name.strip_suffix(')').unwrap_or(name);
            let name = one_line(name);
            let may = match backends::asks_at_best(&name) {
                Asks::Tool => format!("{name} may start in a team. There it changes files in a copy of its own, and the result comes into your files. On its own in a chat it still asks before each change, unless you let it edit freely."),
                Asks::Itself => format!("{name} may start, also on its own. In a team it changes files in a copy of its own, and the result comes into your files. On its own in a chat, a version that can ask still asks before each change, unless you let it edit freely. An older one changes files and runs commands without asking."),
                Asks::No => format!("{name} may start, also on its own. It changes files and runs commands without asking."),
            };
            Meaning::Words(may)
        });
        return each.collect();
    }
    let inside = rule.strip_suffix(')').and_then(|rule| rule.split_once('('));
    let Some((tool, what)) = inside else {
        return vec![
            Meaning::Words("every use of".into()),
            Meaning::Exact(one_line(rule)),
        ];
    };
    let open = what.replace("\\*", "").contains('*');
    // The stars of the rule are left as they are, and those of the command lose their mark.
    let shown = if open {
        what.to_owned()
    } else {
        what.replace("\\*", "*")
    };
    let words = match (tool, open) {
        ("read", _) => "reading",
        ("edit", _) => "every change to",
        ("fetch", _) => "every page from",
        (_, true) if covers_usual(what) => "this command with its usual options, in this project",
        (_, true) => "every command that looks like this, with anything in the place of *",
        (_, false) => "only exactly this",
    };
    let exact = shown.lines().map(|line| Meaning::Exact(line.into()));
    [Meaning::Words(words.into())]
        .into_iter()
        .chain(exact)
        .collect()
}

/// The rule in one line. One for a single long command only repeats what stands above it.
fn in_short(rule: &str) -> String {
    const LONG: usize = 100;
    let any = rule.replace("\\*", "").contains('*');
    let long = rule.contains('\n') || text::width(rule) > LONG;
    match long && !any && rule.starts_with("bash(") {
        true => "exactly this".into(),
        false => one_line(rule),
    }
}

/// Why this is a question, with what else it would do where that is not below the call.
fn reason(question: &Question) -> String {
    let wish = &question.wish;
    match beside(wish) {
        Some(_) => why_asked(&wish.call, &wish.reason),
        None => why_asked(&wish.call, &format!("{}{}", wish.reason, wish.more)),
    }
}

/// What it wants to do: `edit a.rs`.
fn wish(question: &Question) -> String {
    let reason = reason(question);
    let what = reason.strip_prefix(&format!("{}: ", question.wish.call.name));
    what.map_or(reason.clone(), String::from)
}

/// The whole command, or the change itself: this is what gets approved, so nothing is left out. Below it what
/// else it would do, and last what the agent says for itself.
fn subject(question: &Question, paint: Paint) -> Lines {
    let change = matches!(question.wish.call.name.as_str(), "edit" | "write");
    let wish = wish(question);
    let preview = preview(&question.wish).unwrap_or_default();
    let mut lines = preview
        .lines()
        .map(|line| line.strip_prefix("  ").unwrap_or(line))
        .peekable();
    if change {
        // The first one is the name of the file, which is already in the sentence.
        lines.next_if(|line| wish.ends_with(&format!(" {line}")));
    }
    let lines = lines.map(|line| {
        let line = line.replace('\t', "    ");
        Line::code(match line.get(..2) {
            Some("- ") if change => paint.red(&line),
            Some("+ ") if change => paint.green(&line),
            None if change => paint.dim(&line),
            _ => line,
        })
    });
    let more = beside(&question.wish).map(|more| Line::said(&paint.bold(&more)));
    let says = own_words(&question.wish).map(|says| Line::said(&paint.dim(&says)));
    lines.chain(more).chain(says).collect()
}

/// The question as it stays in the conversation: `claude wants to run this command`.
pub fn about(question: &Question, who: &str, paint: Paint) -> Lines {
    let reason = reason(question);
    let sentence = match reason.strip_prefix(&format!("{}: ", question.wish.call.name)) {
        Some(what) => format!("{who} wants to {what}"),
        // Anything else is a sentence already.
        None => reason,
    };
    let sentence = Line::said(&paint.bold(&sentence));
    [sentence]
        .into_iter()
        .chain(subject(question, paint))
        .collect()
}

/// A question and its answer, held together by a bar on their left.
fn card(paint: Paint, lines: Lines, answer: &str) -> Lines {
    let [first, next, last] = ["╭ ", "│ ", "╰ "].map(|sign| paint.yellow(sign));
    let lines = lines.into_iter().enumerate();
    let lines = lines.map(|(n, line)| line.behind(if n == 0 { &first } else { &next }, &next));
    lines
        .chain([Line::words(answer).behind(&last, "  ")])
        .collect()
}

#[cfg(test)]
#[path = "question_tests.rs"]
mod tests;
