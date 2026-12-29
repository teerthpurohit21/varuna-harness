//! Shell commands that go on while the model does other things, and after its answer.
//! That a command which takes too long goes on instead of being killed, that the model is told when it ends
//! and does not ask for it again and again is as in opencode, `packages/core/src/tool/plugin/shell.ts`.

use std::io;
use std::pin::pin;
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;

use super::{MAX_OUTPUT_BYTES, Subject, Tool, ToolCtx, ToolOutput};
use super::{bool_arg, bounded, opt_str, spec};
use crate::process::{self, End, Ends, Limits, Pipe};
use crate::protocol::{LiveEvent, LiveSink, ToolSpec};
use crate::workspace::Workspace;
use crate::{Error, Result};

/// How many may run at once.
const MOST: usize = 10;
/// One in the background ends by itself, when it is stopped, or with the chat.
pub(super) const FOREVER: Duration = Duration::from_secs(365 * 24 * 60 * 60);
const KEEP: usize = super::SAVED_BYTES / 2 - 500;

/// The output of a command, as far as nobody has read it.
pub(super) struct Said {
    ends: Ends,
    /// The end of all that it has said, for the user.
    tail: Vec<u8>,
    out: Vec<u8>,
    err: Vec<u8>,
    /// Where it is shown while it comes, and for which call.
    pub live: Option<(LiveSink, String)>,
    last: Instant,
}

impl Said {
    pub(super) fn new(live: Option<(LiveSink, String)>) -> Self {
        Self {
            ends: Ends::new(KEEP),
            tail: Vec::new(),
            out: Vec::new(),
            err: Vec::new(),
            live,
            last: Instant::now(),
        }
    }

    fn hear(&mut self, pipe: Pipe, chunk: &[u8]) {
        self.last = Instant::now();
        let held = match pipe {
            Pipe::Out => &mut self.out,
            Pipe::Err => &mut self.err,
        };
        held.extend_from_slice(chunk);
        let whole = whole_characters(held);
        self.add(&whole);
    }

    /// Nothing more comes, also not for a character that is only half here.
    fn finish(&mut self) {
        let (out, err) = (std::mem::take(&mut self.out), std::mem::take(&mut self.err));
        self.add(&out);
        self.add(&err);
    }

    fn add(&mut self, text: &[u8]) {
        if text.is_empty() {
            return;
        }
        if let Some((live, call_id)) = &self.live {
            live.send(LiveEvent::ToolOutput {
                call_id: call_id.clone(),
                chunk: String::from_utf8_lossy(text).into_owned(),
            });
        }
        self.ends.push(text);
        process::keep_end(&mut self.tail, text);
    }

    /// All that came since the last time.
    pub(super) fn take(&mut self) -> String {
        std::mem::replace(&mut self.ends, Ends::new(KEEP)).text()
    }
}

/// Takes what is complete out of `held`. A character that is only half here waits for its other half.
fn whole_characters(held: &mut Vec<u8>) -> Vec<u8> {
    let whole = match std::str::from_utf8(held) {
        Err(error) if error.error_len().is_none() => error.valid_up_to(),
        _ => held.len(),
    };
    let rest = held.split_off(whole);
    std::mem::replace(held, rest)
}

/// A crash while somebody held it must not lose the output.
pub(super) fn open<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) type Ending = io::Result<(End, ExitStatus)>;

/// A command at work, in a task of its own. It is ended when this is dropped.
pub(super) struct Work {
    pub said: Arc<Mutex<Said>>,
    cancel: CancellationToken,
    ends_windows: Arc<AtomicBool>,
    task: JoinHandle<Ending>,
}

impl Work {
    pub(super) fn start(command: Command, limit: Duration, said: Said) -> Self {
        let (said, cancel) = (Arc::new(Mutex::new(said)), CancellationToken::new());
        let (heard, stop) = (Arc::clone(&said), cancel.clone());
        let ends_windows = Arc::new(AtomicBool::new(false));
        let with_windows = Arc::clone(&ends_windows);
        let task = tokio::spawn(async move {
            let hear = |pipe, chunk: &[u8]| open(&heard).hear(pipe, chunk);
            let limits = Limits {
                ends_windows: &|| with_windows.load(Ordering::Relaxed),
                ..Limits::total(limit)
            };
            let ended = process::stream(command, None, limits, &stop, hear).await;
            open(&heard).finish();
            ended
        });
        Self {
            said,
            cancel,
            ends_windows,
            task,
        }
    }

