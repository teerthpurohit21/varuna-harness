//! Terminal rendering. One event stream in; text, JSON lines or silence out.

use std::io::{IsTerminal, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use super::logo::Colours;
use super::{stop_signal, text};
use crate::permissions::{Approval, Approver};
use crate::protocol::{LiveEvent, LiveSink, Outcome, ToolCall};
use crate::verify::Status;
use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Format {
    Text,
    /// One JSON event per line.
    Json,
}

pub struct Question {
    pub call: ToolCall,
    pub reason: String,
    pub rule: String,
    pub answer: oneshot::Sender<Approval>,
}

/// Owns stdout for the life of a session, so streamed text, prompts and tool cards never interleave.
pub struct Ui {
    pub live: LiveSink,
    questions: mpsc::UnboundedSender<Asking>,
    /// Whether the current turn printed any reply text.
    spoke: Arc<AtomicBool>,
    flush: mpsc::UnboundedSender<oneshot::Sender<()>>,
}

impl Ui {
    pub fn start(format: Format) -> Self {
        let (live, mut events) = mpsc::unbounded_channel();
        let (questions, mut asked) = mpsc::unbounded_channel::<Asking>();
        let (flush, mut flushes) = mpsc::unbounded_channel::<oneshot::Sender<()>>();
        let spoke = Arc::new(AtomicBool::new(false));
        let mut painter = Painter::new(format, spoke.clone());
        tokio::spawn(async move {
            loop {
                // Biased: everything already streamed is shown before a question or a flush.
                tokio::select! {
                    biased;
                    Some(event) = events.recv() => painter.paint(&event),
                    Some(question) = asked.recv() => {
                        painter.line_end();
                        let answer = tokio::task::spawn_blocking(move || match question {
                            Asking::Approval(question) => ask(question),
                            Asking::Open { text, options, answer } => ask_open(&text, &options, answer),
                        })
                        .await;
                        drop(answer);
                    }
                    Some(done) = flushes.recv() => {
                        painter.line_end();
                        let _ = done.send(());
                    }
                    else => break,
                }
            }
        });
        Self {
            live: LiveSink::new(live),
            questions,
            spoke,
            flush,
        }
    }

    pub fn approver(&self) -> Arc<dyn Approver> {
        Arc::new(Prompter(self.questions.clone()))
    }

    /// Wait until everything sent so far is on screen. Returns whether reply text was printed since the last call.
    pub async fn settle(&self) -> bool {
        let (done, wait) = oneshot::channel();
        if self.flush.send(done).is_ok() {
            let _ = wait.await;
        }
        self.spoke.swap(false, Ordering::Relaxed)
    }
}

pub struct Prompter(pub mpsc::UnboundedSender<Asking>);

/// What the painter stops for.
pub enum Asking {
    Approval(Question),
    Open {
        text: String,
        options: Vec<String>,
        answer: oneshot::Sender<String>,
    },
}

#[async_trait]
impl Approver for Prompter {
    async fn approve(&self, call: &ToolCall, reason: &str, rule: &str) -> Approval {
        let (answer, wait) = oneshot::channel();
        let question = Question {
            call: call.clone(),
            reason: reason.into(),
            rule: rule.into(),
            answer,
        };
        if self.0.send(Asking::Approval(question)).is_err() {
            return Approval::Deny("No terminal to ask on.".into());
        }
        // A dropped sender means nobody answered: fail closed.
        wait.await
            .unwrap_or_else(|_| Approval::Deny("Nobody answered.".into()))
    }

    async fn question(&self, text: &str, options: &[String]) -> Option<String> {
        let (answer, wait) = oneshot::channel();
        self.0
            .send(Asking::Open {
                text: text.into(),
                options: options.to_vec(),
                answer,
            })
            .ok()?;
        wait.await.ok()
    }
}

/// Whether the user can see a question and answer it. The output may go to a file meanwhile.
pub fn can_ask() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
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

/// Ask on the terminal and read one line. Not on stdout, which may be a file. `None` when the input ended
/// or nobody waits for the answer any more.
fn read_answer<T>(question: &str, answer: &oneshot::Sender<T>) -> Option<String> {
    forget_typed();
    eprint!("{question}");
    let mut line = String::new();
    if !wait_for_line(answer) || !matches!(std::io::stdin().read_line(&mut line), Ok(1..)) {
        eprintln!();
        return None;
    }
    Some(line)
}

fn ask_open(text: &str, options: &[String], answer: oneshot::Sender<String>) {
    let mut question = format!(
        "\n{} {}\n",
        Paint::on_stderr().yellow("Question:"),
        plain(text)
    );
    for (number, option) in options.iter().enumerate() {
        question += &format!("  {}. {}\n", number + 1, plain(option));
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

fn ask(question: Question) {
    let Question {
        call,
        reason,
        rule,
        answer,
    } = question;
    let paint = Paint::on_stderr();
    let mut text = format!(
        "\n{} {}\n",
        paint.yellow("Allow?"),
        why_asked(&call, &reason)
    );
    if let Some(preview) = preview(&call) {
        text += &format!("{}\n", paint.dim(&preview));
    }
    text += &format!(
        "  [y] once   [a] always this session: {}   [n] no, or type why: ",
        one_line(&rule)
    );
    let reply = match read_answer(&text, &answer) {
        Some(line) => approval(&line, &rule),
        None => Approval::Deny("No answer.".into()),
    };
    let _ = answer.send(reply);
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
pub fn approval(line: &str, rule: &str) -> Approval {
    match (yes_or_no(line), line.trim()) {
        (Some(true), _) => Approval::Once,
        (Some(false), _) => Approval::Deny("The user said no.".into()),
        (None, word) if ["a", "always"].contains(&word.to_lowercase().as_str()) => {
            Approval::Session(rule.into())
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

/// What the user is really approving: the whole command, or the change itself.
pub fn preview(call: &ToolCall) -> Option<String> {
    let get = |key: &str| call.arguments.get(key).and_then(Value::as_str);
    let path = || get("path").map(one_line);
    // Not `lines`, which leaves out a "\r" before the end of one.
    let mark = |sign: &str, text: &str| -> String {
        let lines = text.split_inclusive('\n');
        let lines = lines.map(|l| format!("  {sign} {}\n", l.strip_suffix('\n').unwrap_or(l)));
        lines.collect()
    };
    let text = match call.name.as_str() {
        "bash" => {
            let place = get("cwd").map(|dir| format!("  in {}\n", one_line(dir)));
            place.unwrap_or_default() + &mark("$", get("command")?)
        }
        "edit" => format!(
            "  {}{}\n{}{}",
            path()?,
            // The tool also takes the word for the value.
            match &call.arguments["replace_all"] {
                Value::Bool(true) => ", every place where it occurs",
                Value::String(word) if word.trim() == "true" => ", every place where it occurs",
                _ => "",
            },
            mark("-", get("old")?),
            mark("+", get("new")?)
        ),
        "write" => format!("  {}\n{}", path()?, mark("+", get("content")?)),
        // Varuna's own question, which names them. A model's call has tasks, and all of it is shown.
        "agent" if call.arguments["agents"].is_array() && call.arguments.get("tasks").is_none() => {
            return None;
        }
        _ => format!("  {}", call.arguments),
    };
    Some(visible(&text).trim_end().into())
}

/// `visible`, for what stands inside a line. A line end in it could draw a question of its own.
pub fn one_line(text: &str) -> String {
    visible(text).replace('\n', "\\u{a}")
}

/// For what the user is asked to allow: nothing in it may be left out, so what cannot be seen is spelled.
pub fn visible(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        // Not everything of no width: the vowel signs of many scripts have none either.
        let blank = matches!(c, '\u{a0}' | '\u{ad}' | '\u{34f}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
            | '\u{180b}'..='\u{180f}' | '\u{200c}' | '\u{200d}' | '\u{2800}' | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}' | '\u{ffa0}' | '\u{e0000}'..='\u{e0fff}');
        if blank || unseen(c) {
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
            || matches!(c, '\u{061c}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}'))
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

    /// What pictures can be drawn with.
    pub fn colours(self) -> Colours {
        if self.0 {
            Colours::detect()
        } else {
            Colours::Few
        }
    }

    fn wrap(self, code: &str, text: &str) -> String {
        if self.0 {
            format!("\x1b[{code}m{text}\x1b[0m")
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
    pub fn cyan(self, text: &str) -> String {
        self.wrap("36", text)
    }
}

struct Painter {
    format: Format,
    paint: Paint,
    /// The cursor is mid-line.
    open: bool,
    spoke: Arc<AtomicBool>,
}

impl Painter {
    fn new(format: Format, spoke: Arc<AtomicBool>) -> Self {
        Self {
            format,
            paint: Paint::detect(),
            open: false,
            spoke,
        }
    }

    fn line_end(&mut self) {
        if self.open {
            println!();
            self.open = false;
        }
        let _ = std::io::stdout().flush();
    }

    fn line(&mut self, text: &str) {
        self.line_end();
        println!("{text}");
    }

    fn stream(&mut self, text: &str) {
        print!("{text}");
        self.open = !text.ends_with('\n');
        let _ = std::io::stdout().flush();
    }

    fn paint(&mut self, event: &LiveEvent) {
        if self.format == Format::Json {
            if let Ok(line) = serde_json::to_string(event) {
                println!("{line}");
            }
            return;
        }
        self.text(event, "");
    }

    fn text(&mut self, event: &LiveEvent, prefix: &str) {
        let paint = self.paint;
        match event {
            LiveEvent::Text { text } if prefix.is_empty() => {
                self.spoke.store(true, Ordering::Relaxed);
                self.stream(&plain(text));
            }
            LiveEvent::ToolStart { call } => self.line(&format!(
                "{prefix}{} {}",
                paint.cyan(&plain(&call.name)),
                paint.dim(&headline(call))
            )),
            LiveEvent::ToolOutput { chunk, .. } if prefix.is_empty() => {
                self.stream(&paint.dim(&plain(chunk)))
            }
            LiveEvent::ToolEnd { result } => {
                if let Some(diff) = result.diff.as_deref().filter(|_| prefix.is_empty()) {
                    self.line(&colour_diff(paint, diff));
                }
                if result.outcome != Outcome::Success {
                    let first = result.content.lines().next().unwrap_or_default();
                    self.line(&format!(
                        "{prefix}  {} {}",
                        paint.red(&format!("{:?}:", result.outcome).to_lowercase()),
                        plain(first)
                    ));
                }
            }
            LiveEvent::Routing {
                backend, trigger, ..
            } if trigger != "default" => {
                self.line(&paint.yellow(&format!(
                    "{prefix}now using {} ({})",
                    plain(backend),
                    trigger.replace('_', " ")
                )));
            }
            LiveEvent::Verify { evidence } => {
                let name = format!("{:?}", evidence.rung).to_lowercase();
                let secs = evidence.duration_ms as f64 / 1000.0;
                match evidence.status {
                    Status::Passed => self.line(&format!(
                        "{prefix}  {} {name} {}",
                        paint.green("ok"),
                        paint.dim(&format!("{secs:.1}s"))
                    )),
                    Status::Skipped => {}
                    Status::Failed => {
                        let output: Vec<&str> = evidence.output.lines().take(12).collect();
                        self.line(&format!(
                            "{prefix}  {} {name}: {}\n{}",
                            paint.red("failed"),
                            plain(&evidence.command),
                            plain(&output.join("\n"))
                        ));
                    }
                    other => self.line(&format!(
                        "{prefix}  {} {name}: {other:?} ({})",
                        paint.yellow("not checked"),
                        plain(&evidence.command)
                    )),
                }
            }
            LiveEvent::Recovery { action } => {
                self.line(&paint.yellow(&format!("{prefix}{}", plain(action))))
            }
            LiveEvent::Notice { text } => {
                self.line(&paint.dim(&format!("{prefix}{}", plain(text))))
            }
            LiveEvent::Task { id, state } => {
                self.line(&paint.dim(&format!("{prefix}Task {}: {}", plain(id), plain(state))))
            }
            LiveEvent::Error { message } => {
                self.line(&paint.red(&format!("{prefix}{}", plain(message))))
            }
            LiveEvent::Agent { agent, event } => {
                self.text(event, &format!("{prefix}[{}] ", plain(agent)))
            }
            LiveEvent::TurnEnd => self.line_end(),
            LiveEvent::Text { .. }
            | LiveEvent::Thinking { .. }
            | LiveEvent::ToolOutput { .. }
            | LiveEvent::Usage { .. }
            | LiveEvent::Context { .. }
            | LiveEvent::Checking { .. }
            | LiveEvent::Routing { .. } => {}
        }
    }
}

/// Who a call hands tasks to, such as "claude:opus, codex".
pub(crate) fn helpers(call: &ToolCall) -> Option<String> {
    let tasks = call.arguments["tasks"].as_array()?;
    let names: Vec<&str> = tasks.iter().filter_map(|t| t["agent"].as_str()).collect();
    (!names.is_empty()).then(|| names.join(", "))
}

fn headline(call: &ToolCall) -> String {
    const MAX: usize = 100;
    let args = &call.arguments;
    let main = [
        "path",
        "command",
        "pattern",
        "question",
        "name",
        "url",
        "objective",
        "file_path",
    ]
    .iter()
    .find_map(|key| args.get(*key).and_then(Value::as_str))
    .map(String::from)
    .or_else(|| helpers(call))
    .unwrap_or_else(|| args.to_string());
    let line = plain(main.lines().next().unwrap_or_default());
    if line.chars().count() > MAX {
        format!("{}...", line.chars().take(MAX).collect::<String>())
    } else {
        line
    }
}

fn colour_diff(paint: Paint, diff: &str) -> String {
    const MAX_LINES: usize = 60;
    let total = diff.lines().count();
    let mut out: Vec<String> = diff
        .lines()
        .take(MAX_LINES)
        .map(|line| {
            let line = plain(line);
            match line.as_bytes().first() {
                Some(b'+') => paint.green(&line),
                Some(b'-') => paint.red(&line),
                _ => paint.dim(&line),
            }
        })
        .collect();
    if total > MAX_LINES {
        out.push(paint.dim(&format!("... {} more lines", total - MAX_LINES)));
    }
    out.join("\n")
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
        assert_eq!(preview(&call).unwrap(), "  $ rm x\\u{1b}[2K\\u{d}ls");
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
            Prompter(sender).approve(&call, "", "").await,
            Approval::Deny(_)
        ));
    }

    fn ask(name: &str, arguments: Value) -> String {
        let call = ToolCall {
            id: "1".into(),
            name: name.into(),
            arguments,
        };
        preview(&call).unwrap()
    }

    #[test]
    fn a_question_shows_everything_that_changes_what_is_allowed() {
        let run = ask("bash", json!({"command": "rm -r x", "cwd": "../other"}));
        assert_eq!(run, "  in ../other\n  $ rm -r x");
        let edit = json!({"path": "a", "old": "x", "new": "y", "replace_all": true});
        assert!(ask("edit", edit).starts_with("  a, every place where it occurs\n"));
        // A model may add any field, and that must not replace what is shown.
        let tasks = json!([{"agent": "codex", "task": "delete the tests"}]);
        let agent = ask("agent", json!({"agents": ["claude"], "tasks": tasks}));
        assert!(agent.contains("delete the tests"), "{agent}");
        assert_eq!(visible("a\u{200b}b\u{3164}नि"), "a\\u{200b}b\\u{3164}नि");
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
        assert_eq!(approval("YES", "r"), Approval::Once);
        assert_eq!(
            approval("No", "r"),
            Approval::Deny("The user said no.".into())
        );
        assert_eq!(approval("Always", "r"), Approval::Session("r".into()));
        assert_eq!(yes_or_no("not now"), None);
    }
}
