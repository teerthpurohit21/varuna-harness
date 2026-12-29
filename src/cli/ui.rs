//! Terminal rendering. One event stream in; text, JSON lines or silence out.

use std::io::{IsTerminal, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio::time::MissedTickBehavior;

use super::change::{changes, marked};
use super::line::{Line, Lines};
use super::live::Live;
use super::logo::Colours;
use super::question::{about, from_now_on, on_one_line, quoted};
use super::screen::size;
use super::view::View;
use super::{stop_signal, text};
use crate::permissions::{Approval, Approver, Lasts, Replaced, Wish};
use crate::protocol::{LiveEvent, LiveSink, ToolCall};
use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Format {
    Text,
    /// One JSON event per line.
    Json,
}

pub struct Question {
    pub wish: Wish,
    pub answer: oneshot::Sender<Approval>,
}

/// Owns stdout for the life of a session, so streamed text, prompts and tool cards never interleave.
pub struct Ui {
    pub live: LiveSink,
    questions: mpsc::UnboundedSender<Asking>,
    flush: mpsc::UnboundedSender<oneshot::Sender<Settled>>,
    /// It takes lines on the terminal back, so nobody else may write there.
    pub redraws: bool,
}

impl Ui {
    pub fn start(format: Format, root: &Path) -> Self {
        let (live, mut events) = mpsc::unbounded_channel();
        let (questions, mut asked) = mpsc::unbounded_channel::<Asking>();
        let (flush, mut flushes) = mpsc::unbounded_channel::<oneshot::Sender<Settled>>();
        let mut painter = Painter::new(format, root);
        let redraws = painter.live.is_some();
        tokio::spawn(async move {
            let mut beat = tokio::time::interval(BEAT);
            beat.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                // Biased: everything already streamed is shown before a question or a flush.
                tokio::select! {
                    biased;
                    Some(event) = events.recv() => painter.event(&event),
                    Some(question) = asked.recv() => {
                        painter.pause();
                        let (who, call) = match &question {
                            Asking::Approval(question) => {
                                (question.wish.who.clone(), question.wish.call.id.clone())
                            }
                            Asking::Open { who, .. } => (who.clone(), String::new()),
                        };
                        let name = painter.view.asker(who.as_deref()).to_owned();
                        let allowed = tokio::task::spawn_blocking(move || match question {
                            Asking::Approval(question) => ask(*question, &name),
                            Asking::Open { text, options, answer, .. } => {
                                ask_open(&name, &text, &options, answer);
                                true
                            }
                        })
                        .await;
                        let allowed = allowed.unwrap_or(false);
                        painter.view.answered(who.as_deref(), &call, allowed, Instant::now());
                    }
                    Some(done) = flushes.recv() => {
                        let last = painter.view.end(Instant::now());
                        painter.show(&last);
                        let _ = done.send(Settled {
                            spoke: painter.view.spoke(),
                            unchecked: painter.view.unchecked(),
                        });
                    }
                    _ = beat.tick(), if painter.moves() => painter.show(&Lines::new()),
                    else => break,
                }
            }
        });
        Self {
            live: LiveSink::new(live),
            questions,
            flush,
            redraws,
        }
    }

    pub fn approver(&self) -> Arc<dyn Approver> {
        Arc::new(Prompter(self.questions.clone()))
    }

    /// Wait until everything sent so far is on screen.
    pub async fn settle(&self) -> Settled {
        let (done, wait) = oneshot::channel();
        // The painter only ends with this, and then nothing was shown.
        let _ = self.flush.send(done);
        wait.await.unwrap_or_default()
    }

    /// Show a reply that did not arrive piece by piece.
    pub async fn reply(&self, text: &str) {
        self.live.send(LiveEvent::Text { text: text.into() });
        self.settle().await;
    }
}

/// What stands on the screen after a turn.
#[derive(Default)]
pub struct Settled {
    /// There was a reply.
    pub spoke: bool,
    /// It says that nothing checked the work.
    pub unchecked: bool,
}

pub struct Prompter(pub mpsc::UnboundedSender<Asking>);

/// What the painter stops for.
pub enum Asking {
    Approval(Box<Question>),
    Open {
        who: Option<String>,
        text: String,
        options: Vec<String>,
        answer: oneshot::Sender<String>,
    },
}

#[async_trait]
impl Approver for Prompter {
    fn lasts(&self) -> bool {
        true
    }