    pub(super) async fn ended(&mut self) -> Ending {
        let crashed = |crash| Err(io::Error::other(crash));
        (&mut self.task).await.unwrap_or_else(crashed)
    }

    /// Ends it, and waits until it is gone.
    pub(super) async fn stop(&mut self) -> Ending {
        self.cancel.cancel();
        self.ended().await
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// How a command ended, in words.
pub(super) fn how(end: End, status: ExitStatus) -> String {
    match (end, process::signal(status), status.code()) {
        (End::Cancelled, ..) => "stopped".into(),
        (_, Some(signal), _) => format!("killed by signal {signal}"),
        (_, _, code) => format!("exit code {}", code.unwrap_or(-1)),
    }
}

struct Running {
    id: String,
    command: String,
    since: Instant,
    /// It was started to go on. The others only took too long.
    on_purpose: bool,
    said: Arc<Mutex<Said>>,
    cancel: CancellationToken,
    ends_windows: Arc<AtomicBool>,
    /// Why it was told to end.
    why: Option<&'static str>,
}

impl Running {
    fn is_stopping(&self) -> bool {
        self.cancel.is_cancelled()
    }

    fn stop(&mut self, why: &'static str) {
        self.why.get_or_insert(why);
        self.cancel.cancel();
    }
}

/// One that has ended, and that the model does not know about yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    pub id: String,
    pub command: String,
    pub how: String,
    /// What nobody has read yet.
    pub said: String,
}

#[derive(Default)]
struct List {
    /// How many there have been in this chat.
    count: usize,
    /// Nobody is there after the answer, so nothing goes on after it.
    end_with_the_answer: bool,
    running: Vec<Running>,
    ended: Vec<Ended>,
}

/// How long a command that only took too long is waited for once the rest of the work is done.
#[derive(Clone, Copy)]
struct Patience {
    silent: Duration,
    total: Duration,
}

struct Shared {
    list: Mutex<List>,
    changed: Notify,
    patience: Patience,
}

impl Drop for Shared {
    fn drop(&mut self) {
        let list = self.list.get_mut().unwrap_or_else(PoisonError::into_inner);
        list.running.iter().for_each(|one| one.cancel.cancel());
    }
}

/// The commands of one chat. They end when the last copy of this is dropped.
#[derive(Clone)]
pub struct Commands(Arc<Shared>);

impl Commands {
    /// `earlier` is how many the chat had before it was opened again: their names are not used twice.
    pub fn new(earlier: usize) -> Self {
        Self::patient(
            earlier,
            Patience {
                silent: Duration::from_secs(10 * 60),
                total: Duration::from_secs(60 * 60),
            },
        )
    }

    fn patient(earlier: usize, patience: Patience) -> Self {
        Self(Arc::new(Shared {
            list: Mutex::new(List {
                count: earlier,
                ..List::default()
            }),
            changed: Notify::new(),
            patience,
        }))
    }

    fn list(&self) -> MutexGuard<'_, List> {
        open(&self.0.list)
    }

    /// Whether those that were started to go on are ended when the work is done.
    pub fn set_end(&self, with_the_answer: bool) {
        self.list().end_with_the_answer = with_the_answer;
    }

    pub(super) fn end_with_the_answer(&self) -> bool {
        self.list().end_with_the_answer
    }

    /// An error when there is no room for another one.
    pub(super) fn has_room(&self) -> Result<()> {
        if self.list().running.len() < MOST {
            return Ok(());
        }
        Err(Error::tool(format!(
            "{MOST} commands run in the background already. End one with `background` first."
        )))
    }

