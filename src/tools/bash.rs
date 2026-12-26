//! Shell commands in their own session. What they leave running is killed when the call ends.

use std::collections::VecDeque;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::mpsc;

use super::{MAX_OUTPUT_BYTES, Subject, Tool, ToolCtx, ToolOutput};
use super::{int_arg, opt_str, spec, str_arg};
use crate::backends::agent::process::{Group, detach};
use crate::protocol::{LiveEvent, ToolSpec};
use crate::workspace::Workspace;
use crate::{Error, Result};

const KEEP: usize = super::SAVED_BYTES / 2 - 500;
/// How long to wait for the pipes to close once the group is dead.
const DRAIN: Duration = Duration::from_millis(500);

/// The first and last `KEEP` bytes.
#[derive(Default)]
struct Capture {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    dropped: usize,
}

impl Capture {
    fn push(&mut self, chunk: &[u8]) {
        let room = (KEEP - self.head.len()).min(chunk.len());
        self.head.extend_from_slice(&chunk[..room]);
        self.tail.extend(&chunk[room..]);
        let excess = self.tail.len().saturating_sub(KEEP);
        self.tail.drain(..excess);
        self.dropped += excess;
    }

    fn text(mut self) -> String {
        if self.dropped > 0 {
            let note = format!("\n[... {} bytes omitted ...]\n", self.dropped);
            self.head.extend_from_slice(note.as_bytes());
        }
        self.head.extend(self.tail);
        String::from_utf8_lossy(&self.head).into_owned()
    }
}

async fn pump(mut from: impl AsyncRead + Unpin, to: mpsc::Sender<Vec<u8>>) {
    let mut buffer = [0u8; 8192];
    let mut held = Vec::new();
    while let Ok(n @ 1..) = from.read(&mut buffer).await {
        held.extend_from_slice(&buffer[..n]);
        // A character that is only half here waits for its other half.
        let whole = match std::str::from_utf8(&held) {
            Err(error) if error.error_len().is_none() => error.valid_up_to(),
            _ => held.len(),
        };
        let rest = held.split_off(whole);
        let chunk = std::mem::replace(&mut held, rest);
        if !chunk.is_empty() && to.send(chunk).await.is_err() {
            return;
        }
    }
    if !held.is_empty() {
        let _ = to.send(held).await;
    }
}

pub(super) struct Bash;

#[async_trait]
impl Tool for Bash {
    fn spec(&self) -> ToolSpec {
        spec(
            "bash",
            "Run a command with `bash -c`. No stdin and no terminal. Processes still running when it returns are killed, so do not use & for servers. Prefer read, grep and edit for files.",
            json!({
                "command": {"type": "string"},
                "timeout_secs": {"type": "integer", "minimum": 1, "maximum": 600, "description": "Default 120"},
                "cwd": {"type": "string", "description": "Directory inside the workspace, default its root"},
            }),
            &["command"],
        )
    }