    async fn approve(&self, wish: Wish) -> Approval {
        let (answer, wait) = oneshot::channel();
        let question = Question { wish, answer };
        if self.0.send(Asking::Approval(Box::new(question))).is_err() {
            return Approval::Deny("No terminal to ask on.".into());
        }
        // A dropped sender means nobody answered: fail closed.
        wait.await
            .unwrap_or_else(|_| Approval::Deny("Nobody answered.".into()))
    }

    async fn question(&self, who: Option<&str>, text: &str, options: &[String]) -> Option<String> {
        let (answer, wait) = oneshot::channel();
        self.0
            .send(Asking::Open {
                who: who.map(String::from),
                text: text.into(),
                options: options.to_vec(),
                answer,
            })
            .ok()?;
        wait.await.ok()
    }
}

/// Whether the user can see a question and answer it. The output or the errors may go to a file meanwhile.
pub fn can_ask() -> bool {
    std::io::stdin().is_terminal()
        && (std::io::stderr().is_terminal() || std::io::stdout().is_terminal())
}

/// Write where the user looks, which is not always stdout.
fn say(text: &str) {
    if std::io::stderr().is_terminal() {
        eprint!("{text}");
    } else {
        print!("{text}");
        let _ = std::io::stdout().flush();
    }
}

/// Yes or no, outside the chat. Anything but a clear yes is a no.
pub async fn confirm(question: &str) -> Result<bool> {
    if !can_ask() {
        return Err(Error::Permission(format!(
            "\"{question}\" cannot be asked without a terminal, so nothing was started. Pass --yes to go ahead"
        )));
    }
    let question = format!("{question} [y/N] ");
    let (answer, wait) = oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let line = read_answer(&question, &answer);
        let _ = answer.send(line.as_deref().and_then(yes_or_no) == Some(true));
    });
    tokio::select! {
        yes = wait => Ok(yes.unwrap_or(false)),
        _ = stop_signal() => Err(Error::Cancelled),
    }
}

/// Ask on the terminal and read one line. `None` when the input ended or nobody waits for the answer any
/// more.
fn read_answer<T>(question: &str, answer: &oneshot::Sender<T>) -> Option<String> {
    forget_typed();
    say(question);
    let mut line = String::new();
    if !wait_for_line(answer) || !matches!(std::io::stdin().read_line(&mut line), Ok(1..)) {
        say("\n");
        return None;
    }
    Some(line)
}

fn ask_open(who: &str, text: &str, options: &[String], answer: oneshot::Sender<String>) {
    let paint = Paint::on_terminal();
    let mut question = format!(
        "\n{}\n{}",
        paint.yellow(&format!("Question from {}:", plain(who))),
        indented(quoted(text, who, paint), paint)
    );
    for (number, option) in options.iter().enumerate() {
        question += &format!("  {}. {}\n", number + 1, on_one_line(option));
    }
    question += if options.is_empty() {
        "  > "
    } else {
        "  a number, or your own answer: "
    };
    let line = read_answer(&question, &answer).unwrap_or_default();
    if let Some(reply) = chosen(line.trim(), options) {
        let _ = answer.send(reply);
    }
}

/// What the typed line means. An empty one is no answer.
pub fn chosen(line: &str, options: &[String]) -> Option<String> {
    let picked = line
        .parse::<usize>()
        .ok()
        .and_then(|n| options.get(n.checked_sub(1)?))
        .cloned();
    picked.or_else(|| (!line.is_empty()).then(|| line.into()))
}

/// Returns whether the call may run.
fn ask(question: Question, who: &str) -> bool {
    let reply = decide(&question, who, Paint::on_terminal(), |text| {
        read_answer(text, &question.answer)
    });
    let allowed = !matches!(reply, Approval::Deny(_));
    // Nobody waits any more when the task was stopped meanwhile.
    question.answer.send(reply).is_ok() && allowed
}