    /// From here on it runs in the background, under the name that this gives. Without room for it, it
    /// is given back.
    pub(super) fn keep(
        &self,
        mut work: Work,
        command: &str,
        on_purpose: bool,
    ) -> std::result::Result<String, Work> {
        let mut list = self.list();
        if list.running.len() >= MOST {
            return Err(work);
        }
        list.count += 1;
        let id = format!("b{}", list.count);
        open(&work.said).live = None;
        list.running.push(Running {
            id: id.clone(),
            command: command.into(),
            since: Instant::now(),
            on_purpose,
            said: Arc::clone(&work.said),
            cancel: work.cancel.clone(),
            ends_windows: Arc::clone(&work.ends_windows),
            why: None,
        });
        let (shared, name) = (Arc::downgrade(&self.0), id.clone());
        tokio::spawn(async move {
            let ending = work.ended().await;
            if let Some(shared) = shared.upgrade() {
                Self(shared).has_ended(&name, &ending);
            }
        });
        Ok(id)
    }

    fn has_ended(&self, id: &str, ending: &Ending) {
        let mut list = self.list();
        let Some(at) = list.running.iter().position(|one| one.id == id) else {
            return;
        };
        let one = list.running.remove(at);
        let how = match (one.why, ending) {
            (Some(why), _) => why.into(),
            (None, Ok((end, status))) => how(*end, *status),
            (None, Err(error)) => format!("lost: {error}"),
        };
        let said = open(&one.said).take();
        list.ended.push(Ended {
            id: one.id,
            command: one.command,
            how,
            said,
        });
        drop(list);
        self.0.changed.notify_waiters();
    }

    /// Those that have ended since the last time.
    pub fn take_ended(&self) -> Vec<Ended> {
        std::mem::take(&mut self.list().ended)
    }

    pub fn has_news(&self) -> bool {
        !self.list().ended.is_empty()
    }

    /// Waits until one has ended that `take_ended` has not given yet.
    pub async fn news(&self) {
        self.until(|list| !list.ended.is_empty()).await;
    }

    async fn until(&self, is_so: impl Fn(&List) -> bool) {
        loop {
            // Made before the look, so nothing that happens in between is missed.
            let mut changed = pin!(self.0.changed.notified());
            changed.as_mut().enable();
            if is_so(&self.list()) {
                return;
            }
            changed.await;
        }
    }

    /// Whether this one runs, or has ended and `take_ended` has not given it yet.
    pub fn knows(&self, id: &str) -> bool {
        let list = self.list();
        list.running.iter().any(|one| one.id == id) || list.ended.iter().any(|one| one.id == id)
    }

    /// What runs now: its name and the command.
    pub fn running(&self) -> Vec<(String, String)> {
        let list = self.list();
        let names = list.running.iter();
        names
            .map(|one| (one.id.clone(), one.command.clone()))
            .collect()
    }

    /// How long this one has been running, and the end of what it has said. `None` when it has ended.
    pub fn look(&self, id: &str) -> Option<(Duration, String)> {
        let list = self.list();
        let one = list.running.iter().find(|one| one.id == id)?;
        let said = String::from_utf8_lossy(&open(&one.said).tail).into_owned();
        Some((one.since.elapsed(), said))
    }

    /// For the user: ends one and waits until it is gone. The model is still to be told.
    pub async fn end_one(&self, id: &str) {
        self.tell_to_end(id, "ended by the user").await;
    }

    /// The commands that somebody still waits for, because they only took too long.
    pub fn unfinished(&self) -> Vec<String> {
        let list = self.list();
        let late = list.running.iter().filter(|one| !one.on_purpose);
        late.map(|one| one.command.clone()).collect()
    }

    /// Waits for one that only took too long, and ends one that takes much too long. Returns at once when
    /// there is none, or when there is news already.
    pub async fn settle(&self) {
        let Patience { silent, total } = self.0.patience;
        loop {
            let mut changed = pin!(self.0.changed.notified());
            changed.as_mut().enable();
            let mut next = Instant::now() + total;
            {
                let mut list = self.list();
                if !list.ended.is_empty() || list.running.iter().all(|one| one.on_purpose) {
                    return;
                }
                let now = Instant::now();
                let late = list.running.iter_mut();
                for one in late.filter(|one| !one.on_purpose && !one.is_stopping()) {
                    let (quiet, long) = (open(&one.said).last + silent, one.since + total);
                    if quiet <= now {
                        one.stop("stopped, because it had said nothing for too long");
                    } else if long <= now {
                        one.stop("stopped, because it took too long");
                    } else {
                        next = next.min(quiet).min(long);
                    }
                }
            }
            tokio::select! {
                () = changed => {}
                () = sleep_until(next) => {}
            }
        }
    }

