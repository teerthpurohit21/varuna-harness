//! One child process: own session, bounded output, honest status.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio_util::sync::CancellationToken;

use super::{Evidence, Rung, Status};
use crate::backends::agent::process::{self, Group, detach};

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

#[derive(Default)]
struct Capture {
    head: Vec<u8>,
    tail: Vec<u8>,
    dropped: bool,
}

impl Capture {
    async fn fill(&mut self, pipe: Option<impl AsyncRead + Unpin>) {
        let Some(mut pipe) = pipe else { return };
        let mut buf = [0; 8192];
        while let Ok(n @ 1..) = pipe.read(&mut buf).await {
            let take = n.min(CAPTURE - self.head.len());
            self.head.extend_from_slice(&buf[..take]);
            self.tail.extend_from_slice(&buf[take..n]);
            if self.tail.len() > 2 * CAPTURE {
                self.tail.drain(..self.tail.len() - CAPTURE);
                self.dropped = true;
            }
        }
    }

    fn text(&self) -> String {
        let gap = if self.dropped {
            "\n[... output dropped ...]\n"
        } else {
            ""
        };
        let mut bytes = self.head.clone();
        bytes.extend_from_slice(gap.as_bytes());
        bytes.extend_from_slice(&self.tail);
        String::from_utf8_lossy(&bytes).into_owned()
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
    command.current_dir(&job.dir).kill_on_drop(true);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    detach(&mut command);
    // Project code runs here and its output is recorded: keep credentials out of reach.
    for (name, _) in std::env::vars_os() {
        let upper = name.to_string_lossy().to_uppercase();
        if ["API_KEY", "TOKEN", "SECRET", "PASSWORD"]
            .iter()
            .any(|m| upper.contains(m))
        {
            command.env_remove(&name);
        }
    }
    // No colour codes: a model and a report read this output.
    command.env("TERM", "dumb").env("NO_COLOR", "1");
    let start = Instant::now();
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            let status = if e.kind() == std::io::ErrorKind::NotFound {
                Status::Unavailable
            } else {
                Status::Inconclusive
            };
            return job.evidence(status, format!("could not start {program}: {e}. Install it or set a verify command in varuna.toml."));
        }
    };
    let group = Group::of(&child);
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let (mut out, mut err) = (Capture::default(), Capture::default());
    let (ended, status) = {
        let drain = async { tokio::join!(out.fill(stdout), err.fill(stderr)) };
        tokio::pin!(drain);
        let mut drained = false;
        let deadline = tokio::time::sleep(limit);
        tokio::pin!(deadline);
        let (ended, status) = loop {
            tokio::select! {
                status = child.wait() => break (None, status.ok()),
                _ = &mut drain, if !drained => drained = true,
                _ = &mut deadline => break (Some(Status::TimedOut), None),
                _ = cancel.cancelled() => break (Some(Status::Inconclusive), None),
            }
        };
        // Stragglers would hold the pipes open and outlive us.
        drop(group);
        if ended.is_some() {
            let _ = child.wait().await;
        }
        if !drained {
            // Bounded: a grandchild that left the group may never close the pipe.
            let _ = tokio::time::timeout(Duration::from_secs(2), &mut drain).await;
        }
        (ended, status)
    };
    let text = format!("{}{}", err.text(), out.text());
    let exit_code = status.and_then(|s| s.code());
    let signal = status.and_then(process::signal);
    let status = ended.unwrap_or_else(|| classify(job, exit_code, signal, &text));
    let note = match ended {
        Some(Status::TimedOut) => format!("timed out after {}s\n", limit.as_secs()),
        Some(_) => "cancelled\n".to_string(),
        None => String::new(),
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
    let missing = code != 0
        && (text.contains("no such command:")
            || text.contains("is not installed for the toolchain")
            || text.contains("' is not installed"));
    if matches!(code, 126 | 127) || missing {
        return Status::Unavailable;
    }
    if job.rung == Rung::Test && no_tests(&job.command(), code, text) {
        return Status::Skipped;
    }
    if code != 0 || (job.output_fails && !text.trim().is_empty()) {
        Status::Failed
    } else {
        Status::Passed
    }
}

fn no_tests(command: &str, code: i32, text: &str) -> bool {
    if command.contains("pytest") {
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
    text.contains("No tests found")
        || text.contains("No test files found")
        || text
            .lines()
            .any(|l| matches!(l.trim(), "# tests 0" | "ℹ tests 0"))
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
