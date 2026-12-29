//! Shell commands in their own session. One that takes too long goes on in the background, and what a
//! command leaves running when it ends is killed.

use std::path::Path;
use std::process::ExitStatus;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};

use super::background::{Commands, Ending, FOREVER, Said, Work, how, open};
use super::{MAX_OUTPUT_BYTES, Subject, Tool, ToolCtx, ToolOutput};
use super::{bool_arg, int_arg, opt_str, spec, str_arg};
use crate::process::{self, End};
use crate::protocol::ToolSpec;
use crate::workspace::Workspace;
use crate::{Error, Result};

const USUAL: &str =
    "Run a command with `bash -c`. No stdin and no terminal. Prefer read, grep and edit for files.";
const IN_BACKGROUND: &str = " It goes on in the background when it takes longer than `timeout_secs`, and you are told when it ends. Set `background` for what does not end by itself, such as a server. What a command leaves running with & is killed when it ends.";
const TOLD: &str = "You are told when it ends, so go on with other work and do not ask for it again and again. End it with the tool `background` when nobody needs it any more";
const NO_BACKGROUND: &str =
    " Processes still running when it returns are killed, so do not use & for servers.";
/// The user watches a command of their own and can stop it, so this is only so that none stays for ever.
const OWN_LIMIT: Duration = Duration::from_secs(24 * 60 * 60);

pub(super) struct Bash {
    /// `None` where nobody could be told how a command ended that went on.
    commands: Option<Commands>,
    /// Said which variables a command does not get.
    told: AtomicBool,
}

impl Bash {
    pub(super) fn new(commands: Option<Commands>) -> Self {
        Self {
            commands,
            told: AtomicBool::new(false),
        }
    }

    /// Whether the model wants it in the background from the start.
    fn is_on_purpose(&self, args: &Value) -> Result<bool> {
        let wanted = bool_arg(args, "background")?;
        if wanted && self.commands.is_none() {
            return Err(Error::tool("`background` does not work here."));
        }
        Ok(wanted)
    }

    /// Lets it go on in the background, under the name that this gives, or gives it back.
    fn keep(
        &self,
        work: Work,
        command: &str,
        on_purpose: bool,
    ) -> std::result::Result<String, Work> {
        match &self.commands {
            Some(commands) => commands.keep(work, command, on_purpose),
            None => Err(work),
        }
    }

    /// What the model reads about a command that goes on. `after` is how long it was waited for.
    async fn goes_on(
        &self,
        said: String,
        name: &str,
        after: Option<u64>,
        workspace: &Workspace,
    ) -> ToolOutput {
        let end = match after {
            Some(after) => format!(
                "It still runs after {after}s, and goes on in the background as {name}. {TOLD}"
            ),
            None if self
                .commands
                .as_ref()
                .is_some_and(Commands::end_with_the_answer) =>
            {
                format!(
                    "It runs in the background as {name}, until you have answered. If your answer needs its result, run it without `background`"
                )
            }
            None => format!("It runs in the background as {name}. {TOLD}"),
        };
        ToolOutput {
            data: json!({"background": name}),
            ..ToolOutput::text(with_end(said, &end, workspace).await)
        }
    }
}

#[async_trait]
impl Tool for Bash {
    fn spec(&self) -> ToolSpec {
        let mut properties = json!({
            "command": {"type": "string"},
            "timeout_secs": {"type": "integer", "minimum": 1, "maximum": 600, "description": "Default 120"},
            "cwd": {"type": "string", "description": "Directory inside the workspace, default its root"},
        });
        let more = match self.commands {
            Some(_) => {
                let about = "Return at once and let it run. You are told when it ends";
                properties["background"] = json!({"type": "boolean", "description": about});
                IN_BACKGROUND
            }
            None => NO_BACKGROUND,
        };
        spec("bash", &format!("{USUAL}{more}"), properties, &["command"])
    }

    fn subjects(&self, args: &Value, workspace: &Workspace) -> Result<Vec<Subject>> {
        let command = str_arg(args, "command")?;
        if command.trim().is_empty() {
            return Err(Error::tool("`command` is empty."));
        }
        self.is_on_purpose(args)?;
        let mut subjects = vec![Subject::Exec(command.into())];
        // The policy resolves the command's paths against this directory.
        if let Some(cwd) = opt_str(args, "cwd")? {
            subjects.push(Subject::Read(workspace.resolve(cwd)?));
        }
        Ok(subjects)
    }