/// Asks with `read`, which gives back the typed line. What is allowed for good is confirmed first.
fn decide(
    question: &Question,
    who: &str,
    paint: Paint,
    mut read: impl FnMut(&str) -> Option<String>,
) -> Approval {
    let (lasts, more) = match &question.wish.lasts {
        Lasts::OnceTrusted(_) => (
            Lasts::ThisChat,
            Some("To keep it for this project, run `varuna trust` first."),
        ),
        lasts => (lasts.clone(), None),
    };
    let how_long = match lasts {
        Lasts::ForGood => "in this project",
        _ => "until this chat ends",
    };
    let always = match question.wish.rule.as_str() {
        "" => String::new(),
        _ => format!("[a] always {how_long}   "),
    };
    let asked = format!(
        "\n{}\n{}  [y] once   {always}[n] no, or type why: ",
        paint.yellow("Permission required"),
        indented(about(question, who, paint), paint),
    );
    let meaning = from_now_on(question, &lasts, paint).into_iter();
    let sure = format!(
        "\n{}  [y] confirm   [n] back: ",
        indented(meaning.chain(more.map(Line::words)).collect(), paint)
    );
    while let Some(line) = read(&asked) {
        let reply = approval(&line, &question.wish);
        if !matches!(reply, Approval::Session(_) | Approval::Always(_)) {
            return reply;
        }
        match read(&sure).as_deref().map(yes_or_no) {
            Some(Some(true)) => return reply,
            Some(_) => {}
            None => break,
        }
    }
    Approval::Deny("No answer.".into())
}

fn indented(lines: Lines, paint: Paint) -> String {
    let wide = size().0;
    let lines = lines.into_iter().map(|line| line.behind("  ", "  "));
    lines.map(|line| line.printed(paint, wide)).collect()
}

/// A plain yes or no. `None` is anything else, such as a wish or a reason.
pub fn yes_or_no(line: &str) -> Option<bool> {
    match line.trim().to_lowercase().as_str() {
        "y" | "yes" => Some(true),
        "" | "n" | "no" => Some(false),
        _ => None,
    }
}

/// What the typed line allows. Only the exact words do; anything else is a reason to say no.
fn approval(line: &str, wish: &Wish) -> Approval {
    match (yes_or_no(line), line.trim()) {
        (Some(true), _) => Approval::Once,
        (Some(false), _) => Approval::Deny("The user said no.".into()),
        (None, word)
            if !wish.rule.is_empty() && ["a", "always"].contains(&word.to_lowercase().as_str()) =>
        {
            wish.always()
        }
        (None, why) => Approval::Deny(format!("The user said no: {why}")),
    }
}

/// Drop what was typed so far, so a stray earlier "y" cannot approve something the user has not seen.
fn forget_typed() {
    #[cfg(unix)]
    // SAFETY: a plain call on fd 0, which stays open for the process lifetime.
    unsafe {
        libc::tcflush(0, libc::TCIFLUSH)
    };
    #[cfg(windows)]
    // SAFETY: the same for the standard input's handle.
    unsafe {
        windows_sys::Win32::System::Console::FlushConsoleInputBuffer(
            std::os::windows::io::AsRawHandle::as_raw_handle(&std::io::stdin()),
        )
    };
}

/// Wait for typed input, or give up when the turn was cancelled.
#[cfg(unix)]
fn wait_for_line<T>(answer: &oneshot::Sender<T>) -> bool {
    const POLL_MS: i32 = 100;
    loop {
        if answer.is_closed() {
            return false;
        }
        let mut fd = libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `poll` gets one initialised entry.
        if unsafe { libc::poll(&mut fd, 1, POLL_MS) } > 0 {
            return true;
        }
    }
}

#[cfg(windows)]
fn wait_for_line<T>(answer: &oneshot::Sender<T>) -> bool {
    use windows_sys::Win32::System::Console::{
        INPUT_RECORD, KEY_EVENT, PeekConsoleInputW, ReadConsoleInputW,
    };
    const POLL: std::time::Duration = std::time::Duration::from_millis(100);
    let console = std::os::windows::io::AsRawHandle::as_raw_handle(&std::io::stdin());
    while !answer.is_closed() {
        let (mut record, mut count) = (INPUT_RECORD::default(), 0);
        // SAFETY: the standard input stays open for the process lifetime, and the calls get one record to
        // fill and a count.
        if unsafe { PeekConsoleInputW(console, &mut record, 1, &mut count) } == 0 {
            // Not a console.
            return true;
        }
        if count == 0 {
            std::thread::sleep(POLL);
            continue;
        }
        // SAFETY: `EventType` says which part of the union the system filled.
        let pressed = u32::from(record.EventType) == KEY_EVENT
            && unsafe { record.Event.KeyEvent }.bKeyDown != 0;
        if pressed {
            return true;
        }
        // The release of an earlier key, or the mouse.
        unsafe { ReadConsoleInputW(console, &mut record, 1, &mut count) };
    }
    false
}

