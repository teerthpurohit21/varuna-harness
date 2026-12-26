//! One way to run a child: own process group, bounded pipes, nothing left behind.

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

/// Kills the whole group if the owning future is dropped.
struct Group(Option<i32>);

impl Group {
    #[cfg(unix)]
    fn signal(&self, signal: i32) {
        if let Some(pid) = self.0 {
            // SAFETY: kill(2) takes plain integers; a gone group only yields ESRCH.
            unsafe { libc::kill(-pid, signal) };
        }
    }

    /// TERM, a grace period so the child can stop its own helpers, then KILL.
    async fn stop(&self, child: &mut Child) {
        #[cfg(unix)]
        {
            // Collected first: once the parent dies its detached children cannot be traced.
            let strays = self.0.map(descendants).unwrap_or_default();
            self.signal(libc::SIGTERM);
            let _ = timeout(GRACE, child.wait()).await;
            self.signal(libc::SIGKILL);
            for pid in strays {
                // SAFETY: as above.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
        let _ = child.kill().await;
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        #[cfg(unix)]
        self.signal(libc::SIGKILL);
    }
}

/// Every process below `root`, including those that started their own group (Linux only).
#[cfg(unix)]
fn descendants(root: i32) -> Vec<i32> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let parents: Vec<(i32, i32)> = entries
        .flatten()
        .filter_map(|entry| {
            let pid: i32 = entry.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
            let parent = stat
                .rsplit_once(')')?
                .1
                .split_whitespace()
                .nth(1)?
                .parse()
                .ok()?;
            Some((pid, parent))
        })
        .collect();
    let mut found = vec![root];
    let mut next = 0;
    while next < found.len() {
        let parent = found[next];
        found.extend(
            parents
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
    mut command: Command,
    input: Option<Vec<u8>>,
    limit: Duration,
    idle: Option<Duration>,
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
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn()?;
    let mut group = Group(child.id().and_then(|id| i32::try_from(id).ok()));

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
            () = sleep_until(stalled_at), if idle.is_some() && !exited => break End::Stalled,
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
        #[cfg(unix)]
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
