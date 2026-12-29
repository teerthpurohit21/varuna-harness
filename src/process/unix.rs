//! Linux and macOS: a session of its own, and signals.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use tokio::process::{Child, Command};
use tokio::time::timeout;

#[path = "guard.rs"]
mod guard;
#[path = "leftover.rs"]
mod leftover;

use leftover::Handles;

pub use guard::was_guard;
pub(crate) use guard::{clear, guard, work_in};

/// What `parse_ps` reads.
const COLUMNS: &str = "pid,ppid,lstart,command";
/// For a child to stop its own helpers.
const GRACE: Duration = Duration::from_secs(2);

pub(crate) fn program(name: impl AsRef<OsStr>) -> Command {
    Command::new(name)
}

/// Looked up on every call so a program installed mid-session is found.
pub(crate) fn find(program: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let executable = |path: &PathBuf| {
        path.metadata()
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    };
    if program.components().count() > 1 {
        return Some(program.to_path_buf()).filter(executable);
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(program))
        .find(executable)
}

/// `shell -c script`.
pub(crate) fn shell(shell: &str, script: &str) -> std::io::Result<Command> {
    let mut command = Command::new(shell);
    command.args(["-c", script]);
    Ok(command)
}

/// The signal that ended a process.
pub(crate) fn signal(status: ExitStatus) -> Option<i32> {
    std::os::unix::process::ExitStatusExt::signal(&status)
}

/// So that what it starts is found again when nobody knows any more who started it.
pub(super) fn mark(command: &mut Command) {
    command.env(leftover::MARK, guard::mark());
}