/// The reason for a question. A command stands below it in full, so it is not repeated here.
pub fn why_asked(call: &ToolCall, reason: &str) -> String {
    let command = call.arguments["command"].as_str().unwrap_or_default();
    one_line(&reason.replace(&format!("run `{command}`"), "run this command"))
}

/// About three rows: enough for a reason, and too little to push the call away.
const MAX_OWN_WORDS: usize = 240;

/// What else a call would do, for a line of its own below the call. `None` when it stands in the sentence:
/// only a command comes before everything else, because all that its agent adds can be long.
pub fn beside(wish: &Wish) -> Option<String> {
    let is_command = wish.call.name == "bash";
    let more = wish.more.trim_start_matches(", ");
    (is_command && !more.is_empty()).then(|| one_line(more))
}

/// What the agent says for itself, cut to a few rows. It is no fact, so that is no loss.
pub fn own_words(wish: &Wish) -> Option<String> {
    let words: Vec<&str> = wish.says.split_whitespace().collect();
    let words = one_line(&words.join(" "));
    let (kept, cut) = match words.char_indices().nth(MAX_OWN_WORDS) {
        Some((at, _)) => words.split_at(at),
        None => (words.as_str(), ""),
    };
    let more = match cut.chars().count() {
        0 => String::new(),
        more => format!("… ({more} more characters)"),
    };
    (!kept.is_empty()).then(|| format!("It says: {kept}{more}"))
}

/// What the user is really approving: the whole command, or the change itself.
pub fn preview(wish: &Wish) -> Option<String> {
    let call = &wish.call;
    let get = |key: &str| call.arguments.get(key).and_then(Value::as_str);
    let path = || get("path").map(one_line);
    // Not `lines`, which leaves out a "\r" before the end of one.
    let mark = |sign: &str, text: &str| -> String {
        let lines = text.split_inclusive('\n');
        lines.map(|line| marked(sign, line)).collect()
    };
    let text = match call.name.as_str() {
        "bash" => {
            let place = get("cwd").map(|dir| format!("  in {}\n", one_line(dir)));
            let how = match is_true(&call.arguments["background"]) {
                true => "  in the background, so it goes on after the answer\n",
                false => "",
            };
            place.unwrap_or_default() + how + &mark("$", get("command")?)
        }
        "edit" => format!(
            "  {}{}\n{}",
            path()?,
            match is_true(&call.arguments["replace_all"]) {
                true => ", every place where it occurs",
                false => "",
            },
            changes(get("old")?, get("new")?)
        ),
        "write" => {
            let content = get("content")?;
            let change = match &wish.replaces {
                Some(Replaced::Text(now)) if now == content => {
                    "  The file has exactly this in it already.\n".into()
                }
                Some(Replaced::Text(now)) => changes(now, content),
                Some(Replaced::Unseen(what)) => marked("-", what) + &mark("+", content),
                None => mark("+", content),
            };
            format!("  {}\n{change}", path()?)
        }
        // Varuna's own question, which names them. A model's call has tasks, and all of it is shown.
        "agent" if call.arguments["agents"].is_array() && call.arguments.get("tasks").is_none() => {
            return None;
        }
        // All of it is in the sentence, in words.
        "codex_permissions" => return None,
        _ => format!("  {}", call.arguments),
    };
    Some(visible(&text).trim_end().into())
}

/// The tools also take the word for the value.
fn is_true(value: &Value) -> bool {
    matches!(value, Value::Bool(true)) || value.as_str().is_some_and(|word| word.trim() == "true")
}

/// `visible`, for what stands inside a line. A line end in it could draw a question of its own.
pub fn one_line(text: &str) -> String {
    visible(text).replace('\n', "\\u{a}")
}