    /// Ends one and waits until it is gone. `None` when there is none with this name.
    async fn stop(&self, id: &str) -> Option<Ended> {
        self.tell_to_end(id, "stopped").await;
        let mut list = self.list();
        let at = list.ended.iter().position(|one| one.id == id)?;
        Some(list.ended.remove(at))
    }

    async fn tell_to_end(&self, id: &str, why: &'static str) {
        self.list()
            .running
            .iter_mut()
            .filter(|one| one.id == id)
            .for_each(|one| {
                // It can be a program with a window that is being built here.
                one.ends_windows.store(true, Ordering::Relaxed);
                one.stop(why);
            });
        self.until(|list| list.running.iter().all(|one| one.id != id))
            .await;
    }

    /// Ends all of them, waits until they are gone, and names them. Nobody is told of them any more.
    pub async fn end(&self) -> Vec<String> {
        let mut ended = Vec::new();
        for one in &mut self.list().running {
            one.stop("stopped");
            ended.push(one.command.clone());
        }
        self.until(|list| list.running.is_empty()).await;
        self.list().ended.clear();
        ended
    }
}

/// What one has said since the last time, for the model.
async fn since(said: String, workspace: &Workspace) -> String {
    match said.trim().is_empty() {
        true => "It has said nothing new.".into(),
        false => bounded(said, MAX_OUTPUT_BYTES - 500, workspace).await,
    }
}

/// Looks at the commands in the background, or ends one of them.
pub(super) struct Background(pub Commands);

#[async_trait]
impl Tool for Background {
    fn spec(&self) -> ToolSpec {
        spec(
            "background",
            "The commands that `bash` left in the background. Without `id`, lists them. With `id`, gives what that one has said since you last read it, or ends it with `stop`. You are told when one ends, so do not ask again and again.",
            json!({
                "id": {"type": "string", "description": "Such as b1"},
                "stop": {"type": "boolean"},
            }),
            &[],
        )
    }

    fn subjects(&self, args: &Value, _: &Workspace) -> Result<Vec<Subject>> {
        if bool_arg(args, "stop")? && opt_str(args, "id")?.is_none() {
            return Err(Error::tool("Say with `id` which command to end."));
        }
        Ok(vec![Subject::Internal])
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput> {
        let Some(id) = opt_str(&args, "id")? else {
            let list: Vec<String> = self.0.list().running.iter().map(line).collect();
            return Ok(ToolOutput::text(match list.is_empty() {
                true => "No command runs in the background.".into(),
                false => list.join("\n"),
            }));
        };
        if bool_arg(&args, "stop")? {
            let ended = self.0.stop(id).await.ok_or_else(|| unknown(id))?;
            let said = since(ended.said, &ctx.workspace).await;
            return Ok(ToolOutput {
                data: json!({"ended": [id]}),
                ..ToolOutput::text(format!("{said}\n[{id} has ended: {}]", ended.how))
            });
        }
        let (state, said) = {
            let list = self.0.list();
            let one = list.running.iter().find(|one| one.id == id);
            let one = one.ok_or_else(|| unknown(id))?;
            (line(one), open(&one.said).take())
        };
        let said = since(said, &ctx.workspace).await;
        Ok(ToolOutput::text(format!("{said}\n[{state}]")))
    }
}

fn unknown(id: &str) -> Error {
    Error::tool(format!(
        "No command with the name {id} runs in the background. You were told, or will be told, how it ended."
    ))
}

fn line(one: &Running) -> String {
    format!(
        "{} has been running for {}: {}",
        one.id,
        crate::error::spell(one.since.elapsed()),
        process::clip(&one.command, 200)
    )
}

#[cfg(test)]
mod tests {
    use super::super::bash::Bash;
    use super::*;
    use crate::extend::{SLEEP_IN_OWN_SESSION, eventually, process_gone};
    use crate::tools::test_ctx;

    /// Long after any of these tests has ended.
    const LONG: Duration = Duration::from_secs(600);

    struct Bench {
        // Removed after the test.
        _dir: tempfile::TempDir,
        ctx: ToolCtx,
        commands: Commands,
        bash: Bash,
    }

