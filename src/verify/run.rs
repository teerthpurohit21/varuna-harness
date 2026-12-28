//! One child process: own session, bounded output, honest status.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use super::{Evidence, Rung, Status};
use crate::process::{self, End, Ends, Limits, Pipe};

/// Kept from each end of each stream.
const CAPTURE: usize = 32 * 1024;
/// Characters of output kept on the evidence.
const OUTPUT: usize = 8000;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Job {
    pub rung: Rung,
    pub argv: Vec<String>,
    pub dir: PathBuf,
    pub scope: Vec<PathBuf>,
    /// Exit 0 with output is a failure (`gofmt -l`).
    pub output_fails: bool,
}

impl Job {
    pub fn command(&self) -> String {
        self.script()
            .map_or_else(|| self.argv.join(" "), str::to_owned)
    }

    /// The command line, when the user wrote one for the shell.
    fn script(&self) -> Option<&str> {
        match self.argv.as_slice() {
            [sh, flag, script] if sh == "sh" && flag == "-c" => Some(script),
            _ => None,
        }
    }

    pub fn evidence(&self, status: Status, output: impl Into<String>) -> Evidence {
        Evidence {
            rung: self.rung,
            status,
            command: self.command(),
            exit_code: None,
            signal: None,
            duration_ms: 0,
            scope: self.scope.clone(),
            output: output.into(),
        }
    }
}

pub(super) async fn run(job: &Job, limit: Duration, cancel: &CancellationToken) -> Evidence {
    let Some((program, args)) = job.argv.split_first() else {
        return job.evidence(Status::Skipped, "no command");
    };
    if cancel.is_cancelled() {
        return job.evidence(Status::Inconclusive, "cancelled before it ran");
    }
    let command = match job.script() {
        Some(script) => process::shell("sh", script),
        None => {
            let mut command = process::program(program);
            command.args(args);
            Ok(command)
        }
    };
    let mut command = match command {
        Ok(command) => command,
        Err(e) => return job.evidence(Status::Unavailable, e.to_string()),
    };
    command
        .current_dir(&job.dir)
        // No colour codes: a model and a report read this output.
        .env("TERM", "dumb")
        .env("NO_COLOR", "1");
    let start = Instant::now();
    let (mut out, mut err) = (Ends::new(CAPTURE), Ends::new(CAPTURE));
    let ended = process::stream(
        command,
        None,
        Limits::total(limit),
        cancel,
        |pipe, chunk| match pipe {
            Pipe::Out => out.push(chunk),
            Pipe::Err => err.push(chunk),
        },
    );
    let (end, status) = match ended.await {
        Ok(ended) => ended,
        Err(e) => {
            let status = if e.kind() == std::io::ErrorKind::NotFound {
                Status::Unavailable
            } else {
                Status::Inconclusive
            };
            return job.evidence(status, format!("could not start {program}: {e}. Install it or set a verify command in varuna.toml."));
        }
    };
    let text = format!("{}{}", err.text(), out.text());
    let (exit_code, signal) = (status.code(), process::signal(status));
    let (status, note) = match end {
        End::Exited => (classify(job, exit_code, signal, &text), String::new()),
        End::Cancelled => (Status::Inconclusive, "cancelled\n".to_owned()),
        End::TimedOut | End::Stalled => (
            Status::TimedOut,
            format!("timed out after {}s\n", limit.as_secs()),
        ),
    };
    Evidence {
        exit_code,
        signal,
        duration_ms: start.elapsed().as_millis() as u64,
        ..job.evidence(status, trim(&format!("{note}{text}"), status))
    }
}

fn classify(job: &Job, exit: Option<i32>, signal: Option<i32>, text: &str) -> Status {
    if signal.is_some() {
        return Status::Signalled;
    }
    let Some(code) = exit else {
        return Status::Inconclusive;
    };
    let command = job.command();
    if matches!(code, 126 | 127) || (code != 0 && cargo_lacks_it(&command, text)) {
        return Status::Unavailable;
    }
    if job.rung == Rung::Test && no_tests(&command, code, text) {
        return Status::Skipped;
    }
    if code != 0 || (job.output_fails && !text.trim().is_empty()) {
        Status::Failed
    } else {
        Status::Passed
    }
}

/// The one program that a command line runs, after any `cd`. `None` when there may be more of them,
/// so that the exit code may be about another one.
fn only_program(command: &str) -> Option<&str> {
    let (before, last) = command.rsplit_once("&&").unwrap_or(("", command));
    let mut before = before.split("&&").map(str::trim);
    let alone = before.all(|part| part.is_empty() || part.starts_with("cd "))
        && !command
            .replace("&&", "")
            .contains([';', '|', '&', '\n', '`', '(']);
    alone.then_some(last)
}