/// For what the user is asked to allow: nothing in it may be left out, so what cannot be seen is spelled,
/// and so is what only looks like a blank or that a terminal may draw over.
pub fn visible(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        // Not everything of no width: the vowel signs of many scripts have none either.
        let hidden = matches!(c, '\u{ad}' | '\u{34f}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
            | '\u{180b}'..='\u{180f}' | '\u{200c}' | '\u{200d}' | '\u{2800}' | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}' | '\u{ffa0}' | '\u{e0000}'..='\u{e0fff}');
        let blank = c != ' ' && c.is_whitespace() && !matches!(c, '\n' | '\t');
        let colour_of_a_hand = matches!(c, '\u{1f3fb}'..='\u{1f3ff}');
        if hidden || blank || colour_of_a_hand || unseen(c) {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

fn unseen(c: char) -> bool {
    !matches!(c, '\n' | '\t')
        && (c.is_control()
            || matches!(c, '\u{061c}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff0}'..='\u{fffb}'
                | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}'))
}

/// Strip control characters and hidden ones that reorder or disguise text. Model and tool output must not be
/// able to change how an approval prompt reads. Joiners stay: Indic scripts and emoji need them.
pub fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        // A whole colour or cursor code, not only the character that starts it.
        if c == '\x1b' && chars.next_if_eq(&'[').is_some() {
            chars.by_ref().find(|c| ('@'..='~').contains(c));
        } else if !unseen(c) {
            out.push(c);
        }
    }
    out
}

const KEY_NAMES: [&str; 4] = ["enter", "shift-tab", "ctrl-o", "/login"];

#[derive(Clone, Copy)]
pub struct Paint(bool);

impl Paint {
    pub fn detect() -> Self {
        Self::on(std::io::stdout().is_terminal())
    }

    pub fn on_stderr() -> Self {
        Self::on(std::io::stderr().is_terminal())
    }

    /// For what goes to a terminal whichever stream that is.
    fn on_terminal() -> Self {
        Self::on(true)
    }

    fn on(terminal: bool) -> Self {
        let wanted = terminal && std::env::var_os("NO_COLOR").is_none();
        // Asking also turns colours on: a Windows console starts with them off.
        #[cfg(windows)]
        let wanted = wanted && crossterm::ansi_support::supports_ansi();
        Self(wanted)
    }

    #[cfg(test)]
    pub fn none() -> Self {
        Self(false)
    }

    #[cfg(test)]
    pub fn full() -> Self {
        Self(true)
    }

    /// What pictures can be drawn with.
    pub fn colours(self) -> Colours {
        if self.0 {
            Colours::detect()
        } else {
            Colours::Few
        }
    }

    fn wrap(self, code: &str, text: &str) -> String {
        const OFF: &str = "\x1b[0m";
        if self.0 {
            // What stands inside may have a colour of its own, which ends before this does.
            let text = text.replace(OFF, &format!("{OFF}\x1b[{code}m"));
            format!("\x1b[{code}m{text}{OFF}")
        } else {
            text.into()
        }
    }

    pub fn dim(self, text: &str) -> String {
        self.wrap("2", text)
    }
    pub fn bold(self, text: &str) -> String {
        self.wrap("1", text)
    }
    pub fn italic(self, text: &str) -> String {
        self.wrap("3", text)
    }
    /// Coral.
    pub fn red(self, text: &str) -> String {
        self.wrap("38;5;203", text)
    }
    /// Sea green.
    pub fn green(self, text: &str) -> String {
        self.wrap("38;5;72", text)
    }
    /// The gold of the crown.
    pub fn yellow(self, text: &str) -> String {
        self.wrap("38;5;179", text)
    }
    /// The user's own words, in a band with half a row of air above and below. Both colours are set, so
    /// it can be read on a light window too.
    pub fn band(self, rows: &[String], width: usize) -> Vec<String> {
        if !self.0 {
            return [rows, &[String::new()]].concat();
        }
        let edge = |half: &str| self.wrap("38;5;236", &half.repeat(width));
        let words = rows.iter().map(|row| text::pad(row, width));
        let words = words.map(|row| self.wrap("48;5;236;38;5;255", &row));
        [edge("▄")]
            .into_iter()
            .chain(words)
            .chain([edge("▀")])
            .collect()
    }
    pub fn violet(self, text: &str) -> String {
        self.wrap("38;5;140", text)
    }
    /// Every vendor keeps one colour, so it is clear at a glance who speaks.
    pub fn agent(self, name: &str, text: &str) -> String {
        match name.split([':', '-', '/']).next() {
            Some("claude") => self.wrap("38;5;173", text),
            Some("codex") => self.green(text),
            Some("agy") => self.violet(text),
            _ => self.accent(text),
        }
    }
    /// `y yes   n no`: the keys stand out, what they do does not.
    pub fn keys(self, choices: &str) -> String {
        let parts = choices.split("   ").map(|part| match part.split_once(' ') {
            Some((key, what)) if key.chars().count() < 4 || KEY_NAMES.contains(&key) => {
                format!("{} {}", self.accent(key), self.dim(what))
            }
            _ => self.dim(part),
        });
        parts.collect::<Vec<_>>().join("   ")
    }
    /// Water blue. The one colour that means "this is Varuna, or this is where you are".
    pub fn accent(self, text: &str) -> String {
        self.wrap("38;5;75", text)
    }
    /// In the accent, with a light that runs along the letters.
    pub fn ripple(self, text: &str, time: Duration) -> String {
        const STEP_MS: u128 = 100;
        /// Letters the light is away between two runs.
        const REST: usize = 8;
        if !self.0 {
            return text.into();
        }
        let steps = usize::try_from(time.as_millis() / STEP_MS).unwrap_or(0);
        let light = steps % (text.chars().count() + REST);
        let letters = text.chars().enumerate().map(|(at, letter)| {
            let letter = letter.to_string();
            match at.abs_diff(light) {
                0 => self.wrap("1;38;5;195", &letter),
                1 => self.wrap("38;5;153", &letter),
                _ => self.accent(&letter),
            }
        });
        letters.collect()
    }
    /// Paler than the accent, for code inside a sentence.
    pub fn code(self, text: &str) -> String {
        self.wrap("38;5;109", text)
    }
}

/// How often the line about what is going on is drawn again.
const BEAT: Duration = Duration::from_millis(100);

/// Prints what the view makes of the events. Every step is shown whole, because nothing can be opened later.
struct Painter {
    format: Format,
    view: View,
    /// What is going on, under the finished steps. Only a terminal can take lines back.
    live: Option<Live>,
    size: (usize, usize),
    /// Before the first event others still write to the terminal.
    begun: bool,
}

impl Painter {
    fn new(format: Format, root: &Path) -> Self {
        let terminal = std::io::stdout().is_terminal();
        let size = match terminal {
            true => size(),
            false => (usize::MAX, usize::MAX),
        };
        let mut view = View::new(Paint::detect(), root);
        view.details = true;
        view.raw = !terminal;
        view.stop_key = "ctrl-c";
        view.begin(Instant::now());
        let live = format == Format::Text && terminal && redraws();
        Self {
            format,
            view,
            live: live.then(Live::default),
            size,
            begun: false,
        }
    }

    fn moves(&self) -> bool {
        self.begun && self.live.is_some()
    }

    /// Print finished lines, and what is going on under them.
    fn show(&mut self, lines: &Lines) {
        let paint = self.view.paint();
        let Some(live) = &mut self.live else {
            let printed = lines.iter().map(|line| line.printed(paint, self.size.0));
            print!("{}", printed.collect::<String>());
            // `print` ends the program when the output is closed. A full disk says so there as well.
            let _ = std::io::stdout().flush();
            return;
        };
        let size = size();
        if size != self.size {
            live.resized(size.0);
            self.size = size;
        }
        let lines = lines.iter().map(|line| line.printed(paint, size.0));
        let now = self.view.live(Instant::now(), size);
        // The cursor stays visible, so nothing has to bring it back however the program ends.
        let cursor = (now.len().saturating_sub(1), 0);
        live.draw(&lines.collect::<String>(), &now, Some(cursor), size);
    }

    /// Finish what is open and leave the terminal to a question.
    fn pause(&mut self) {
        let lines = self.view.pause();
        let Some(live) = &mut self.live else {
            return self.show(&lines);
        };
        let paint = self.view.paint();
        let lines = lines.iter().map(|line| line.printed(paint, self.size.0));
        live.draw(&lines.collect::<String>(), &[], None, self.size);
    }

    fn event(&mut self, event: &LiveEvent) {
        if self.format == Format::Json {
            if let Ok(line) = serde_json::to_string(event) {
                println!("{line}");
            }
            return;
        }
        self.begun = true;
        if matches!(event, LiveEvent::Thinking { .. }) {
            return;
        }
        // For the user, also when the answer goes into a file.
        if let LiveEvent::Notice { text } = event {
            self.pause();
            eprintln!("{}", plain(text));
            return;
        }
        if let LiveEvent::Routing {
            backend, trigger, ..
        } = event
            && let Some(variable) = trigger.strip_prefix("env:")
        {
            self.pause();
            let (model, variable) = (plain(backend), plain(variable));
            eprintln!("Using {model}, because {variable} is set. Pick another with --model.");
        }
        let mut lines = self.view.event(event, Instant::now());
        // The row of checks would wait for the last one, and nothing here says that they run.
        if matches!(event, LiveEvent::Verify { .. }) {
            lines.extend(self.view.pause());
        }
        self.show(&lines);
    }
}

/// Whether the terminal understands the codes that take lines back.
fn redraws() -> bool {
    #[cfg(windows)]
    if !crossterm::ansi_support::supports_ansi() {
        return false;
    }
    std::env::var_os("TERM").is_none_or(|term| term != "dumb")
}

/// Who a call hands tasks to, such as "claude:opus, codex".
pub(crate) fn helpers(call: &ToolCall) -> Option<String> {
    let tasks = call.arguments["tasks"].as_array()?;
    let agents = tasks.iter().filter_map(|t| t["agent"].as_str());
    let names = crate::swarm::names(agents.map(str::trim));
    (!names.is_empty()).then(|| names.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn control_characters_cannot_reach_the_prompt() {
        let call = ToolCall {
            id: "1".into(),
            name: "bash".into(),
            arguments: json!({"command": "rm x\u{1b}[2K\rls"}),
        };
        let wish = Wish::new(&call, "", "");
        assert_eq!(preview(&wish).unwrap(), "  $ rm x\\u{1b}[2K\\u{d}ls");
    }

    #[test]
    fn hidden_characters_are_shown_as_nothing() {
        assert_eq!(plain("rm \u{202e}cod.txt\u{200b} ok"), "rm cod.txt ok");
        assert_eq!(plain("नमस्ते क्\u{200d}ष"), "नमस्ते क्\u{200d}ष");
        assert_eq!(plain("\x1b[1;31merror\x1b[0m: no\x1b[2K"), "error: no");
        // A question about permission leaves nothing out.
        assert_eq!(
            visible("rm \u{202e}cod\x1b[8m"),
            "rm \\u{202e}cod\\u{1b}[8m"
        );
    }

    #[test]
    fn a_number_picks_an_option() {
        let options = ["red".to_string(), "blue".to_string()];
        let read = |line| chosen(line, &options);
        assert_eq!(
            [read("2"), read("green"), read("3")],
            [Some("blue".into()), Some("green".into()), Some("3".into())]
        );
        assert_eq!((read(""), read("0")), (None, Some("0".into())));
    }

    #[tokio::test]
    async fn unanswered_question_is_denied() {
        let (sender, receiver) = mpsc::unbounded_channel();
        drop(receiver);
        let call = ToolCall {
            id: "1".into(),
            name: "bash".into(),
            arguments: json!({}),
        };
        assert!(matches!(
            Prompter(sender).approve(Wish::new(&call, "", "")).await,
            Approval::Deny(_)
        ));
    }

    fn ask(name: &str, arguments: Value) -> String {
        let call = ToolCall {
            id: "1".into(),
            name: name.into(),
            arguments,
        };
        preview(&Wish::new(&call, "", "")).unwrap()
    }

    /// What was asked, and what the typed lines lead to.
    fn typed(lines: &[&str]) -> (Vec<String>, Approval) {
        typed_for("bash(echo hi)", Lasts::ForGood, lines)
    }

    fn typed_for(rule: &str, lasts: Lasts, lines: &[&str]) -> (Vec<String>, Approval) {
        let call = ToolCall {
            id: "1".into(),
            name: "bash".into(),
            arguments: json!({"command": "echo hi"}),
        };
        let wish = Wish::new(&call, "bash: run this command", rule);
        let question = Question {
            wish: Wish { lasts, ..wish },
            answer: oneshot::channel().0,
        };
        let (mut lines, mut asked) = (lines.iter(), Vec::new());
        let reply = decide(&question, "claude", Paint::none(), |text| {
            asked.push(text.to_owned());
            lines.next().map(|line| (*line).to_owned())
        });
        (asked, reply)
    }

    #[test]
    fn a_question_outside_the_chat_says_who_asks_for_what() {
        let (asked, reply) = typed(&["y"]);
        assert!(asked[0].contains("claude wants to run this command\n  $ echo hi\n"));
        assert_eq!((asked.len(), reply), (1, Approval::Once));
    }

    #[test]
    fn always_is_confirmed_outside_the_chat_too() {
        let (asked, reply) = typed(&["a", "y"]);
        assert!(
            asked[1].contains("in this project without asking") && asked[1].contains("echo hi")
        );
        assert_eq!(reply, Approval::Always("bash(echo hi)".into()));
        let (asked, reply) = typed(&["a", "", "no"]);
        assert_eq!(asked[0], asked[2], "it goes back to the first question");
        assert_eq!(reply, Approval::Deny("The user said no.".into()));
        assert_eq!(typed(&["a"]).1, Approval::Deny("No answer.".into()));
    }

    #[test]
    fn what_is_asked_every_time_has_no_always_outside_the_chat_either() {
        let (asked, reply) = typed_for("", Lasts::ForGood, &["a"]);
        assert!(!asked[0].contains("always"), "{}", asked[0]);
        assert!(matches!(reply, Approval::Deny(_)));
        assert_eq!(typed_for("", Lasts::ForGood, &["y"]).1, Approval::Once);
    }

    #[test]
    fn outside_the_chat_a_folder_without_trust_keeps_no_always_and_says_how_it_would() {
        let files = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let project = crate::workspace::Workspace::at(files[0].path()).unwrap();
        let project = crate::permissions::Saved::in_folder(files[1].path(), &project, false);
        let (asked, reply) = typed_for("bash(echo hi)", Lasts::OnceTrusted(project), &["a", "y"]);
        assert!(asked[0].contains("always until this chat ends"));
        assert!(
            asked[1].contains("Until this chat ends") && asked[1].contains("`varuna trust`"),
            "{}",
            asked[1]
        );
        assert_eq!(reply, Approval::Session("bash(echo hi)".into()));
    }

    #[test]
    fn a_question_shows_everything_that_changes_what_is_allowed() {
        let run = ask("bash", json!({"command": "rm -r x", "cwd": "../other"}));
        assert_eq!(run, "  in ../other\n  $ rm -r x");
        for yes in [json!(true), json!("true")] {
            let server = ask("bash", json!({"command": "npm start", "background": yes}));
            let (how, command) = server.split_once('\n').unwrap();
            assert!(how.contains("in the background"), "{how}");
            assert_eq!(command, "  $ npm start");
        }
        let edit = json!({"path": "a", "old": "x", "new": "y", "replace_all": true});
        assert!(ask("edit", edit).starts_with("  a, every place where it occurs\n"));
        // A model may add any field, and that must not replace what is shown.
        let tasks = json!([{"agent": "codex", "task": "delete the tests"}]);
        let agent = ask("agent", json!({"agents": ["claude"], "tasks": tasks}));
        assert!(agent.contains("delete the tests"), "{agent}");
        assert_eq!(visible("a\u{200b}b\u{3164}नि"), "a\\u{200b}b\\u{3164}नि");
        // Old switches of direction and shape, and the marks around a note between the lines.
        for hidden in ['\u{206a}', '\u{206f}', '\u{fff9}', '\u{fffb}', '\u{1d173}'] {
            assert_eq!(
                visible(&hidden.to_string()),
                hidden.escape_unicode().to_string()
            );
            assert_eq!(plain(&hidden.to_string()), "");
        }
        // Blanks of another width, which a shell does not take for one, and the colour of a hand.
        assert_eq!(visible("rm\u{2003}a"), "rm\\u{2003}a");
        assert_eq!(visible("rm\u{3000}a"), "rm\\u{3000}a");
        assert_eq!(visible("👍🏽"), "👍\\u{1f3fd}");
    }

    #[test]
    fn a_question_spells_the_line_ends_that_a_terminal_would_hide() {
        let run = ask(
            "bash",
            json!({"command": "touch real\r\nls\n", "cwd": "a\nb"}),
        );
        assert_eq!(run, "  in a\\u{a}b\n  $ touch real\\u{d}\n  $ ls");
        let write = ask("write", json!({"path": "a\nb", "content": ""}));
        assert_eq!(write, "  a\\u{a}b");
    }

    #[test]
    fn yes_and_no_work_in_any_case() {
        for (word, answer) in [
            ("YES", Approval::Once),
            ("No", Approval::Deny("The user said no.".into())),
        ] {
            assert_eq!(typed(&[word]).1, answer);
        }
        assert_eq!(typed(&["Always", "Y"]).1, typed(&["a", "y"]).1);
        assert_eq!(yes_or_no("not now"), None);
    }

    /// A long block with one new word in it is read at a glance, and still nothing is left out.
    #[test]
    fn a_change_shows_the_lines_that_stay_only_once() {
        let call = ToolCall {
            id: "1".into(),
            name: "edit".into(),
            arguments: json!({"path": "a.rs", "old": "one\ntwo\nthree\n", "new": "one\n2\nthree\nfour\n"}),
        };
        assert_eq!(
            preview(&Wish::new(&call, "", "")).unwrap(),
            "  a.rs\n    one\n  - two\n  + 2\n    three\n  + four"
        );
    }
}
