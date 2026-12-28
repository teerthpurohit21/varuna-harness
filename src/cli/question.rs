//! What is asked in the chat, and what each answer means. Only a clear yes allows anything.

use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::oneshot;

use super::line::{Line, Lines};
use super::panel::{Choice, Panel, Reply};
use super::text;
use super::ui::{Paint, Question, chosen, one_line, plain, preview, visible, why_asked};
use crate::backends;
use crate::permissions::Approval;
use crate::protocol::Asks;

/// Someone still typing a message must not answer a question with it. A pause this long, with the
/// question on screen, means they have seen it.
const SETTLE: Duration = Duration::from_millis(500);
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
        question: Question,
        who: String,
        sure: bool,
    },
    Model {
        lines: Lines,
        options: Vec<String>,
        answer: oneshot::Sender<String>,
    },
    Caller,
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
    },
    /// Whoever called gets the answer.
    Told(Option<Reply>),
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

    /// `careful` when the user was typing something else as the question came.
    pub fn permission(question: Question, who: &str, careful: bool, paint: Paint) -> Self {
        let panel = permission(&question, who, careful, paint);
        let to = To::Approver {
            question,
            who: who.into(),
            sure: false,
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
        let lines: Lines = plain(text).lines().map(Line::said).collect();
        let panel = match options.is_empty() {
            true => Panel::line(TITLE, "", false),
            false => Panel::list(TITLE, &options),
        };
        let panel = panel.from(who).about(lines);
        let mut card: Lines = plain(text)
            .lines()
            .map(|l| Line::said(&paint.bold(l)))
            .collect();
        card.extend(options.iter().enumerate().map(|(n, option)| {
            let number = paint.accent(&(n + 1).to_string());
            Line::words(format!("{number} {}", plain(option))).hanging(2)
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
        self.since.get_or_insert_with(Instant::now);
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
            To::Caller => std::future::pending().await,
        }
    }

    /// Nobody waits for the answer any more.
    pub fn dropped(self, paint: Paint) -> Lines {
        let lines = match &self.to {
            To::Approver { question, who, .. } => about(question, who, paint),
            To::Model { lines, .. } => lines.clone(),
            To::Caller => return Lines::new(),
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
            },
            To::Caller => After::Told(None),
        }
    }

    pub fn answered(mut self, reply: Reply, paint: Paint) -> After {
        match &mut self.to {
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
                    Some(reply) => paint.green(&plain(reply)),
                    None => paint.dim("no answer"),
                };
                if let Some(reply) = reply {
                    // Nobody waits any more when the task was stopped meanwhile.
                    let _ = answer.send(reply);
                }
                After::Done {
                    lines: card(paint, lines, &told),
                    call: Some((String::new(), true)),
                }
            }
            To::Approver {
                question,
                who,
                sure,
            } => match (reply, *sure) {
                (Reply::Said(why), _) => self.denied(&why, paint),
                (Reply::Picked(0), false) => self.allowed(Approval::Once, paint),
                (Reply::Picked(0), true) => {
                    let rule = question.wish.rule.clone();
                    self.allowed(Approval::Session(rule), paint)
                }
                (Reply::Picked(1), false) => {
                    // This says something new, so it has to be seen first as well.
                    let panel = always(question, who, paint);
                    *sure = true;
                    After::Open(Box::new(Self {
                        panel,
                        since: None,
                        ready: false,
                        ..self
                    }))
                }
                _ => {
                    let panel = permission(question, who, self.careful, paint);
                    *sure = false;
                    After::Open(Box::new(Self { panel, ..self }))
                }
            },
        }
    }

    fn allowed(self, approval: Approval, paint: Paint) -> After {
        let To::Approver { question, who, .. } = self.to else {
            return After::Told(None);
        };
        let told = match &approval {
            Approval::Session(rule) => {
                let what = in_short(&visible(rule));
                let how_long = how_long(&question);
                paint.green(&format!("yes, and always {how_long}: {what}"))
            }
            _ => paint.green("yes, once"),
        };
        let lines = card(paint, about(&question, &who, paint), &told);
        let id = question.wish.call.id.clone();
        // Nobody waits any more when the task was stopped meanwhile, and then nothing runs.
        let allowed = question.answer.send(approval).is_ok();
        After::Done {
            lines,
            call: Some((id, allowed)),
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
        }
    }
}

fn permission(question: &Question, who: &str, careful: bool, paint: Paint) -> Panel {
    let choices = vec![
        Choice::new("Allow once", "y yes"),
        Choice::new("Always allow", "a always"),
        Choice::new("Reject", "n no").or_say("what should it do instead? enter alone only says no"),
    ];
    let sentence = wish(question);
    // The command says it all.
    let sentence = (sentence != "run this command").then(|| Line::said(&paint.bold(&sentence)));
    let lines = sentence.into_iter().chain(subject(question, paint));
    Panel::new("△ Permission required", choices)
        .from(who)
        .about(lines.collect())
        .at((!careful).then_some(0))
        .escaping_to(2)
}

fn always(question: &Question, who: &str, paint: Paint) -> Panel {
    let choices = vec![
        Choice::new("Confirm", "y yes"),
        Choice::new("Cancel", "n no"),
    ];
    Panel::new("△ Always allow?", choices)
        .from(who)
        .about(from_now_on(question, paint))
}

/// Exactly what would be allowed for good.
pub fn from_now_on(question: &Question, paint: Paint) -> Lines {
    let rule = visible(&question.wish.rule);
    let how_long = how_long(question);
    let first = match question.wish.call.name.as_str() {
        "agent" => format!("From now on {how_long}, without asking:"),
        _ => format!("From now on this runs {how_long} without asking:"),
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
    let saved = if question.wish.lasts {
        "Saved as the rule"
    } else {
        "This is the rule"
    };
    lines.push(Line::words(paint.dim(&format!(
        "{saved} {}. A rule that forbids something still wins.",
        one_line(&rule)
    ))));
    lines
}

/// Where an "always" holds.
pub fn how_long(question: &Question) -> &'static str {
    match question.wish.lasts {
        true => "in this project",
        false => "until this chat ends",
    }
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

/// What it wants to do: `edit a.rs`.
fn wish(question: &Question) -> String {
    let reason = why_asked(&question.wish.call, &question.wish.reason);
    let what = reason.strip_prefix(&format!("{}: ", question.wish.call.name));
    what.map_or(reason.clone(), String::from)
}

/// The whole command, or the change itself: this is what gets approved, so nothing is left out.
fn subject(question: &Question, paint: Paint) -> Lines {
    let change = matches!(question.wish.call.name.as_str(), "edit" | "write");
    let wish = wish(question);
    let preview = preview(&question.wish.call).unwrap_or_default();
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
            _ => line,
        })
    });
    lines.collect()
}

/// The question as it stays in the conversation: `claude wants to run this command`.
pub fn about(question: &Question, who: &str, paint: Paint) -> Lines {
    let reason = why_asked(&question.wish.call, &question.wish.reason);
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