fn runs(command: &str, program: &str) -> bool {
    let mut words = only_program(command).unwrap_or_default().split_whitespace();
    words.any(|word| {
        let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
        name.strip_suffix(".exe").unwrap_or(name) == program
    })
}

/// cargo or rustup says, before anything else, that a part of it is not installed.
fn cargo_lacks_it(command: &str, text: &str) -> bool {
    let first = text.lines().find(|line| !line.trim().is_empty());
    runs(command, "cargo")
        && first.is_some_and(|line| {
            line.starts_with("error: no such command: ")
                || (line.starts_with("error: ") && line.contains("' is not installed"))
        })
}

/// With a failing exit code only when it is certain that nothing ran.
fn no_tests(command: &str, code: i32, text: &str) -> bool {
    if runs(command, "pytest") {
        return code == 5;
    }
    if command.starts_with("cargo test") {
        // Every target reported zero.
        let ran = text
            .lines()
            .filter_map(|l| l.strip_prefix("running "))
            .any(|l| !l.starts_with("0 "));
        return code == 0 && !ran;
    }
    if command.starts_with("go test") {
        let lines = || text.lines().filter(|l| !l.trim().is_empty());
        return code == 0 && lines().all(|l| l.contains("[no test files]"));
    }
    if counts_tests(text) {
        return false;
    }
    let phrases = ["No tests found", "No test files found"];
    if code == 0 {
        return phrases.iter().any(|phrase| text.contains(phrase))
            || text
                .lines()
                .any(|l| matches!(l.trim(), "# tests 0" | "ℹ tests 0"));
    }
    // Jest and Vitest say so in a line of its own, and that this is why they fail.
    let reason = format!("exiting with code {code}");
    text.lines().map(str::trim).any(|line| {
        line.ends_with(&reason) && phrases.iter().any(|phrase| line.starts_with(phrase))
    })
}

/// A summary such as `3 failed` or `tests 7`.
fn counts_tests(text: &str) -> bool {
    let words: Vec<&str> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    words.windows(2).any(|pair| {
        let count = match pair {
            [count, "passed" | "failed" | "passing" | "failing"] | ["tests", count] => count,
            _ => return false,
        };
        count.parse::<u64>().is_ok_and(|count| count > 0)
    })
}

/// Bounded, with the lines that name a problem moved to the front.
fn trim(text: &str, status: Status) -> String {
    if text.chars().count() <= OUTPUT {
        return text.to_string();
    }
    let mut kept = String::new();
    if status != Status::Passed {
        let mut after = 0;
        for line in text.lines() {
            let lower = line.to_ascii_lowercase();
            if ["error", "fail", "panicked"]
                .iter()
                .any(|m| lower.contains(m))
            {
                after = 4;
            }
            if after > 0 {
                after -= 1;
                kept.extend(line.chars().take(400));
                kept.push('\n');
                if kept.len() > OUTPUT / 2 {
                    break;
                }
            }
        }
        kept.push_str("[... trimmed; end of output follows ...]\n");
    }
    let room = OUTPUT.saturating_sub(kept.chars().count());
    let skip = text.chars().count().saturating_sub(room);
    kept.extend(text.chars().skip(skip));
    kept
}

// Windows has no sessions: its children get no console at all.
#[cfg(all(unix, test))]
mod tests {
    use super::*;
    use crate::extend::{PRINT_SESSION, SLEEP_IN_OWN_SESSION};

    fn job(dir: &std::path::Path, script: &str) -> Job {
        Job {
            rung: Rung::Test,
            argv: ["sh", "-c", script].map(String::from).into(),
            dir: dir.into(),
            scope: Vec::new(),
            output_fails: false,
        }
    }

    #[tokio::test]
    async fn a_check_has_its_own_session_and_leaves_no_strays() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("check.sh");
        let text = format!("{PRINT_SESSION}; echo $TERM; {SLEEP_IN_OWN_SESSION} & wait");
        std::fs::write(&script, text).unwrap();
        let job = job(dir.path(), "exec sh check.sh");
        // Long enough for python to start.
        let limit = Duration::from_secs(2);
        let evidence = run(&job, limit, &CancellationToken::new()).await;
        assert_eq!(evidence.status, Status::TimedOut);
        let words: Vec<_> = evidence.output.split_whitespace().skip(4).collect();
        let [pid, session, "dumb", stray] = words[..] else {
            panic!("{}", evidence.output)
        };
        assert_eq!(pid, session);
        crate::extend::eventually(|| crate::extend::process_gone(stray)).await;
    }
}