    fn subjects(&self, args: &Value, workspace: &Workspace) -> Result<Vec<Subject>> {
        let command = str_arg(args, "command")?;
        if command.trim().is_empty() {
            return Err(Error::tool("`command` is empty."));
        }
        let mut subjects = vec![Subject::Exec(command.into())];
        // The policy resolves the command's paths against this directory.
        if let Some(cwd) = opt_str(args, "cwd")? {
            subjects.push(Subject::Read(workspace.resolve(cwd)?));
        }
        Ok(subjects)
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput> {
        let command = str_arg(&args, "command")?;
        let timeout = int_arg(&args, "timeout_secs", 120, 1, 600)?;
        let cwd = ctx
            .workspace
            .resolve(opt_str(&args, "cwd")?.unwrap_or("."))?;
        if ctx.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let mut process = Command::new("bash");
        process
            .args(["-c", command])
            .current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("GIT_PAGER", "cat")
            .env("TERM", "dumb")
            .kill_on_drop(true);
        for (_, key) in crate::auth::ENV_KEYS {
            process.env_remove(key);
        }
        detach(&mut process);
        let mut child = process
            .spawn()
            .map_err(|e| Error::tool(format!("Could not start bash in {}: {e}", cwd.display())))?;
        let group = Group(child.id());

        let (sender, mut chunks) = mpsc::channel::<Vec<u8>>(64);
        let mut pumps = tokio::task::JoinSet::new();
        if let Some(out) = child.stdout.take() {
            pumps.spawn(pump(out, sender.clone()));
        }
        if let Some(err) = child.stderr.take() {
            pumps.spawn(pump(err, sender.clone()));
        }
        drop(sender);

        let mut capture = Capture::default();
        let mut take = |chunk: Vec<u8>| {
            ctx.live.send(LiveEvent::ToolOutput {
                call_id: ctx.call_id.clone(),
                chunk: String::from_utf8_lossy(&chunk).into_owned(),
            });
            capture.push(&chunk);
        };
        let deadline = tokio::time::sleep(Duration::from_secs(timeout));
        tokio::pin!(deadline);
        let (mut timed_out, mut cancelled) = (false, false);
        let status = loop {
            tokio::select! {
                status = child.wait() => break status?,
                Some(chunk) = chunks.recv() => take(chunk),
                () = &mut deadline, if !timed_out => {
                    timed_out = true;
                    group.kill();
                }
                () = ctx.cancel.cancelled(), if !cancelled => {
                    cancelled = true;
                    group.kill();
                }
            }
        };
        // Background children may still hold the pipes: kill them, then drain what is left.
        group.kill();
        let _ = tokio::time::timeout(DRAIN, async {
            while let Some(chunk) = chunks.recv().await {
                take(chunk);
            }
        })
        .await;
        if cancelled {
            return Err(Error::Cancelled);
        }

        #[cfg(unix)]
        let signal = std::os::unix::process::ExitStatusExt::signal(&status);
        #[cfg(not(unix))]
        let signal: Option<i32> = None;
        let exit_code = status.code();
        let mut content =
            super::bounded(capture.text(), MAX_OUTPUT_BYTES - 200, &ctx.workspace).await;
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str(&match (timed_out, signal, exit_code) {
            (true, ..) => format!("[timed out after {timeout}s; process group killed]"),
            (_, Some(signal), _) => format!("[killed by signal {signal}]"),
            (_, _, code) => format!("[exit code {}]", code.unwrap_or(-1)),
        });
        Ok(ToolOutput {
            content,
            diff: None,
            data: json!({"exit_code": exit_code, "signal": signal, "timed_out": timed_out}),
            is_error: timed_out || !status.success(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::protocol::LiveSink;
    use crate::tools::test_ctx;

    async fn run(ctx: &ToolCtx, command: &str) -> ToolOutput {
        Bash.run(json!({"command": command}), ctx).await.unwrap()
    }

    /// Dead means gone, or a zombie waiting for init.
    fn assert_dead(pid: &str) {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            match std::fs::read_to_string(format!("/proc/{}/stat", pid.trim())) {
                Err(_) => return,
                Ok(stat)
                    if stat
                        .rsplit(')')
                        .next()
                        .unwrap()
                        .trim_start()
                        .starts_with('Z') =>
                {
                    return;
                }
                Ok(_) => assert!(Instant::now() < end, "process {pid} survived"),
            }
            std::thread::yield_now();
        }
    }

    #[tokio::test]
    async fn separates_exit_signal_and_timeout_and_bounds_output() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let failed = run(&ctx, "echo out; echo err >&2; exit 3").await;
        assert!(
            failed.is_error && failed.data["exit_code"] == 3 && failed.data["signal"].is_null()
        );
        assert!(failed.content.contains("out") && failed.content.contains("err"));
        let killed = run(&ctx, "kill -TERM $$").await;
        assert!(killed.data["signal"] == 15 && killed.data["exit_code"].is_null());
        let slow = Bash
            .run(json!({"command": "sleep 30", "timeout_secs": 1}), &ctx)
            .await
            .unwrap();
        assert!(slow.is_error && slow.data["timed_out"] == true);
        let big = run(
            &ctx,
            "echo FIRST; head -c 3000000 /dev/zero | tr '\\0' x; echo LAST",
        )
        .await;
        assert!(big.content.len() <= MAX_OUTPUT_BYTES);
        assert!(big.content.contains("FIRST") && big.content.contains("LAST"));
        let middle = run(&ctx, "seq 100000; echo -n DONE").await;
        assert!(middle.content.ends_with("[exit code 0]") && !middle.content.contains("\n50000\n"));
        let saved = crate::tools::tests::saved(&middle.content, &ctx.workspace);
        assert!(saved.contains("\n50000\n") && saved.ends_with("DONE"));
        let env = run(&ctx, "env; echo $PAGER-$GIT_TERMINAL_PROMPT").await;
        assert!(
            env.content.contains("cat-0")
                && env.content.contains("GIT_EDITOR=")
                && env.content.contains("TERM=dumb")
        );
        for (_, key) in crate::auth::ENV_KEYS {
            assert!(!env.content.contains(&format!("{key}=")));
        }
        let outside = json!({"command": "ls", "cwd": ".."});
        assert!(Bash.subjects(&outside, &ctx.workspace).is_err());
    }

    #[tokio::test]
    async fn background_grandchild_neither_hangs_the_call_nor_survives() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let started = Instant::now();
        let out = run(&ctx, "sleep 30 & echo $!").await;
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_dead(out.content.lines().next().unwrap());
    }

    #[tokio::test]
    async fn a_command_gets_its_own_session_and_no_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let out = run(
            &ctx,
            "read -r _ _ _ _ _ sid _ < /proc/$$/stat; echo $$ $sid",
        )
        .await;
        let mut ids = out.content.split_whitespace();
        assert_eq!(ids.next(), ids.next());
    }

    #[tokio::test]
    async fn timeout_kills_a_child_that_left_the_group() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let args = json!({"command": "setsid sleep 30 & echo $!; wait", "timeout_secs": 1});
        let out = Bash.run(args, &ctx).await.unwrap();
        assert!(out.data["timed_out"] == true);
        assert_dead(out.content.lines().next().unwrap());
    }