pub(super) fn own_session(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: setsid is async-signal-safe and touches only the new child.
    unsafe {
        command.pre_exec(|| match libc::setsid() {
            -1 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
}

/// One running process. Numbers are given away again, so it is only the same one when it also started then.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Process {
    pub pid: i32,
    pub parent: i32,
    pub session: i32,
    /// It has a terminal, which we never give a child. Not known on macOS.
    pub terminal: bool,
    /// Compared, never read.
    pub started: String,
    /// macOS adds how it was started.
    pub name: String,
}

/// A child started after `detach`. Dropping it kills what the child left running, except a program with a
/// window: the user may be using the browser that it opened.
// shortcut: a process that left the session and whose own parent has exited is known only if `look` saw it
// before. The others are ended together with Varuna, see `leftover`.
pub(crate) struct Group {
    id: Option<u32>,
    /// What was found below the child so far.
    seen: Vec<Process>,
}

impl Group {
    pub(crate) fn of(child: &Child) -> Self {
        let group = Self {
            id: child.id(),
            seen: Vec::new(),
        };
        group.pid().into_iter().for_each(guard::started);
        group
    }

    /// Remembers what the child has started. Once its parent has ended a process cannot be traced any more.
    pub(super) fn look(&mut self) {
        let Some(pid) = self.pid() else {
            return;
        };
        let table = processes();
        let mut now = left_of(&self.seen, &table);
        now.extend(below(pid, &table));
        self.seen = table;
        self.seen.retain(|process| now.contains(&process.pid));
    }

    pub(super) fn kin(&self) -> Option<Kin> {
        self.pid().map(Kin)
    }

    fn pid(&self) -> Option<i32> {
        self.id
            .and_then(|id| i32::try_from(id).ok())
            .filter(|pid| *pid > 1)
    }

    /// What ends now. Collected before a kill: once the parent dies its detached children cannot be traced.
    fn doomed(&self, pid: i32, windows_too: bool) -> Doomed {
        let table = processes();
        let mut all: BTreeSet<i32> = left_of(&self.seen, &table).into_iter().collect();
        all.extend(below(pid, &table));
        let session = table.iter().filter(|one| one.session == pid);
        all.extend(session.map(|one| one.pid));
        // The guard of a Varuna that runs in there ends what that one leaves.
        all.retain(|pid| !table.iter().any(|one| one.pid == *pid && is_guard(one)));
        let leave = match windows_too {
            true => BTreeSet::new(),
            false => leftover::with_command(pid, &all, &table).leave,
        };
        let end = |one: &&Process| all.contains(&one.pid) && !leave.contains(&one.pid);
        Doomed {
            // The whole group also has what was started a moment ago.
            group: leave.is_empty().then_some(pid),
            each: Handles::of(table.iter().filter(end)),
        }
    }

    /// The group, and descendants that left it.
    pub(crate) fn kill(&self) {
        let Some(pid) = self.pid() else {
            return;
        };
        // SAFETY: signal 0 only asks whether the group is there.
        let is_gone = unsafe { libc::kill(-pid, 0) == -1 };
        if !is_gone || !self.seen.is_empty() {
            self.doomed(pid, false).send(libc::SIGKILL);
        }
    }

    /// The child has ended, and what it left behind goes too.
    pub(super) fn finish(self) {
        self.kill();
        self.forget();
    }

    /// TERM, a grace period so the child can stop its own helpers, then KILL.
    pub(super) async fn stop(self, child: &mut Child, windows_too: bool) {
        if let Some(pid) = self.pid() {
            let doomed = self.doomed(pid, windows_too);
            doomed.send(libc::SIGTERM);
            let _ = timeout(GRACE, child.wait()).await;
            doomed.send(libc::SIGKILL);
        }
        let _ = child.kill().await;
        self.forget();
    }

    /// The number may soon be another process's.
    fn forget(mut self) {
        self.pid().into_iter().for_each(guard::ended);
        self.id = None;
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
        self.pid().into_iter().for_each(guard::ended);
    }
}

struct Doomed {
    group: Option<i32>,
    each: Handles,
}

impl Doomed {
    fn send(&self, signal: i32) {
        if let Some(leader) = self.group {
            send(-leader, signal);
        }
        self.each.send(signal);
    }
}

/// How a child and what it started are recognised.
#[derive(Debug, Clone)]
pub(super) struct Kin(i32);

impl Kin {
    #[cfg(test)]
    pub(super) fn of(child: u32) -> Self {
        Self(child.try_into().unwrap())
    }

    pub(super) fn has(&self, pid: u32) -> bool {
        let Ok(pid) = i32::try_from(pid) else {
            return false;
        };
        // SAFETY: getsid(2) takes a plain integer. Nobody can join a session, only leave one.
        let same_session = unsafe { libc::getsid(pid) } == self.0;
        same_session || pid == self.0 || below(self.0, &processes()).contains(&pid)
    }
}

/// For an exit that runs no destructors: nothing Varuna started may go on without it. What cannot be found
/// from here is left to the guard.
pub(crate) fn kill_all() {
    let own = i32::try_from(std::process::id()).unwrap_or(0);
    if own <= 1 {
        return;
    }
    let children = processes().into_iter().filter(|one| one.parent == own);
    for child in children.filter(|one| !is_guard(one)) {
        let mut group = Group {
            id: u32::try_from(child.pid).ok(),
            // Also one that shares our session.
            seen: vec![child],
        };
        group.kill();
        group.id = None;
    }
}

fn is_guard(process: &Process) -> bool {
    // Only one of these is known: Linux gives the name, and macOS how it was started.
    process.name == guard::NAME || process.name.ends_with(&format!(" {}", guard::ARGUMENT))
}

/// To one process, or to a group when the number is negative.
fn send(to: i32, signal: i32) {
    // SAFETY: kill(2) takes plain integers. That nobody is there any more is only an error.
    unsafe { libc::kill(to, signal) };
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

fn processes() -> Vec<Process> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        // macOS has no /proc.
        return parse_ps(&printed_by("ps", &["-axo", COLUMNS]));
    };
    let numbers = entries.flatten();
    let numbers = numbers.filter_map(|entry| entry.file_name().to_str()?.parse().ok());
    numbers.filter_map(look_at).collect()
}

/// When a child of ours started. Empty when it has ended already.
fn begun(pid: i32) -> String {
    let about = match cfg!(target_os = "linux") {
        true => look_at(pid),
        false => {
            let about = printed_by("ps", &["-o", COLUMNS, "-p", &pid.to_string()]);
            parse_ps(&about).into_iter().next()
        }
    };
    about.map(|one| one.started).unwrap_or_default()
}

/// `None` when it has ended, also when nobody has waited for it yet.
fn look_at(pid: i32) -> Option<Process> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // See proc_pid_stat(5). The name can have anything in it, so the fields are counted from behind it.
    let (before, after) = stat.rsplit_once(')')?;
    let fields: Vec<&str> = after.split_whitespace().collect();
    let [state, parent, _, session, terminal, ..] = fields[..] else {
        return None;
    };
    let process = Process {
        pid,
        parent: parent.parse().ok()?,
        session: session.parse().ok()?,
        terminal: terminal != "0",
        started: (*fields.get(19)?).to_owned(),
        name: before.split_once('(')?.1.to_owned(),
    };
    (!matches!(state, "Z" | "X")).then_some(process)
}

pub(super) fn parse_ps(text: &str) -> Vec<Process> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let pid = words.next()?.parse().ok()?;
            Some(Process {
                pid,
                parent: words.next()?.parse().ok()?,
                // SAFETY: takes a plain integer. -1 when it has ended meanwhile, which is nobody's.
                session: unsafe { libc::getsid(pid) },
                // Such as "Tue Dec 29 01:02:03 2026".
                started: words.by_ref().take(5).collect::<Vec<_>>().join(" "),
                name: words.collect::<Vec<_>>().join(" "),
                ..Process::default()
            })
        })
        .collect()
}

/// Those of `seen` that still run, and everything below them.
pub(super) fn left_of(seen: &[Process], table: &[Process]) -> Vec<i32> {
    let same = |now: &&Process| {
        let mut seen = seen.iter();
        seen.any(|then| then.pid == now.pid && then.started == now.started)
    };
    let mut left = Vec::new();
    for process in table.iter().filter(same) {
        left.push(process.pid);
        left.extend(below(process.pid, table));
    }
    left.sort_unstable();
    left.dedup();
    left
}

/// Every process below `root`, including those that started their own group.
pub(super) fn below(root: i32, table: &[Process]) -> Vec<i32> {
    let mut found = vec![root];
    let mut next = 0;
    while next < found.len() {
        let parent = found[next];
        found.extend(
            table
                .iter()
                .filter(|process| process.parent == parent)
                .map(|process| process.pid),
        );
        next += 1;
    }
    found.split_off(1)
}
