//! One way to run a child: own session, bounded pipes, nothing left behind.

use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::time::{Instant, sleep_until, timeout};
use tokio_util::sync::CancellationToken;

/// Longest stdout line kept; longer ones are dropped whole.
const MAX_LINE: usize = 8 << 20;
const MAX_STDERR: usize = 8 << 10;
const GRACE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum End {
    Exited,
    Cancelled,
    TimedOut,
    /// No output for the whole idle limit.
    Stalled,
}

pub(crate) struct Finished {
    pub end: End,
    pub status: ExitStatus,
    pub stderr: String,
}

/// Remove provider keys and the variables that tie a child to the current agent session.
pub(crate) fn scrub_env(command: &mut Command) {
    for (_, name) in crate::auth::ENV_KEYS {
        command.env_remove(name);
    }
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(is_session_var) {
            command.env_remove(&name);
        }
    }
}

fn is_session_var(name: &str) -> bool {
    // The OAuth token and the cloud-provider switches are the user's sign-in, not session state.
    let sign_in = name == "CLAUDE_CODE_OAUTH_TOKEN" || name.starts_with("CLAUDE_CODE_USE_");
    !sign_in
        && (name.starts_with("CLAUDE_CODE_")
            || matches!(
                name,
                "CLAUDECODE" | "CLAUDE_PID" | "CLAUDE_EFFORT" | "AI_AGENT"
            )
            || matches!(name, "GIT_DIR" | "GIT_WORK_TREE" | "GIT_INDEX_FILE"))
}