    #[tokio::test]
    async fn cancel_during_spawn_and_a_vanished_directory_are_clean_errors() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let args = json!({"command": "true", "cwd": "sub"});
        Bash.subjects(&args, &ctx.workspace).unwrap();
        // Removed while the user was still deciding.
        std::fs::remove_dir(dir.path().join("sub")).unwrap();
        let error = Bash.run(args, &ctx).await.unwrap_err().to_string();
        assert!(error.contains("Could not start bash in") && error.contains("sub"));

        let started = Instant::now();
        let (result, ()) = tokio::join!(Bash.run(json!({"command": "sleep 30"}), &ctx), async {
            ctx.cancel.cancel()
        });
        assert!(matches!(result, Err(Error::Cancelled)));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn cancel_and_drop_kill_the_whole_group() {
        let dir = tempfile::tempdir().unwrap();
        for drop_future in [false, true] {
            let (sender, mut events) = mpsc::unbounded_channel();
            let mut ctx = test_ctx(dir.path());
            ctx.live = LiveSink::new(sender);
            let cancel = ctx.cancel.clone();
            let task = tokio::spawn(async move {
                Bash.run(
                    json!({"command": "sleep 30 & a=$! setsid sh -c 'echo $a $$; exec sleep 30' & wait"}),
                    &ctx,
                )
                .await
            });
            // Output streams before the command ends, which is also the sync point.
            let Some(LiveEvent::ToolOutput { chunk, .. }) = events.recv().await else {
                panic!("no streamed output")
            };
            if drop_future {
                task.abort();
                assert!(task.await.unwrap_err().is_cancelled());
            } else {
                cancel.cancel();
                assert!(matches!(task.await.unwrap(), Err(Error::Cancelled)));
            }
            chunk.split_whitespace().for_each(assert_dead);
        }
    }

    #[tokio::test]
    async fn a_character_split_between_two_reads_stays_whole() {
        let (mut write, read) = tokio::io::duplex(64);
        let (to, mut chunks) = mpsc::channel(4);
        let pump = tokio::spawn(pump(read, to));
        let text = "é".as_bytes();
        for part in [&text[..1], &text[1..], b"\xff"] {
            tokio::io::AsyncWriteExt::write_all(&mut write, part)
                .await
                .unwrap();
            tokio::task::yield_now().await;
        }
        drop(write);
        pump.await.unwrap();
        assert!(chunks.recv().await.unwrap().starts_with(text));
    }
}
