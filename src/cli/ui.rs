//! Terminal rendering. One event stream in; text, JSON lines or silence out.

use std::io::{IsTerminal, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use crate::permissions::{Approval, Approver};
use crate::protocol::{LiveEvent, LiveSink, Outcome, ToolCall};
use crate::verify::Status;

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Format {
    Text,
    /// One JSON event per line.
    Json,
}

struct Question {
    call: ToolCall,
    reason: String,
    rule: String,
    answer: oneshot::Sender<Approval>,
}

/// Owns stdout for the life of a session, so streamed text, prompts and tool cards never interleave.
pub struct Ui {
    pub live: LiveSink,
    questions: mpsc::UnboundedSender<Question>,
    /// Whether the current turn printed any reply text.
    spoke: Arc<AtomicBool>,
    flush: mpsc::UnboundedSender<oneshot::Sender<()>>,
}

impl Ui {
    pub fn start(format: Format) -> Self {
        let (live, mut events) = mpsc::unbounded_channel();
        let (questions, mut asked) = mpsc::unbounded_channel::<Question>();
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
                        let answer = tokio::task::spawn_blocking(move || ask(question)).await;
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
        Self { live: LiveSink::new(live), questions, spoke, flush }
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

struct Prompter(mpsc::UnboundedSender<Question>);

#[async_trait]
impl Approver for Prompter {
    async fn approve(&self, call: &ToolCall, reason: &str, rule: &str) -> Approval {
        let (answer, wait) = oneshot::channel();
        let question = Question { call: call.clone(), reason: reason.into(), rule: rule.into(), answer };
        if self.0.send(question).is_err() {
            return Approval::Deny("No terminal to ask on.".into());
        }
        // A dropped sender means nobody answered: fail closed.
        wait.await.unwrap_or_else(|_| Approval::Deny("Nobody answered.".into()))
    }
}

fn ask(question: Question) {
    let Question { call, reason, rule, answer } = question;
    let paint = Paint::detect();
    println!("\n{} {}", paint.yellow("Allow?"), plain(&reason));
    if let Some(preview) = preview(&call) {
        println!("{}", paint.dim(&preview));
    }
    print!("  [y] once   [a] always this session: {}   [n] no, or type why: ", plain(&rule));
    let _ = std::io::stdout().flush();
    if !wait_for_line(&answer) {
        println!();
        return;
    }
    let mut line = String::new();
    let reply = match std::io::stdin().read_line(&mut line) {
        Ok(0) | Err(_) => Approval::Deny("No answer.".into()),
        Ok(_) => match line.trim() {
            "y" | "Y" | "yes" => Approval::Once,
            "a" | "A" | "always" => Approval::Session(rule),
            "" | "n" | "N" | "no" => Approval::Deny("The user said no.".into()),
            why => Approval::Deny(format!("The user said no: {why}")),
        },
    };
    let _ = answer.send(reply);
}

/// Wait for typed input, or give up when the turn was cancelled. Drops anything typed before the question,
/// so a stray earlier "y" cannot approve something the user has not seen.
#[cfg(unix)]
fn wait_for_line(answer: &oneshot::Sender<Approval>) -> bool {
    const POLL_MS: i32 = 100;
    // SAFETY: fd 0 is valid for the process lifetime and `poll` gets one initialised entry.
    unsafe { libc::tcflush(0, libc::TCIFLUSH) };
    loop {
        if answer.is_closed() {
            return false;
        }
        let mut fd = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
        if unsafe { libc::poll(&mut fd, 1, POLL_MS) } > 0 {
            return true;
        }
    }
}

#[cfg(not(unix))]
fn wait_for_line(_: &oneshot::Sender<Approval>) -> bool {
    true
}

/// What the user is really approving: the whole command, or the change itself.
fn preview(call: &ToolCall) -> Option<String> {
    let get = |key: &str| call.arguments.get(key).and_then(Value::as_str);
    let mark = |sign: &str, text: &str| -> String { text.lines().map(|l| format!("  {sign} {l}\n")).collect() };
    let text = match call.name.as_str() {
        "bash" => mark("$", get("command")?),
        "edit" => format!("  {}\n{}{}", get("path")?, mark("-", get("old")?), mark("+", get("new")?)),
        "write" => format!("  {}\n{}", get("path")?, mark("+", get("content")?)),
        _ => format!("  {}", call.arguments),
    };
    Some(plain(text.trim_end()))
}

/// Strip control characters and hidden ones that reorder or disguise text. Model and tool output must not be
/// able to change how an approval prompt reads. Joiners stay: Indic scripts and emoji need them.
pub fn plain(text: &str) -> String {
    let hidden = |c: char| {
        matches!(c, '\u{061c}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
    };
    text.chars().filter(|c| matches!(c, '\n' | '\t') || !(c.is_control() || hidden(*c))).collect()
}

#[derive(Clone, Copy)]
pub struct Paint(bool);

impl Paint {
    pub fn detect() -> Self {
        Self(std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none())
    }

    fn wrap(self, code: &str, text: &str) -> String {
        if self.0 { format!("\x1b[{code}m{text}\x1b[0m") } else { text.into() }
    }

    pub fn dim(self, text: &str) -> String {
        self.wrap("2", text)
    }
    pub fn bold(self, text: &str) -> String {
        self.wrap("1", text)
    }
    pub fn red(self, text: &str) -> String {
        self.wrap("31", text)
    }
    pub fn green(self, text: &str) -> String {
        self.wrap("32", text)
    }
    pub fn yellow(self, text: &str) -> String {
        self.wrap("33", text)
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
        Self { format, paint: Paint::detect(), open: false, spoke }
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
            LiveEvent::ToolStart { call } => self.line(&format!("{prefix}{} {}", paint.cyan(&call.name), paint.dim(&headline(call)))),
            LiveEvent::ToolOutput { chunk, .. } if prefix.is_empty() => self.stream(&paint.dim(&plain(chunk))),
            LiveEvent::ToolEnd { result } => {
                if let Some(diff) = result.diff.as_deref().filter(|_| prefix.is_empty()) {
                    self.line(&colour_diff(paint, diff));
                }
                if result.outcome != Outcome::Success {
                    let first = result.content.lines().next().unwrap_or_default();
                    self.line(&format!("{prefix}  {} {}", paint.red(&format!("{:?}:", result.outcome).to_lowercase()), plain(first)));
                }
            }
            LiveEvent::Routing { backend, trigger, .. } if trigger != "default" => {
                self.line(&paint.yellow(&format!("{prefix}now using {backend} ({})", trigger.replace('_', " "))));
            }
            LiveEvent::Verify { evidence } => {
                let name = format!("{:?}", evidence.rung).to_lowercase();
                let secs = evidence.duration_ms as f64 / 1000.0;
                match evidence.status {
                    Status::Passed => self.line(&format!("{prefix}  {} {name} {}", paint.green("ok"), paint.dim(&format!("{secs:.1}s")))),
                    Status::Skipped => {}
                    Status::Failed => {
                        let output: Vec<&str> = evidence.output.lines().take(12).collect();
                        self.line(&format!("{prefix}  {} {name}: {}\n{}", paint.red("failed"), evidence.command, plain(&output.join("\n"))));
                    }
                    other => self.line(&format!("{prefix}  {} {name}: {other:?} ({})", paint.yellow("not checked"), evidence.command)),
                }
            }
            LiveEvent::Recovery { action } => self.line(&paint.yellow(&format!("{prefix}{}", plain(action)))),
            LiveEvent::Notice { text } => self.line(&paint.dim(&format!("{prefix}{}", plain(text)))),
            LiveEvent::Error { message } => self.line(&paint.red(&format!("{prefix}{}", plain(message)))),
            LiveEvent::Agent { agent, event } => self.text(event, &format!("{prefix}[{agent}] ")),
            LiveEvent::TurnEnd => self.line_end(),
            LiveEvent::Text { .. } | LiveEvent::Thinking { .. } | LiveEvent::ToolOutput { .. } | LiveEvent::Usage { .. } | LiveEvent::Routing { .. } => {}
        }
    }
}

fn headline(call: &ToolCall) -> String {
    const MAX: usize = 100;
    let args = &call.arguments;
    let main = ["path", "command", "pattern", "question", "name", "url", "objective", "file_path"]
        .iter()
        .find_map(|key| args.get(*key).and_then(Value::as_str))
        .map_or_else(|| args.to_string(), String::from);
    let line = plain(main.lines().next().unwrap_or_default());
    if line.chars().count() > MAX { format!("{}...", line.chars().take(MAX).collect::<String>()) } else { line }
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
        let call = ToolCall { id: "1".into(), name: "bash".into(), arguments: json!({"command": "rm x\u{1b}[2K\rls"}) };
        assert_eq!(preview(&call).unwrap(), "  $ rm x[2Kls");
    }

    #[tokio::test]
    async fn unanswered_question_is_denied() {
        let (sender, receiver) = mpsc::unbounded_channel();
        drop(receiver);
        let call = ToolCall { id: "1".into(), name: "bash".into(), arguments: json!({}) };
        assert!(matches!(Prompter(sender).approve(&call, "", "").await, Approval::Deny(_)));
    }
}
