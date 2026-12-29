//! Linux and macOS: a session of its own, and signals.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use tokio::process::{Child, Command};
use tokio::time::timeout;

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

/// Only Windows needs it: `kill_all` finds the children here.
pub(crate) fn guard() {}

pub(super) fn own_session(command: &mut Command) {
    // SAFETY: setsid is async-signal-safe and touches only the new child.
    unsafe {
        command.pre_exec(|| match libc::setsid() {
            -1 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
}

/// One running process. Numbers are given away again, so it is only the same one when it also started then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Process {
    pub pid: i32,
    pub parent: i32,
    /// Compared, never read.
    pub started: String,
}

/// A child started after `detach`. Dropping it kills everything the child left running.
// shortcut: a process that left the session and whose own parent has exited is known only if `look` saw it
// before; make Varuna the parent of orphans (PR_SET_CHILD_SUBREAPER) if one is ever missed.
pub(crate) struct Group {
    id: Option<u32>,
    /// What was found below the child so far.
    seen: Vec<Process>,
}

impl Group {
    pub(crate) fn of(child: &Child) -> Self {
        Self {
            id: child.id(),
            seen: Vec::new(),
        }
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

    fn signal(&self, signal: i32) {
        if let Some(pid) = self.pid() {
            // SAFETY: kill(2) takes plain integers; a gone group only yields ESRCH.
            unsafe { libc::kill(-pid, signal) };
        }
    }

    /// Collected before a kill: once the parent dies its detached children cannot be traced.
    fn strays(&self) -> Vec<i32> {
        let Some(pid) = self.pid() else {
            return Vec::new();
        };
        let table = processes();
        let mut strays = left_of(&self.seen, &table);
        strays.extend(below(pid, &table));
        strays
    }

    /// The group, and descendants that left it.
    pub(crate) fn kill(&self) {
        let strays = self.strays();
        self.signal(libc::SIGKILL);
        kill_each(&strays);
    }

    /// The child has ended, and what it left behind goes too.
    pub(super) fn finish(mut self) {
        self.signal(libc::SIGKILL);
        if !self.seen.is_empty() {
            kill_each(&left_of(&self.seen, &processes()));
        }
        // The number may soon be another process's.
        self.id = None;
    }

    /// TERM, a grace period so the child can stop its own helpers, then KILL.
    pub(super) async fn stop(mut self, child: &mut Child) {
        let strays = self.strays();
        self.signal(libc::SIGTERM);
        let _ = timeout(GRACE, child.wait()).await;
        self.signal(libc::SIGKILL);
        kill_each(&strays);
        let _ = child.kill().await;
        self.id = None;
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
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

fn processes() -> Vec<Process> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        // macOS has no /proc.
        return parse_ps(&printed_by("ps", &["-axo", "pid,ppid,lstart"]));
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
            // See proc_pid_stat(5): `ppid` is the second field after the name, `starttime` the twentieth.
            let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
            Some(Process {
                pid,
                parent: fields.nth(1)?.parse().ok()?,
                started: fields.nth(17)?.to_owned(),
            })
        })
        .collect()
}

pub(super) fn parse_ps(text: &str) -> Vec<Process> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            Some(Process {
                pid: words.next()?.parse().ok()?,
                parent: words.next()?.parse().ok()?,
                started: words.collect::<Vec<_>>().join(" "),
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