    fn bench(patience: Patience) -> Bench {
        let dir = tempfile::tempdir().unwrap();
        let commands = Commands::patient(0, patience);
        Bench {
            ctx: test_ctx(dir.path()),
            _dir: dir,
            bash: Bash::new(Some(commands.clone())),
            commands,
        }
    }

    fn patient() -> Bench {
        bench(Patience {
            silent: LONG,
            total: LONG,
        })
    }

    impl Bench {
        async fn start(&self, command: &str) -> ToolOutput {
            let args = json!({"command": command, "background": true});
            self.bash.run(args, &self.ctx).await.unwrap()
        }

        async fn look(&self, args: Value) -> Result<String> {
            // The command is heard in a task of its own.
            tokio::task::yield_now().await;
            let tool = Background(self.commands.clone());
            Ok(tool.run(args, &self.ctx).await?.content)
        }

        /// Reads on until it is enough. The last line of each answer is only about the command.
        async fn hear(&self, mut heard: String, is_enough: impl Fn(&str) -> bool) -> String {
            while !is_enough(&heard) {
                let answer = self.look(json!({"id": "b1"})).await.unwrap();
                heard += answer.rsplit_once('\n').unwrap().0;
                heard += "\n";
            }
            heard
        }

        async fn next(&self) -> Ended {
            self.commands.news().await;
            let mut ended = self.commands.take_ended();
            assert_eq!(ended.len(), 1, "{ended:?}");
            ended.remove(0)
        }
    }

    #[tokio::test]
    async fn a_command_that_takes_too_long_goes_on_and_the_rest_is_told_when_it_ends() {
        let bench = patient();
        let command = "echo first; until [ -e go ]; do sleep 0.05; done; echo second; exit 3";
        let args = json!({"command": command, "timeout_secs": 1});
        let out = bench.bash.run(args, &bench.ctx).await.unwrap();
        assert!(!out.is_error && out.data == json!({"background": "b1"}));
        assert!(out.content.starts_with("first\n[It still runs after 1s"));
        assert_eq!(bench.commands.unfinished(), [command]);
        std::fs::write(bench.ctx.workspace.root().join("go"), "").unwrap();
        let ended = bench.next().await;
        assert_eq!((&*ended.id, &*ended.how), ("b1", "exit code 3"));
        assert_eq!(ended.said, "second\n");
        assert!(bench.commands.running().is_empty() && !bench.commands.has_news());
    }

    #[tokio::test]
    async fn a_command_for_the_background_does_not_hold_the_call_and_is_read_piece_by_piece() {
        let bench = patient();
        let out = bench
            .start("echo first; until [ -e go ]; do sleep 0.05; done; echo second; sleep 600")
            .await;
        assert!(
            out.content.contains("in the background as b1"),
            "{}",
            out.content
        );
        // What came before the call returned is in its result.
        bench
            .hear(out.content, |heard| heard.contains("first"))
            .await;
        let nothing = bench.look(json!({"id": "b1"})).await.unwrap();
        assert!(nothing.starts_with("It has said nothing new."), "{nothing}");
        std::fs::write(bench.ctx.workspace.root().join("go"), "").unwrap();
        let heard = bench
            .hear(String::new(), |heard| heard.contains("second"))
            .await;
        assert!(!heard.contains("first"), "{heard}");
        assert!(
            bench
                .look(json!({}))
                .await
                .unwrap()
                .starts_with("b1 has been running")
        );
    }

    #[tokio::test]
    async fn the_model_can_end_one_and_is_not_told_of_it_again() {
        let bench = patient();
        let command = format!("{SLEEP_IN_OWN_SESSION} & echo $$; wait");
        let out = bench.start(&command).await;
        let is_pid = |line: &&str| line.parse::<u32>().is_ok();
        let both = |said: &str| said.lines().filter(is_pid).count() == 2;
        let said = bench.hear(out.content, both).await;
        let stopped = bench.look(json!({"id": "b1", "stop": true})).await.unwrap();
        assert!(stopped.ends_with("[b1 has ended: stopped]"), "{stopped}");
        for pid in said.lines().filter(is_pid) {
            eventually(|| process_gone(pid)).await;
        }
        assert!(!bench.commands.has_news());
        for args in [json!({"id": "b1"}), json!({"id": "b1", "stop": true})] {
            let error = bench.look(args).await.unwrap_err().to_string();
            assert!(error.contains("No command with the name b1"), "{error}");
        }
    }