    fn check(&self, args: &Value, _: &ToolCtx) -> Result<()> {
        match &self.commands {
            Some(commands) if self.is_on_purpose(args)? => commands.has_room(),
            _ => Ok(()),
        }
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput> {
        let command = str_arg(&args, "command")?;
        let timeout = int_arg(&args, "timeout_secs", 120, 1, 600)?;
        let on_purpose = self.is_on_purpose(&args)?;
        let cwd = ctx
            .workspace
            .resolve(opt_str(&args, "cwd")?.unwrap_or("."))?;
        if ctx.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        // Nobody may have asked before.
        self.check(&args, ctx)?;
        let mut work = start(command, &cwd, FOREVER, ctx)?;
        let said = Arc::clone(&work.said);
        let ended = if on_purpose {
            None
        } else {
            tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => {
                    // What it started is gone too when this returns.
                    let _ = work.stop().await;
                    return Err(Error::Cancelled);
                }
                ended = work.ended() => Some(ended),
                () = tokio::time::sleep(Duration::from_secs(timeout)) => None,
            }
        };
        let timed_out = ended.is_none();
        let ended = match ended {
            Some(ended) => ended,
            None => match self.keep(work, command, on_purpose) {
                Ok(name) => {
                    let said = open(&said).take();
                    let long = (!on_purpose).then_some(timeout);
                    return Ok(self.goes_on(said, &name, long, &ctx.workspace).await);
                }
                Err(mut work) => work.stop().await,
            },
        };
        let (end, status) = begun(ended, &cwd)?;
        let end = match timed_out {
            true => late(Duration::from_secs(timeout)),
            false => how(end, status),
        };
        let said = open(&said).take();
        Ok(self.output(said, &end, status, timed_out, ctx).await)
    }
}

/// Runs what the user typed for themselves. What it printed before they stopped it counts too.
pub(crate) async fn run_own(command: &str, ctx: &ToolCtx) -> Result<ToolOutput> {
    let dir = ctx.workspace.root();
    let mut work = start(command, dir, OWN_LIMIT, ctx)?;
    let ended = tokio::select! {
        biased;
        () = ctx.cancel.cancelled() => work.stop().await,
        ended = work.ended() => ended,
    };
    let (end, status) = begun(ended, dir)?;
    let how = match end {
        End::Cancelled => "stopped by the user".to_owned(),
        End::Exited => how(end, status),
        _ => late(OWN_LIMIT),
    };
    let said = open(&work.said).take();
    let timed_out = !matches!(end, End::Exited | End::Cancelled);
    let tool = Bash::new(None);
    let mut output = tool.output(said, &how, status, timed_out, ctx).await;
    output.is_error |= end == End::Cancelled;
    Ok(output)
}

fn start(command: &str, dir: &Path, limit: Duration, ctx: &ToolCtx) -> Result<Work> {
    let mut process = process::shell("bash", command).map_err(|e| Error::tool(e.to_string()))?;
    process
        .current_dir(dir)
        .env("GIT_PAGER", "cat")
        .env("TERM", "dumb")
        // Its flags would make a harmless `rg` read hidden files, or start a program.
        .env_remove("RIPGREP_CONFIG_PATH");
    let live = Some((ctx.live.clone(), ctx.call_id.clone()));
    Ok(Work::start(process, limit, Said::new(live)))
}

fn begun(ended: Ending, dir: &Path) -> Result<(End, ExitStatus)> {
    ended.map_err(|e| Error::tool(format!("Could not start bash in {}: {e}", dir.display())))
}

fn late(limit: Duration) -> String {
    let seconds = limit.as_secs();
    format!("timed out after {seconds}s; process group killed")
}

impl Bash {
    /// What the model reads about a command that is over.
    async fn output(
        &self,
        said: String,
        end: &str,
        status: ExitStatus,
        timed_out: bool,
        ctx: &ToolCtx,
    ) -> ToolOutput {
        let mut content = with_end(said, end, &ctx.workspace).await;
        let is_error = timed_out || !status.success();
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
            data: json!({
                "exit_code": status.code(), "signal": process::signal(status), "timed_out": timed_out,
            }),
            is_error,
            ..ToolOutput::default()
        }
    }
}

/// What a command said, and below it how it stands.
async fn with_end(said: String, end: &str, workspace: &Workspace) -> String {
    let mut content = super::bounded(said, MAX_OUTPUT_BYTES - 200, workspace).await;
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    content + &format!("[{end}]")
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use tokio::sync::mpsc;

    use super::*;
    use crate::extend::{SLEEP_IN_OWN_SESSION, eventually, process_gone};
    use crate::protocol::{LiveEvent, LiveSink};
    use crate::tools::test_ctx;

    async fn run(ctx: &ToolCtx, command: &str) -> ToolOutput {
        Bash::new(None)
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
        let slow = Bash::new(None)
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
        assert!(Bash::new(None).subjects(&outside, &ctx.workspace).is_err());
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
        let out = Bash::new(None).run(args, &ctx).await.unwrap();
        assert!(out.data["timed_out"] == true);
        assert_dead(out.content.lines().next().unwrap());
    }

    #[tokio::test]
    async fn cancel_during_spawn_and_a_vanished_directory_are_clean_errors() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let args = json!({"command": "true", "cwd": "sub"});
        Bash::new(None).subjects(&args, &ctx.workspace).unwrap();
        // Removed while the user was still deciding.
        std::fs::remove_dir(dir.path().join("sub")).unwrap();
        let error = Bash::new(None)
            .run(args, &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("Could not start bash in") && error.contains("sub"));

        let started = Instant::now();
        let bash = Bash::new(None);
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
                Bash::new(None).run(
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
            for pid in pids.lines() {
                eventually(|| process_gone(pid)).await;
            }
        }
    }
}
