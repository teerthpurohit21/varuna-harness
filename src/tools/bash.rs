//! Shell commands in their own session. What they leave running is killed when the call ends.

use std::path::Path;
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};

use super::{MAX_OUTPUT_BYTES, Subject, Tool, ToolCtx, ToolOutput};
use super::{int_arg, opt_str, spec, str_arg};
use crate::process::{self, End, Ends, Limits, Pipe};
use crate::protocol::{LiveEvent, ToolSpec};
use crate::workspace::Workspace;
use crate::{Error, Result};

const KEEP: usize = super::SAVED_BYTES / 2 - 500;
/// The user watches a command of their own and can stop it, so this is only so that none stays for ever.
const OWN_LIMIT: Duration = Duration::from_secs(24 * 60 * 60);
/// Takes what is complete out of `held`. A character that is only half here waits for its other half.
fn whole_characters(held: &mut Vec<u8>) -> Vec<u8> {
    let whole = match std::str::from_utf8(held) {
        Err(error) if error.error_len().is_none() => error.valid_up_to(),
        _ => held.len(),
    };
    let rest = held.split_off(whole);
    std::mem::replace(held, rest)
}

#[derive(Default)]
pub(super) struct Bash {
    /// Said which variables a command does not get.
    told: AtomicBool,
}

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
        let ran = execute(command, &cwd, Duration::from_secs(timeout), ctx).await?;
        match ran.end {
            End::Cancelled => Err(Error::Cancelled),
            _ => Ok(self.output(ran)),
        }
    }
}

/// Runs what the user typed for themselves. What it printed before they stopped it counts too.
pub(crate) async fn run_own(command: &str, ctx: &ToolCtx) -> Result<ToolOutput> {
    let ran = execute(command, ctx.workspace.root(), OWN_LIMIT, ctx).await?;
    Ok(Bash::default().output(ran))
}

/// A command that is over.
struct Ran {
    /// What it printed, cut to what a model may read.
    printed: String,
    end: End,
    status: ExitStatus,
    limit: Duration,
}

async fn execute(command: &str, cwd: &Path, limit: Duration, ctx: &ToolCtx) -> Result<Ran> {
    let mut process = process::shell("bash", command).map_err(|e| Error::tool(e.to_string()))?;
    process
        .current_dir(cwd)
        .env("GIT_PAGER", "cat")
        .env("TERM", "dumb")
        // Its flags would make a harmless `rg` read hidden files, or start a program.
        .env_remove("RIPGREP_CONFIG_PATH");
    let mut capture = Ends::new(KEEP);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut show = |chunk: Vec<u8>| {
        if !chunk.is_empty() {
            ctx.live.send(LiveEvent::ToolOutput {
                call_id: ctx.call_id.clone(),
                chunk: String::from_utf8_lossy(&chunk).into_owned(),
            });
            capture.push(&chunk);
        }
    };
    let limits = Limits::total(limit);
    let ended = process::stream(process, None, limits, &ctx.cancel, |pipe, chunk| {
        let held = if pipe == Pipe::Out {
            &mut out
        } else {
            &mut err
        };
        held.extend_from_slice(chunk);
        show(whole_characters(held));
    })
    .await;
    let (end, status) = ended
        .map_err(|e| Error::tool(format!("Could not start bash in {}: {e}", cwd.display())))?;
    show(out);
    show(err);
    let printed = super::bounded(capture.text(), MAX_OUTPUT_BYTES - 200, &ctx.workspace).await;
    Ok(Ran {
        printed,
        end,
        status,
        limit,
    })
}