/// Put the child in its own session: no terminal, so a password prompt fails at once instead of
/// freezing, and its own process group, so `Group` reaches what it starts. Editors and pagers
/// return at once too, unless the user chose one.
pub(crate) fn detach(command: &mut Command) {
    for (name, value) in [
        ("GIT_EDITOR", "true"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("PAGER", "cat"),
        // Without a terminal ssh would open a window instead.
        ("SSH_ASKPASS_REQUIRE", "never"),
    ] {
        if std::env::var_os(name).is_none() {
            command.env(name, value);
        }
    }
    // It names the user's terminal, where a password prompt would draw over the chat.
    command.env_remove("GPG_TTY");
    // SAFETY: setsid is async-signal-safe and touches only the new child.
    unsafe {
        command.pre_exec(|| match libc::setsid() {
            -1 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
}

/// A child started after `detach`. Dropping it kills everything the child left running.
// shortcut: a process that left the session and whose own parent has exited cannot be traced;
// mark children through their environment if that ever happens in practice.
pub(crate) struct Group(pub Option<u32>);

impl Group {
    fn pid(&self) -> Option<i32> {
        self.0
            .and_then(|id| i32::try_from(id).ok())
            .filter(|pid| *pid > 1)
    }

    fn signal(&self, signal: i32) {
        if let Some(pid) = self.pid() {
            // SAFETY: kill(2) takes plain integers; a gone group only yields ESRCH.
            unsafe { libc::kill(-pid, signal) };
        }
    }

    /// Collected before a kill: once the parent dies its detached children cannot be traced.
    fn strays(&self) -> Vec<i32> {
        self.pid()
            .map(|pid| below(pid, &processes()))
            .unwrap_or_default()
    }

    /// The group, and descendants that left it.
    pub(crate) fn kill(&self) {
        let strays = self.strays();
        self.signal(libc::SIGKILL);
        kill_each(&strays);
    }

    /// TERM, a grace period so the child can stop its own helpers, then KILL.
    async fn stop(&self, child: &mut Child) {
        let strays = self.strays();
        self.signal(libc::SIGTERM);
        let _ = timeout(GRACE, child.wait()).await;
        self.signal(libc::SIGKILL);
        kill_each(&strays);
        let _ = child.kill().await;
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

/// For an exit that runs no destructors: nothing Varuna started may go on without it.
pub(crate) fn kill_all() {
    let own = i32::try_from(std::process::id()).unwrap_or(0);
    if own > 1 {
        let children = below(own, &processes());
        for child in &children {
            // SAFETY: as in `Group::signal`. Only a child that leads a group has one with its number,
            // and the group still holds helpers whose own parent has already ended.
            unsafe { libc::kill(-child, libc::SIGKILL) };
        }
        kill_each(&children);
    }
}

fn kill_each(pids: &[i32]) {
    for pid in pids {
        // SAFETY: as in `Group::signal`.
        unsafe { libc::kill(*pid, libc::SIGKILL) };
    }
}

/// A process without a terminal, so not the user's shell, whose working directory is in `dir`.
/// A Varuna that was killed outright leaves its agents running there.
pub(crate) fn at_work_in(dir: &Path) -> Option<i32> {
    let dir = dir.canonicalize().ok()?;
    let Ok(processes) = std::fs::read_dir("/proc") else {
        // macOS has no /proc.
        let folders = printed_by("lsof", &["-n", "-a", "-d", "cwd", "-Fpn"]);
        return working_in(&dir, &folders).into_iter().find(|pid| {
            let terminal = printed_by("ps", &["-o", "tty=", "-p", &pid.to_string()]);
            terminal.trim_start().starts_with('?')
        });
    };
    processes.flatten().find_map(|entry| {
        let pid = entry.file_name().to_str()?.parse().ok()?;
        let cwd = std::fs::read_link(entry.path().join("cwd")).ok()?;
        let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
        let terminal = stat.rsplit_once(')')?.1.split_whitespace().nth(4)?;
        (cwd.starts_with(&dir) && terminal == "0").then_some(pid)
    })
}

/// The processes whose working directory is in `dir`, from the output of `lsof -d cwd -Fpn`.
pub(super) fn working_in(dir: &Path, lsof: &str) -> Vec<i32> {
    let mut pid: Option<i32> = None;
    let mut found = Vec::new();
    for line in lsof.lines() {
        match line.split_at_checked(1) {
            Some(("p", id)) => pid = id.parse().ok(),
            Some(("n", folder)) if Path::new(folder).starts_with(dir) => found.extend(pid),
            _ => {}
        }
    }
    found
}

/// Empty when the program cannot run. `lsof` fails too when it could not see everything.
fn printed_by(program: &str, args: &[&str]) -> String {
    std::process::Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        .unwrap_or_default()
}

/// `(pid, parent)` of every process.
fn processes() -> Vec<(i32, i32)> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        // macOS has no /proc.
        return parse_ps(&printed_by("ps", &["-axo", "pid,ppid"]));
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let pid: i32 = entry.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
            let parent = stat.rsplit_once(')')?.1.split_whitespace().nth(1)?;
            Some((pid, parent.parse().ok()?))
        })
        .collect()
}

pub(super) fn parse_ps(text: &str) -> Vec<(i32, i32)> {
    text.lines()
        .filter_map(|line| {
            let mut ids = line.split_whitespace().map(str::parse);
            Some((ids.next()?.ok()?, ids.next()?.ok()?))
        })
        .collect()
}

/// Every process below `root`, including those that started their own group.
pub(super) fn below(root: i32, table: &[(i32, i32)]) -> Vec<i32> {
    let mut found = vec![root];
    let mut next = 0;
    while next < found.len() {
        let parent = found[next];
        found.extend(
            table
                .iter()
                .filter(|(_, p)| *p == parent)
                .map(|(pid, _)| *pid),
        );
        next += 1;
    }
    found.split_off(1)
}

/// Run to completion, cancellation, timeout or `idle` time without output. The child is reaped and its group killed on return.
pub(crate) async fn run(
    command: Command,
    input: Option<Vec<u8>>,
    limit: Duration,
    idle: Option<Duration>,
    cancel: &CancellationToken,
    on_line: impl FnMut(&[u8]) + Send,
) -> std::io::Result<Finished> {
    run_unless_busy(command, input, limit, idle, &|| false, cancel, on_line).await
}

/// `run`, for a child that may be silent because it waits for us: `busy` says so.
pub(crate) async fn run_unless_busy(
    mut command: Command,
    input: Option<Vec<u8>>,
    limit: Duration,
    idle: Option<Duration>,
    busy: &(dyn Fn() -> bool + Sync),
    cancel: &CancellationToken,
    mut on_line: impl FnMut(&[u8]) + Send,
) -> std::io::Result<Finished> {
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    detach(&mut command);
    let mut child = command.spawn()?;
    let mut group = Group(child.id());

    if let (Some(mut stdin), Some(input)) = (child.stdin.take(), input) {
        // A child that never reads must not block the output loop.
        tokio::spawn(async move {
            let _ = stdin.write_all(&input).await;
        });
    }
    let stderr = child.stderr.take();
    let mut errors = tokio::spawn(async move {
        let mut tail = Vec::new();
        let Some(mut pipe) = stderr else { return tail };
        let mut chunk = [0; 4096];
        while let Ok(n @ 1..) = pipe.read(&mut chunk).await {
            tail.extend_from_slice(&chunk[..n]);
            if tail.len() > MAX_STDERR {
                tail.drain(..tail.len() - MAX_STDERR);
            }
        }
        tail
    });

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("no stdout pipe"))?;
    let mut chunk = vec![0; 16 << 10];
    let mut line = Vec::new();
    let mut oversized = false;
    let mut deadline = Instant::now() + limit;
    let quiet_until = |now: Instant| now + idle.unwrap_or(limit);
    let mut stalled_at = quiet_until(Instant::now());
    let mut exited = false;
    let end = loop {
        tokio::select! {
            () = cancel.cancelled() => break End::Cancelled,
            () = sleep_until(deadline) => break if exited { End::Exited } else { End::TimedOut },
            () = sleep_until(stalled_at), if idle.is_some() && !exited => {
                if !busy() {
                    break End::Stalled;
                }
                stalled_at = quiet_until(Instant::now());
            }
            read = stdout.read(&mut chunk) => {
                let n = read?;
                stalled_at = quiet_until(Instant::now());
                if n == 0 {
                    break End::Exited;
                }
                for &byte in &chunk[..n] {
                    if byte == b'\n' {
                        if !std::mem::take(&mut oversized) {
                            on_line(&line);
                        }
                        line.clear();
                    } else if line.len() < MAX_LINE {
                        line.push(byte);
                    } else {
                        oversized = true;
                    }
                }
            }
            _ = child.wait(), if !exited => {
                // A grandchild may hold the pipe open; give the rest of the output a moment.
                exited = true;
                deadline = Instant::now() + Duration::from_millis(500);
            }
        }
    };
    if !line.is_empty() && !oversized {
        on_line(&line);
    }
    // Stdout can close before the process ends, so the deadline and cancel still apply here.
    let end = if end == End::Exited && !exited {
        tokio::select! {
            () = cancel.cancelled() => End::Cancelled,
            () = sleep_until(deadline) => End::TimedOut,
            _ = child.wait() => End::Exited,
        }
    } else {
        end
    };
    if end == End::Exited {
        group.signal(libc::SIGKILL);
    } else {
        group.stop(&mut child).await;
    }
    group.0 = None;
    let status = child.wait().await?;
    let stderr = match timeout(Duration::from_secs(1), &mut errors).await {
        Ok(tail) => String::from_utf8_lossy(&tail.unwrap_or_default()).into_owned(),
        Err(_) => {
            errors.abort();
            String::new()
        }
    };
    Ok(Finished {
        end,
        status,
        stderr,
    })
}

/// Cut on a character boundary, keeping the start.
pub(crate) fn clip(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[truncated]", &text[..end])
}