    #[tokio::test]
    async fn commands_end_with_the_last_that_knows_them() {
        let bench = patient();
        let out = bench.start("echo $$; sleep 600").await;
        let is_pid = |line: &&str| line.parse::<u32>().is_ok();
        let has_pid = |said: &str| said.lines().any(|line| is_pid(&line));
        let said = bench.hear(out.content, has_pid).await;
        let pid = said.lines().find(is_pid).unwrap().to_owned();
        let Bench { commands, bash, .. } = bench;
        drop(bash);
        assert!(!process_gone(&pid), "a copy is left");
        drop(commands);
        eventually(|| process_gone(&pid)).await;
    }

    #[tokio::test]
    async fn there_are_never_too_many_at_once() {
        let bench = patient();
        for _ in 0..MOST {
            bench.start("sleep 600").await;
        }
        let args = json!({"command": "touch made", "background": true});
        for refused in [
            bench.bash.check(&args, &bench.ctx),
            bench.bash.run(args.clone(), &bench.ctx).await.map(drop),
        ] {
            let error = refused.unwrap_err().to_string();
            assert!(
                error.contains("10 commands run in the background"),
                "{error}"
            );
        }
        assert!(!bench.ctx.workspace.root().join("made").exists());
        // One that is waited for still runs, and ends when its time is over.
        let args = json!({"command": "sleep 600", "timeout_secs": 1});
        let slow = bench.bash.run(args, &bench.ctx).await.unwrap();
        assert!(slow.is_error && slow.data["timed_out"] == true, "{slow:?}");
        assert_eq!(bench.commands.end().await.len(), MOST);
        assert!(bench.commands.running().is_empty() && !bench.commands.has_news());
    }

    #[tokio::test]
    async fn only_what_took_too_long_is_waited_for_and_not_for_ever() {
        // Much longer than the first command is silent, also on a slow computer.
        let bench = bench(Patience {
            silent: Duration::from_secs(5),
            total: LONG,
        });
        bench.start("sleep 600").await;
        bench.commands.settle().await;
        assert_eq!(bench.commands.running().len(), 1, "it was meant to go on");

        let late = json!({"command": "sleep 1.5; echo done", "timeout_secs": 1});
        bench.bash.run(late, &bench.ctx).await.unwrap();
        bench.commands.settle().await;
        assert_eq!(bench.next().await.said, "done\n");

        let hangs = json!({"command": "sleep 600", "timeout_secs": 1});
        bench.bash.run(hangs, &bench.ctx).await.unwrap();
        bench.commands.settle().await;
        let ended = bench.next().await;
        assert_eq!(
            ended.how,
            "stopped, because it had said nothing for too long"
        );
    }

    #[tokio::test]
    async fn a_command_that_talks_for_ever_is_ended_in_the_end() {
        let bench = bench(Patience {
            silent: LONG,
            total: Duration::from_millis(500),
        });
        let talks = json!({"command": "while echo on; do sleep 0.05; done", "timeout_secs": 1});
        bench.bash.run(talks, &bench.ctx).await.unwrap();
        bench.commands.settle().await;
        let ended = bench.next().await;
        assert_eq!(ended.how, "stopped, because it took too long");
        assert!(ended.said.starts_with("on\non\n"), "{}", ended.said);
    }

    #[tokio::test]
    async fn stopping_the_turn_leaves_the_background_alone() {
        let bench = patient();
        bench.start("sleep 600").await;
        bench.ctx.cancel.cancel();
        let args = json!({"command": "sleep 600"});
        let stopped = bench.bash.run(args, &bench.ctx).await;
        assert!(matches!(stopped, Err(Error::Cancelled)));
        assert_eq!(bench.commands.running().len(), 1);
    }

    #[test]
    fn nothing_goes_on_where_nobody_could_be_told() {
        let dir = tempfile::tempdir().unwrap();
        let bash = Bash::new(None);
        assert!(!bash.spec().input_schema.to_string().contains("background"));
        let args = json!({"command": "true", "background": true});
        assert!(
            bash.subjects(&args, &test_ctx(dir.path()).workspace)
                .is_err()
        );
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
