//! One way to run a child: own session, none of our secrets, bounded output, nothing left behind.

#[cfg(unix)]
#[path = "process/unix.rs"]
mod os;
#[cfg(windows)]
#[path = "process/windows.rs"]
mod os;

// Only for codex on Linux.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod placeholders;
mod scrap;

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStdin, Command};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::watch;
use tokio::time::{Instant, sleep_until, timeout};
use tokio_util::sync::CancellationToken;

pub use os::was_guard;
pub(crate) use os::{Group, at_work_in, clear, find, guard, program, shell, signal, work_in};
pub(crate) use placeholders::{Placeholders, clear_unowned};
pub(crate) use scrap::{Scrap, clear_left};

/// Longest stdout line kept; longer ones are dropped whole.
const MAX_LINE: usize = 8 << 20;
const MAX_STDERR: usize = 8 << 10;
/// How long the pipes may stay open once the child has ended. Something it started may hold them.
const DRAIN: Duration = Duration::from_millis(500);
/// How often a child is asked whether it waits for us.
const TICK: Duration = Duration::from_millis(250);
/// Names, separated by commas, that children may see although they look like secrets.
pub(crate) const PASS_ENV: &str = "VARUNA_PASS_ENV";

/// What became of the programs that were still there when Varuna ended, by their names and numbers.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Left {
    pub ended: Vec<String>,
    /// The user may be using them.
    pub running: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum End {
    Exited,
    Cancelled,
    TimedOut,
    /// No output for the whole idle limit.
    Stalled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pipe {
    Out,
    Err,
}

/// What a child reads on its stdin.
pub(crate) enum Input {
    None,
    /// All of it, and then the end.
    All(Vec<u8>),
    /// A conversation, one piece after the other. It ends when the sender is dropped.
    Lines(UnboundedReceiver<Vec<u8>>),
}

impl From<Option<Vec<u8>>> for Input {
    fn from(all: Option<Vec<u8>>) -> Self {
        all.map_or(Self::None, Self::All)
    }
}

impl From<UnboundedReceiver<Vec<u8>>> for Input {
    fn from(lines: UnboundedReceiver<Vec<u8>>) -> Self {
        Self::Lines(lines)
    }
}

pub(crate) struct Limits<'a> {
    pub total: Duration,
    /// The longest silence on stdout.
    pub idle: Option<Duration>,
    /// The child waits for us. It may be silent then, and the time does not count.
    pub busy: &'a (dyn Fn() -> bool + Sync),
    /// Somebody ends just this child, so a window that it has opened goes too. In any other case the user
    /// may be using that.
    pub ends_windows: &'a (dyn Fn() -> bool + Sync),
    /// Learns which child this is.
    pub family: Option<&'a Family>,
}

impl Limits<'_> {
    pub(crate) fn total(total: Duration) -> Self {
        Self {
            total,
            idle: None,
            busy: &|| false,
            ends_windows: &|| false,
            family: None,
        }
    }
}

/// A child while it runs, with everything it starts.
#[derive(Debug, Clone, Default)]
pub struct Family(Arc<watch::Sender<Option<os::Kin>>>);

impl Family {
    fn enter(&self, group: &Group) -> Entered<'_> {
        self.0.send_replace(group.kin());
        Entered(self)
    }

    /// Whether a process belongs to it. Waits for the child to start.
    pub(crate) async fn has(&self, pid: u32) -> bool {
        let mut started = self.0.subscribe();
        let Ok(kin) = started
            .wait_for(Option::is_some)
            .await
            .map(|kin| kin.clone())
        else {
            return false;
        };
        // On macOS this can start a program.
        let has = move || kin.is_some_and(|kin| kin.has(pid));
        tokio::task::spawn_blocking(has).await.unwrap_or(false)
    }

    /// A test is no child that we started.
    #[cfg(test)]
    pub(crate) fn set(&self, child: u32) {
        self.0.send_replace(Some(os::Kin::of(child)));
    }
}

/// The number of a child that has ended may soon be another process's.
struct Entered<'a>(&'a Family);

impl Drop for Entered<'_> {
    fn drop(&mut self) {
        self.0.0.send_replace(None);
    }
}

pub(crate) struct Finished {
    pub end: End,
    pub status: ExitStatus,
    /// The end of it.
    pub stderr: String,
}

pub(crate) struct Captured {
    pub end: End,
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    /// There was more on stdout than the caller has room for.
    pub cut: bool,
    /// The end of it.
    pub stderr: String,
}