impl Bash {
    fn output(&self, ran: Ran) -> ToolOutput {
        let Ran {
            printed: mut content,
            end,
            status,
            limit,
        } = ran;
        let timed_out = !matches!(end, End::Exited | End::Cancelled);
        let signal = process::signal(status);
        let exit_code = status.code();
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str(&match (end, signal, exit_code) {
            (End::Cancelled, ..) => "[stopped by the user]".into(),
            (End::Exited, Some(signal), _) => format!("[killed by signal {signal}]"),
            (End::Exited, None, code) => format!("[exit code {}]", code.unwrap_or(-1)),
            _ => format!(
                "[timed out after {}s; process group killed]",
                limit.as_secs()
            ),
        });
        let is_error = end != End::Exited || !status.success();
        // It may have failed for want of one. Once is enough, most failures have another reason.
        let withheld = process::withheld();
        if is_error && !withheld.is_empty() && !self.told.swap(true, Ordering::Relaxed) {
            content.push_str(&format!(
                "\n[Commands do not get {}, because the names look like secrets. The user can pass one on with {}=NAME]",
                withheld.join(", "),
                process::PASS_ENV
            ));
        }
        ToolOutput {
            content,
            data: json!({"exit_code": exit_code, "signal": signal, "timed_out": timed_out}),
            is_error,
            ..ToolOutput::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use tokio::sync::mpsc;

    use super::*;
    use crate::extend::{SLEEP_IN_OWN_SESSION, process_gone};
    use crate::protocol::LiveSink;
    use crate::tools::test_ctx;

    async fn run(ctx: &ToolCtx, command: &str) -> ToolOutput {
        Bash::default()
            .run(json!({"command": command}), ctx)
            .await
            .unwrap()
    }

    fn assert_dead(pid: &str) {
        let end = Instant::now() + Duration::from_secs(5);
        while !process_gone(pid) {
            assert!(Instant::now() < end, "process {pid} survived");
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
        assert!(killed.is_error);
        if cfg!(unix) {
            assert!(killed.data["signal"] == 15 && killed.data["exit_code"].is_null());
        }
        let slow = Bash::default()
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
        for key in crate::auth::providers::PROVIDERS
            .iter()
            .flat_map(|one| one.env)
        {
            assert!(!env.content.contains(&format!("{key}=")));
        }
        let outside = json!({"command": "ls", "cwd": ".."});
        assert!(Bash::default().subjects(&outside, &ctx.workspace).is_err());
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

    // Windows has no sessions: its children get no console at all.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_gets_its_own_session_and_no_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let out = run(&ctx, crate::extend::PRINT_SESSION).await;
        let mut ids = out.content.split_whitespace();
        assert_eq!(ids.next(), ids.next());
    }

    #[tokio::test]
    async fn timeout_kills_a_child_that_left_the_group() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let args = json!({"command": format!("{SLEEP_IN_OWN_SESSION} & wait"), "timeout_secs": 2});
        let out = Bash::default().run(args, &ctx).await.unwrap();
        assert!(out.data["timed_out"] == true);
        assert_dead(out.content.lines().next().unwrap());
    }

    #[tokio::test]
    async fn cancel_during_spawn_and_a_vanished_directory_are_clean_errors() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let args = json!({"command": "true", "cwd": "sub"});
        Bash::default().subjects(&args, &ctx.workspace).unwrap();
        // Removed while the user was still deciding.
        std::fs::remove_dir(dir.path().join("sub")).unwrap();
        let error = Bash::default()
            .run(args, &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("Could not start bash in") && error.contains("sub"));

        let started = Instant::now();
        let bash = Bash::default();
        let (result, ()) = tokio::join!(bash.run(json!({"command": "sleep 30"}), &ctx), async {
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
                Bash::default().run(
                    json!({"command": format!("sleep 30 & echo $!; {SLEEP_IN_OWN_SESSION} & wait")}),
                    &ctx,
                )
                .await
            });
            // Output streams before the command ends, which is also the sync point.
            let mut pids = String::new();
            while pids.lines().count() < 2 {
                let Some(LiveEvent::ToolOutput { chunk, .. }) = events.recv().await else {
                    panic!("no streamed output")
                };
                pids.push_str(&chunk);
            }
            if drop_future {
                task.abort();
                assert!(task.await.unwrap_err().is_cancelled());
            } else {
                cancel.cancel();
                assert!(matches!(task.await.unwrap(), Err(Error::Cancelled)));
            }
            pids.lines().for_each(assert_dead);
        }
    }

    #[test]
    fn a_character_split_between_two_reads_stays_whole() {
        let text = "é".as_bytes();
        let mut held = text[..1].to_vec();
        assert!(whole_characters(&mut held).is_empty());
        held.extend_from_slice(&text[1..]);
        assert_eq!(whole_characters(&mut held), text);
        // What is no text at all is not held back.
        held.push(0xff);
        assert_eq!(whole_characters(&mut held), b"\xff");
    }
}