/// Let a child see these variables of ours, although their names look like secrets.
pub(crate) fn pass(command: &mut Command, names: impl IntoIterator<Item = impl AsRef<OsStr>>) {
    for name in names {
        if let Some(value) = std::env::var_os(&name) {
            command.env(name, value);
        }
    }
}

/// Take away what a child has no business with: keys, tokens, and the variables that tie it to the
/// current agent session. What the caller set itself stays.
pub(crate) fn scrub(command: &mut Command) {
    let passed = std::env::var(PASS_ENV).unwrap_or_default();
    for (name, _) in std::env::vars_os() {
        if !is_set(command, &name) && is_private(&name.to_string_lossy(), &passed) {
            command.env_remove(&name);
        }
    }
}

fn is_set(command: &Command, name: &OsStr) -> bool {
    let mut set = command.as_std().get_envs();
    set.any(|(have, value)| have == name && value.is_some())
}

/// The variables that `scrub` takes away and that the user can let through.
pub(crate) fn withheld() -> Vec<String> {
    let passed = std::env::var(PASS_ENV).unwrap_or_default();
    let names = std::env::vars_os().map(|(name, _)| name.to_string_lossy().into_owned());
    let mut names: Vec<String> = names
        .filter(|name| !never_passes(name) && is_private(name, &passed))
        .collect();
    names.sort();
    names
}

/// With one of these, an agent would leave the user's plan and bill the key.
const NEVER_PASSED: [&str; 5] = [
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "DEEPSEEK_API_KEY",
    "OPENROUTER_API_KEY",
];

fn never_passes(name: &str) -> bool {
    is_session_var(name) || NEVER_PASSED.contains(&name)
}

fn is_private(name: &str, passed: &str) -> bool {
    if never_passes(name) {
        return true;
    }
    let upper = name.to_uppercase();
    let secret = ["KEY", "SECRET", "TOKEN", "PASSWORD", "PASSWD", "CREDENTIAL"]
        .iter()
        .any(|word| upper.contains(word))
        // `MYSQL_PWD` and `GH_PAT`, but not `PWD`.
        || upper.ends_with("_PWD")
        || upper.ends_with("_PAT")
        // `SMTP_PASS` and `NPM_AUTH`, but not `GIT_AUTHOR_NAME`.
        || upper
            .split('_')
            .any(|part| ["PASS", "AUTH", "BEARER", "COOKIE"].contains(&part));
    // Holds the name of a setting. Git refuses to run when one that is counted is missing.
    let git_setting = upper.starts_with("GIT_CONFIG_KEY_");
    // Where the ssh agent listens, which keeps the keys to itself.
    let ssh_agent = name == "SSH_AUTH_SOCK";
    secret && !git_setting && !ssh_agent && !passed.split(',').any(|allowed| allowed.trim() == name)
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
/// return at once too, unless the user chose one. It does not see our secrets.
pub(crate) fn detach(command: &mut Command) {
    scrub(command);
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
    let dir = command.as_std().get_current_dir();
    let copy = dir.and_then(crate::vcs::git::copy_of);
    if let Some(above) = copy.and_then(Path::parent).map(Path::to_path_buf) {
        // Whatever runs in an agent's copy must not find the user's repository around it.
        command.env("GIT_CEILING_DIRECTORIES", above);
    }
    os::mark(command);
    os::own_session(command.as_std_mut());
}

/// Run to completion, cancellation or a limit, and hand over the output as it comes. The child is
/// reaped and its group killed on return. Every other way to run a child here is built on this one.
pub(crate) async fn stream(
    mut command: Command,
    input: impl Into<Input>,
    limits: Limits<'_>,
    cancel: &CancellationToken,
    mut on_output: impl FnMut(Pipe, &[u8]) + Send,
) -> std::io::Result<(End, ExitStatus)> {
    let input = input.into();
    // It works on its own for long, and what it starts must not be left when it dies.
    let converses = matches!(input, Input::Lines(_));
    command
        .stdin(match input {
            Input::None => Stdio::null(),
            Input::All(_) | Input::Lines(_) => Stdio::piped(),
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    detach(&mut command);
    let mut child = command.spawn()?;
    let mut group = Group::of(&child);
    let _entered = limits.family.map(|family| family.enter(&group));

    if let Some(stdin) = child.stdin.take() {
        // A child that never reads must not block the output loop.
        tokio::spawn(feed(stdin, input));
    }
    let (mut out, mut err) = (child.stdout.take(), child.stderr.take());
    let (mut out_chunk, mut err_chunk) = (vec![0; 16 << 10], vec![0; 4 << 10]);
    let mut deadline = Instant::now() + limits.total;
    let quiet_until = |now: Instant| now + limits.idle.unwrap_or(limits.total);
    let mut stalled_at = quiet_until(Instant::now());
    let mut tick = tokio::time::interval(TICK);
    let mut exited = false;
    let end = loop {
        if exited && out.is_none() && err.is_none() {
            break End::Exited;
        }
        tokio::select! {
            () = cancel.cancelled() => break End::Cancelled,
            _ = tick.tick(), if !exited => {
                if (limits.busy)() {
                    deadline += TICK;
                }
                if converses {
                    group.look();
                }
            }
            () = sleep_until(deadline) => break if exited { End::Exited } else { End::TimedOut },
            () = sleep_until(stalled_at), if limits.idle.is_some() && !exited && out.is_some() => {
                if !(limits.busy)() {
                    break End::Stalled;
                }
                stalled_at = quiet_until(Instant::now());
            }
            read = next(&mut out, &mut out_chunk) => {
                stalled_at = quiet_until(Instant::now());
                on_output(Pipe::Out, &out_chunk[..read?]);
            }
            read = next(&mut err, &mut err_chunk) => {
                on_output(Pipe::Err, &err_chunk[..read?]);
            }
            _ = child.wait(), if !exited => {
                exited = true;
                deadline = Instant::now() + DRAIN;
            }
        }
    };
    if end == End::Exited {
        group.finish();
    } else {
        group.stop(&mut child, (limits.ends_windows)()).await;
        // Its last words are still in the pipes.
        let last_words = async {
            while out.is_some() || err.is_some() {
                tokio::select! {
                    Ok(n) = next(&mut out, &mut out_chunk) => on_output(Pipe::Out, &out_chunk[..n]),
                    Ok(n) = next(&mut err, &mut err_chunk) => on_output(Pipe::Err, &err_chunk[..n]),
                    else => break,
                }
            }
        };
        let _ = timeout(DRAIN, last_words).await;
    }
    Ok((end, child.wait().await?))
}

/// Writes until there is no more, or until the child stops reading, which its exit will explain.
async fn feed(mut stdin: ChildStdin, input: Input) {
    match input {
        Input::None => {}
        Input::All(all) => {
            let _ = stdin.write_all(&all).await;
        }
        Input::Lines(mut lines) => {
            while let Some(line) = lines.recv().await {
                if stdin.write_all(&line).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        }
    }
}

/// The next piece of a pipe. At its end the pipe is gone, and a pipe that is gone says nothing.
async fn next(
    pipe: &mut Option<impl AsyncRead + Unpin>,
    chunk: &mut [u8],
) -> std::io::Result<usize> {
    let Some(open) = pipe else {
        return std::future::pending().await;
    };
    let n = open.read(chunk).await?;
    if n == 0 {
        *pipe = None;
    }
    Ok(n)
}

/// For an exit that runs no destructors: nothing Varuna started may go on without it, or leave its folders
/// in the project.
pub(crate) fn kill_all() {
    os::kill_all();
    placeholders::clear_all();
    scrap::clear_all();
}

/// `stream`, with stdout as whole lines.
pub(crate) async fn lines(
    command: Command,
    input: impl Into<Input>,
    limits: Limits<'_>,
    cancel: &CancellationToken,
    mut on_line: impl FnMut(&[u8]) + Send,
) -> std::io::Result<Finished> {
    let mut line = Vec::new();
    let mut oversized = false;
    let mut stderr = Vec::new();
    let (end, status) = stream(command, input, limits, cancel, |pipe, chunk| {
        if pipe == Pipe::Err {
            return keep_end(&mut stderr, chunk);
        }
        for &byte in chunk {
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
    })
    .await?;
    if !line.is_empty() && !oversized {
        on_line(&line);
    }
    Ok(Finished {
        end,
        status,
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

/// `stream`, with the first `max` bytes of stdout in one piece.
pub(crate) async fn capture(
    command: Command,
    input: Option<Vec<u8>>,
    limit: Duration,
    max: usize,
    cancel: &CancellationToken,
) -> std::io::Result<Captured> {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut cut = false;
    let (end, status) = stream(
        command,
        input,
        Limits::total(limit),
        cancel,
        |pipe, chunk| {
            if pipe == Pipe::Err {
                return keep_end(&mut stderr, chunk);
            }
            let room = (max - stdout.len()).min(chunk.len());
            stdout.extend_from_slice(&chunk[..room]);
            cut |= room < chunk.len();
        },
    )
    .await?;
    Ok(Captured {
        end,
        status,
        stdout,
        cut,
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

/// Adds to the end of an output, of which only the end is kept.
pub(crate) fn keep_end(tail: &mut Vec<u8>, chunk: &[u8]) {
    tail.extend_from_slice(chunk);
    let excess = tail.len().saturating_sub(MAX_STDERR);
    tail.drain(..excess);
}

/// The first and last `keep` bytes of a long output.
pub(crate) struct Ends {
    keep: usize,
    head: Vec<u8>,
    tail: VecDeque<u8>,
    dropped: usize,
}

impl Ends {
    pub(crate) fn new(keep: usize) -> Self {
        Self {
            keep,
            head: Vec::new(),
            tail: VecDeque::new(),
            dropped: 0,
        }
    }

    pub(crate) fn push(&mut self, chunk: &[u8]) {
        let room = (self.keep - self.head.len()).min(chunk.len());
        self.head.extend_from_slice(&chunk[..room]);
        self.tail.extend(&chunk[room..]);
        let excess = self.tail.len().saturating_sub(self.keep);
        self.tail.drain(..excess);
        self.dropped += excess;
    }

    /// Some of it was too much to keep.
    pub(crate) fn is_cut(&self) -> bool {
        self.dropped > 0
    }

    pub(crate) fn text(mut self) -> String {
        if self.dropped > 0 {
            let note = format!("\n[... {} bytes omitted ...]\n", self.dropped);
            self.head.extend_from_slice(note.as_bytes());
        }
        self.head.extend(self.tail);
        String::from_utf8_lossy(&self.head).into_owned()
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: Duration = Duration::from_secs(20);

    async fn sh(script: &str, max: usize) -> Captured {
        let command = shell("sh", script).unwrap();
        capture(command, None, LIMIT, max, &CancellationToken::new())
            .await
            .unwrap()
    }

    #[test]
    fn a_child_sees_no_secret_unless_the_user_names_it() {
        for name in [
            "GITHUB_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "PGPASSWORD",
            "npm_config__authToken",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "MYSQL_PWD",
            "GH_PAT",
            "SMTP_PASS",
            "NPM_AUTH",
            "npm_config__auth",
            "DOCKER_AUTH_CONFIG",
            "BEARER",
            "SESSION_COOKIE",
        ] {
            assert!(is_private(name, ""), "{name}");
            assert!(!is_private(name, &format!("OTHER, {name}")), "{name}");
        }
        for name in [
            "GIT_CONFIG_KEY_0",
            "PATH",
            "PWD",
            "OLDPWD",
            "HOME",
            "CLAUDE_CONFIG_DIR",
            "CODEX_HOME",
            "SSH_AUTH_SOCK",
            "XAUTHORITY",
            "GIT_AUTHOR_NAME",
            "GIT_AUTHOR_EMAIL",
            "SSH_ASKPASS",
            "COMPASS_HOME",
            // Tests and the network need them, with the password that can be inside.
            "DATABASE_URL",
            "HTTPS_PROXY",
        ] {
            assert!(!is_private(name, ""), "{name}");
        }
    }

    #[test]
    fn provider_keys_and_session_variables_are_never_passed_on() {
        for name in [
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "GEMINI_API_KEY",
            "DEEPSEEK_API_KEY",
            "OPENROUTER_API_KEY",
            "CLAUDE_CODE_SESSION_ID",
            "GIT_DIR",
        ] {
            assert!(is_private(name, name), "{name}");
        }
        assert!(!is_private("CLAUDE_CODE_USE_BEDROCK", ""));
    }

    /// What a command sees of these variables, asked in a process that has them all: tests must not
    /// change their own environment.
    #[cfg(unix)]
    fn seen_by_a_command(names: &[&str], passed: &str) -> Vec<String> {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "process::tests::print_environment"])
            .args(["--ignored", "--nocapture"])
            .envs(names.iter().map(|name| (name, "sentinel")))
            .env(PASS_ENV, passed)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let output = String::from_utf8_lossy(&child.stdout);
        assert!(output.contains("VARUNA_ASKED=yes"), "{output}");
        let seen = |name: &&str| output.contains(&format!("{name}=sentinel"));
        names.iter().copied().filter(seen).map(Into::into).collect()
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "run by the tests that need another environment"]
    async fn print_environment() {
        let output = sh("VARUNA_ASKED=yes env", 1_000_000).await;
        println!("{}", String::from_utf8_lossy(&output.stdout));
    }

    #[cfg(unix)]
    #[test]
    fn a_command_gets_a_provider_key_only_when_the_user_lists_it_and_no_agent_would_bill_it() {
        let providers = crate::auth::providers::PROVIDERS;
        let keys = providers.iter().flat_map(|one| one.env);
        let keys: Vec<&str> = keys
            .chain(&crate::auth::providers::NOT_READ)
            .copied()
            .collect();
        assert_eq!(seen_by_a_command(&keys, ""), [""; 0]);
        let listed = keys.iter().copied();
        let listed: Vec<_> = listed.filter(|key| !NEVER_PASSED.contains(key)).collect();
        assert!(listed.contains(&"GROQ_API_KEY"));
        assert_eq!(keys.len() - listed.len(), 5);
        assert_eq!(seen_by_a_command(&keys, &keys.join(",")), listed);
    }

    #[test]
    fn what_the_caller_sets_itself_stays() {
        let mut command = Command::new("true");
        // PATH stands in for a secret: tests must not change their own environment.
        pass(&mut command, ["PATH", "VARUNA_NOT_THERE"]);
        assert!(is_set(&command, OsStr::new("PATH")));
        assert!(!is_set(&command, OsStr::new("VARUNA_NOT_THERE")));
        command.env_remove("PATH");
        assert!(!is_set(&command, OsStr::new("PATH")));
    }

    #[test]
    fn editors_and_pagers_never_wait_unless_the_user_chose_them() {
        let mut command = Command::new("true");
        detach(&mut command);
        for (name, value) in [
            ("GIT_EDITOR", "true"),
            ("GIT_TERMINAL_PROMPT", "0"),
            ("PAGER", "cat"),
        ] {
            let set = command
                .as_std()
                .get_envs()
                .find(|(k, _)| *k == name)
                .and_then(|(_, v)| v);
            let expected = std::env::var_os(name).is_none().then_some(value.as_ref());
            assert_eq!(set, expected, "{name}");
        }
    }

    #[tokio::test]
    async fn an_exit_code_survives_a_helper_that_holds_the_pipes() {
        let helper = crate::extend::SLEEP_IN_OWN_SESSION;
        let script = format!("{helper} & sleep 0.5; echo no >&2; exit 2");
        let started = Instant::now();
        let done = sh(&script, 1000).await;
        assert_eq!((done.end, done.status.code()), (End::Exited, Some(2)));
        assert_eq!(done.stderr.trim(), "no");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn output_without_line_breaks_is_kept_or_reported_as_cut() {
        let script = "head -c 9000000 /dev/zero | tr '\\0' x";
        let whole = sh(script, 16 << 20).await;
        assert_eq!((whole.stdout.len(), whole.cut), (9_000_000, false));
        let part = sh(script, 1000).await;
        assert_eq!((part.stdout.len(), part.cut), (1000, true));
    }

    #[tokio::test]
    async fn what_was_said_before_the_limit_is_kept() {
        let command = shell("sh", "echo first; sleep 30").unwrap();
        let limit = Duration::from_millis(700);
        let done = capture(command, None, limit, 1000, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(done.end, End::TimedOut);
        assert_eq!(done.stdout.trim_ascii(), b"first");
    }

    #[test]
    fn long_output_keeps_both_ends() {
        let mut ends = Ends::new(3);
        ends.push(b"abcd");
        ends.push(b"efghi");
        assert_eq!(ends.text(), "abc\n[... 3 bytes omitted ...]\nghi");
    }

    #[tokio::test]
    async fn a_child_can_be_answered_until_we_have_nothing_more_to_say() {
        let script = "while read -r line; do echo \"got $line\"; done; echo closed";
        let (say, input) = tokio::sync::mpsc::unbounded_channel();
        say.send(b"one\n".to_vec()).unwrap();
        let mut say = Some(say);
        let mut heard = Vec::new();
        let command = shell("sh", script).unwrap();
        let never = CancellationToken::new();
        let done = lines(command, input, Limits::total(LIMIT), &never, |line| {
            let line = String::from_utf8_lossy(line).into_owned();
            match line.as_str() {
                "got one" => say.as_ref().unwrap().send(b"two\n".to_vec()).unwrap(),
                "got two" => say = None,
                _ => {}
            }
            heard.push(line);
        });
        assert_eq!(done.await.unwrap().end, End::Exited);
        assert_eq!(heard, ["got one", "got two", "closed"]);
    }

    /// As when a vendor's program is killed: the command it had started runs in a session of its own, and
    /// nobody is left who knows whose it was.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_that_outlived_the_program_that_started_it_is_ended() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pid");
        let helper = crate::extend::SLEEP_IN_OWN_SESSION;
        // The one in the middle ends when it is told to, and its helper stays.
        let script = format!(
            "sh -c '{} > pid & read -r _'; exit 0",
            helper.replace('\'', "'\\''")
        );
        let mut command = shell("sh", &script).unwrap();
        command.current_dir(dir.path());
        let (say, input) = tokio::sync::mpsc::unbounded_channel();
        let never = CancellationToken::new();
        let run = lines(command, input, Limits::total(LIMIT), &never, |_| {});
        let end = async {
            while std::fs::read_to_string(&file)
                .unwrap_or_default()
                .trim()
                .is_empty()
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            // It is looked for at each tick.
            tokio::time::sleep(TICK * 2).await;
            say.send(b"end\n".to_vec()).unwrap();
        };
        let (done, ()) = tokio::join!(run, end);
        assert_eq!(done.unwrap().end, End::Exited);
        let pid = std::fs::read_to_string(&file).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !crate::extend::process_gone(pid.trim()) {
            assert!(Instant::now() < deadline, "process {pid} survived");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// A program with a window, as far as anybody can tell: it is connected to a display. It prints its number.
    #[cfg(target_os = "linux")]
    const WINDOW: &str = r#"python3 -c 'import os, socket, time; s = socket.socket(socket.AF_UNIX); s.connect("wayland-7"); print(os.getpid(), flush=True); time.sleep(30)'"#;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_window_that_a_command_has_opened_stays_unless_just_that_command_is_ended() {
        let script = format!("sleep 30 & echo $!; {WINDOW} & until [ -e go ]; do sleep 0.05; done");
        for (is_over, ends_windows) in [(true, false), (false, false), (false, true)] {
            let dir = tempfile::tempdir().unwrap();
            let display = std::os::unix::net::UnixListener::bind(dir.path().join("wayland-7"));
            let mut taken = None;
            let mut command = shell("bash", &script).unwrap();
            command.current_dir(dir.path());
            let limits = Limits {
                ends_windows: &|| ends_windows,
                ..Limits::total(Duration::from_secs(30))
            };
            let (stop, mut said) = (CancellationToken::new(), String::new());
            let hear = |_, chunk: &[u8]| {
                said += &String::from_utf8_lossy(chunk);
                if said.lines().count() < 2 || taken.is_some() {
                    return;
                }
                // A display takes whoever comes.
                taken = Some(display.as_ref().unwrap().accept().unwrap());
                match is_over {
                    true => std::fs::write(dir.path().join("go"), "").unwrap(),
                    false => stop.cancel(),
                }
            };
            stream(command, None, limits, &stop, hear).await.unwrap();
            let [other, window] = said.lines().collect::<Vec<_>>()[..] else {
                panic!("{said}");
            };
            crate::extend::eventually(|| crate::extend::process_gone(other)).await;
            let stays = !ends_windows;
            assert_eq!(
                !crate::extend::process_gone(window),
                stays,
                "over: {is_over}"
            );
            drop(taken);
            // SAFETY: as in `os`. The test has started it.
            unsafe { libc::kill(window.parse().unwrap(), libc::SIGKILL) };
        }
    }

    // Windows has jobs for this and for the next one.
    #[cfg(unix)]
    #[test]
    fn descendants_are_found_from_ps_output() {
        let macos = "  PID  PPID STARTED                      COMMAND\n    1     0 Mon Dec 28 09:00:00 2026     /sbin/launchd\n  501     1 Tue Dec 29 01:02:03 2026\n  777   501 Tue Dec 29 01:02:04 2026\n  778   777 Tue Dec 29 01:02:05 2026\n  900     1 Tue Dec 29 01:02:06 2026     /bin/varuna __guard\n";
        let table = os::parse_ps(macos);
        assert_eq!(table.len(), 5, "the header is not a process");
        assert_eq!(table[4].started, "Tue Dec 29 01:02:06 2026");
        assert_eq!(table[4].name, "/bin/varuna __guard");
        assert_eq!(os::below(501, &table), [777, 778]);
        assert!(os::below(900, &table).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_number_that_now_belongs_to_somebody_else_is_left_alone() {
        let process = |pid, parent, started: &str| os::Process {
            pid,
            parent,
            started: started.into(),
            ..os::Process::default()
        };
        let seen = [process(777, 501, "a"), process(778, 777, "b")];
        // 777 has ended and its number was given away. 778 lost its parent, and has a child since.
        let now = [
            process(777, 1, "z"),
            process(778, 1, "b"),
            process(779, 778, "c"),
        ];
        assert_eq!(os::left_of(&seen, &now), [778, 779]);
    }

    #[cfg(unix)]
    #[test]
    fn programs_at_work_in_a_folder_are_found_from_lsof_output() {
        let macos = "p1\nfcwd\nn/\np501\nfcwd\nn/work/a b/src\np502\nfcwd\nn/work/a bc\np503\nfcwd\nn/work/a b\n";
        let found = os::working_in(std::path::Path::new("/work/a b"), macos);
        assert_eq!(found, [501, 503]);
    }

    #[tokio::test]
    async fn what_a_child_starts_belongs_to_it_and_to_nobody_else() {
        // The shell of Git for Windows counts its programs in its own way.
        let number = "cat /proc/$$/winpid 2>/dev/null || echo $$";
        let script = format!("sh -c '{number}; sleep 30'; true");
        let stop = CancellationToken::new();
        let start = |family: Family| {
            let (command, stop) = (shell("sh", &script).unwrap(), stop.clone());
            let (heard, mut number) = tokio::sync::mpsc::unbounded_channel();
            let child = tokio::spawn(async move {
                let limits = Limits {
                    family: Some(&family),
                    ..Limits::total(Duration::from_secs(30))
                };
                let hear = |_, said: &[u8]| {
                    if let Ok(number) = String::from_utf8_lossy(said).trim().parse() {
                        heard.send(number).unwrap();
                    }
                };
                stream(command, None, limits, &stop, hear).await.unwrap()
            });
            async move { (child, number.recv().await.unwrap()) }
        };
        let (one, two) = (Family::default(), Family::default());
        let ((child, below_one), (other, below_two)) =
            tokio::join!(start(one.clone()), start(two.clone()));
        assert!(one.has(below_one).await && two.has(below_two).await);
        assert!(!one.has(below_two).await && !two.has(below_one).await);
        assert!(!one.has(std::process::id()).await);
        stop.cancel();
        child.await.unwrap();
        other.await.unwrap();
        assert!(one.0.borrow().is_none(), "its number is free again");
    }

    #[tokio::test]
    async fn time_spent_waiting_for_us_does_not_count() {
        let started = Instant::now();
        let run = async |script: &str, busy: &(dyn Fn() -> bool + Sync)| {
            let limits = Limits {
                busy,
                ..Limits::total(Duration::from_millis(100))
            };
            let never = CancellationToken::new();
            let command = shell("sh", script).unwrap();
            let done = stream(command, None, limits, &never, |_, _| {}).await;
            done.unwrap().0
        };
        assert_eq!(run("sleep 0.6", &|| true).await, End::Exited);
        let a_while = Duration::from_secs(1);
        let busy = || started.elapsed() < a_while;
        assert_eq!(run("sleep 30", &busy).await, End::TimedOut);
        assert!(started.elapsed() > a_while);
    }

    #[tokio::test]
    async fn the_clock_goes_on_where_it_stopped_when_a_silent_child_waited_for_us() {
        let started = Instant::now();
        let asked = || (500..2000).contains(&started.elapsed().as_millis());
        let limits = Limits {
            busy: &asked,
            ..Limits::total(Duration::from_millis(1500))
        };
        let never = CancellationToken::new();
        let command = shell("sh", "sleep 30").unwrap();
        let (end, _) = stream(command, None, limits, &never, |_, _| {})
            .await
            .unwrap();
        // Half a second before the question and a second after it. The question took one and a half.
        assert_eq!(end, End::TimedOut);
        let took = started.elapsed();
        assert!((2600..3600).contains(&took.as_millis()), "{took:?}");
    }
}
