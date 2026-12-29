//! What is left of the programs that Varuna started, and what of it may be ended.
//! opencode knows only the group of a command, `packages/process-daemon/src/service/pipe/unix.rs`, so there
//! a server that has left the group goes on for good. Here it is found by a mark in its environment.
//!
//! What the user may be using by now is left alone: a program with a window, one that the desktop runs as an
//! app of its own, a terminal such as tmux, and one that has left its command and works outside the project.
// shortcut: a program that writes over its own environment, as postgres does, cannot be found once it has
// left the session of its command; make Varuna the parent of orphans if one is ever missed.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::{GRACE, Process, below, is_guard, processes, send};
use crate::process::Left;

/// The variable with the mark. Everything that one Varuna starts has the same, and nothing else has it.
pub(super) const MARK: &str = "VARUNA_STARTED";
/// What was started while the others ended is found when it is looked again.
const ROUNDS: usize = 3;
const LOOK_AGAIN: Duration = Duration::from_millis(20);

/// All that has to be known to find what one Varuna started.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Known {
    pub mark: String,
    /// Its children that it still waits for. Each leads a session, whose number is free again after that.
    pub children: BTreeSet<i32>,
    /// The projects it works in.
    pub folders: BTreeSet<PathBuf>,
}

/// A process of ours, with what decides about it.
#[derive(Debug, Clone, Default)]
pub(super) struct Ours {
    pub process: Process,
    has_window: bool,
    /// The desktop runs it as an app of its own.
    is_app: bool,
    in_project: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Decision {
    pub end: BTreeSet<i32>,
    /// Left alone, with all that belongs to it.
    pub leave: BTreeSet<i32>,
}

/// `children` are the sessions of commands. What is in one or was started from one ends with it, unless it has
/// a window. What has left them is judged session by session.
pub(super) fn decide(ours: &[Ours], children: &BTreeSet<i32>) -> Decision {
    let find = |pid: i32| ours.iter().find(|one| one.process.pid == pid);
    let above = |one: &Ours| find(one.process.parent);
    let belongs_to_a_command = |one: &Ours| {
        std::iter::successors(find(one.process.pid), |one| above(one))
            .any(|one| children.contains(&one.process.session))
    };
    let may_be_used = |one: &Ours| {
        let mut session = ours
            .iter()
            .filter(|other| other.process.session == one.process.session);
        session.any(|one| match above(one) {
            // Whoever is above it holds the other end of its terminal.
            Some(_) => one.has_window || one.is_app || one.process.terminal,
            None => one.has_window || one.is_app || !one.in_project,
        })
    };
    let alone = ours
        .iter()
        .filter(|one| one.has_window || !belongs_to_a_command(one) && may_be_used(one));
    let table: Vec<Process> = ours.iter().map(|one| one.process.clone()).collect();
    let mut leave: BTreeSet<i32> = BTreeSet::new();
    for one in alone {
        leave.insert(one.process.pid);
        leave.extend(below(one.process.pid, &table));
        if one.process.terminal {
            let holders = std::iter::successors(above(one), |one| above(one));
            leave.extend(holders.map(|one| one.process.pid));
        }
    }
    let all = ours.iter().map(|one| one.process.pid);
    Decision {
        end: all.filter(|pid| !leave.contains(pid)).collect(),
        leave,
    }
}

/// What of these ends together with the command that leads the session `child`, and what is left alone.
pub(super) fn with_command(child: i32, pids: &BTreeSet<i32>, all: &[Process]) -> Decision {
    let around = facts::Around::look();
    let of_command = all.iter().filter(|one| pids.contains(&one.pid));
    let ours: Vec<Ours> = of_command
        .map(|one| Ours {
            // Wherever it works, this command has started it.
            in_project: true,
            ..facts::about(one, &around, &BTreeSet::new())
        })
        .collect();
    // What shares our own session was not started as a command of its own, and has not left anything.
    // SAFETY: always succeeds, and changes nothing.
    let own = unsafe { libc::getsid(0) };
    decide(&ours, &BTreeSet::from([child, own]))
}

/// Everything of one Varuna that still runs.
fn all_of(known: &Known) -> Vec<Ours> {
    let all = processes();
    let mut pids: BTreeSet<i32> = BTreeSet::new();
    for one in &all {
        if known.children.contains(&one.session) || facts::is_marked(one.pid, &known.mark) {
            pids.insert(one.pid);
            pids.extend(below(one.pid, &all));
        }
    }
    // Neither whoever looks, nor anything that waits for it.
    let mut own = i32::try_from(std::process::id()).ok();
    while let Some(pid) = own {
        pids.remove(&pid);
        own = all.iter().find(|one| one.pid == pid).map(|one| one.parent);
    }
    let around = facts::Around::look();
    all.iter()
        .filter(|one| pids.contains(&one.pid) && facts::is_of_this_user(one.pid))
        // One of a Varuna that a command has started. It ends by itself, after what that one leaves.
        .filter(|one| !is_guard(one))
        .map(|one| facts::about(one, &around, &known.folders))
        .collect()
}

/// Ends what one Varuna has left running, except what the user may be using. Takes a moment.
pub(super) fn end(known: &Known) -> Left {
    let mut left = Left::default();
    for round in 0..ROUNDS {
        let ours = all_of(known);
        let Decision { end, leave } = decide(&ours, &known.children);
        let is_command = |one: &&Ours| known.children.contains(&one.process.session);
        let leaving = ours.iter().filter(|one| leave.contains(&one.process.pid));
        left.running = names(leaving);
        if end.is_empty() {
            break;
        }
        let ending = ours.iter().filter(|one| end.contains(&one.process.pid));
        // Whoever started a command knows of it.
        for name in names(ending.clone().filter(|one| !is_command(one))) {
            if !left.ended.contains(&name) {
                left.ended.push(name);
            }
        }
        let doomed = Handles::of(ending.map(|one| &one.process));
        if round == 0 {
            doomed.send(libc::SIGTERM);
            doomed.wait();
        }
        doomed.send(libc::SIGKILL);
        doomed.wait();
    }
    left
}

/// Those that no other one of these has started, each with its arguments.
fn names<'a>(among: impl Iterator<Item = &'a Ours> + Clone) -> Vec<String> {
    let is_first = |one: &&Ours| !among.clone().any(|it| it.process.pid == one.process.parent);
    let first = among.clone().filter(is_first);
    first.map(|one| facts::command_line(&one.process)).collect()
}

/// These processes, and never another one that has got the number of one since.
pub(super) struct Handles(Vec<Handle>);

impl Handles {
    pub(super) fn of<'a>(processes: impl Iterator<Item = &'a Process>) -> Self {
        Self(processes.filter_map(Handle::of).collect())
    }

    pub(super) fn send(&self, signal: i32) {
        self.0.iter().for_each(|one| one.send(signal));
    }

    fn wait(&self) {
        let until = Instant::now() + GRACE;
        while Instant::now() < until && !self.0.iter().all(Handle::is_gone) {
            std::thread::sleep(LOOK_AGAIN);
        }
    }
}

struct Handle {
    process: Process,
    /// `None` before Linux 5.3.
    #[cfg(target_os = "linux")]
    file: Option<std::os::fd::OwnedFd>,
}

#[cfg(target_os = "linux")]
impl Handle {
    /// `None` when it has ended.
    fn of(process: &Process) -> Option<Self> {
        use std::os::fd::{FromRawFd, OwnedFd};
        // SAFETY: takes plain integers. A number that is not negative is a new file of ours.
        let file = unsafe {
            let file = libc::syscall(libc::SYS_pidfd_open, process.pid, 0);
            let file = i32::try_from(file).ok().filter(|file| *file >= 0);
            file.map(|file| OwnedFd::from_raw_fd(file))
        };
        let handle = Self {
            process: process.clone(),
            file,
        };
        // Looked at after the file is open, which stays with this one process.
        (!handle.is_gone()).then_some(handle)
    }

    fn send(&self, signal: i32) {
        use std::os::fd::AsRawFd;
        match &self.file {
            // SAFETY: the file is open, and nothing else is passed on.
            Some(file) => unsafe {
                let nothing = std::ptr::null::<libc::siginfo_t>();
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    file.as_raw_fd(),
                    signal,
                    nothing,
                    0,
                );
            },
            None if self.is_gone() => {}
            None => send(self.process.pid, signal),
        }
    }

    fn is_gone(&self) -> bool {
        super::look_at(self.process.pid).is_none_or(|now| now.started != self.process.started)
    }
}

#[cfg(not(target_os = "linux"))]
impl Handle {
    fn of(process: &Process) -> Option<Self> {
        Some(Self {
            process: process.clone(),
        })
    }

    fn send(&self, signal: i32) {
        send(self.process.pid, signal);
    }

    fn is_gone(&self) -> bool {
        // SAFETY: signal 0 only asks whether the process is there.
        unsafe { libc::kill(self.process.pid, 0) == -1 }
    }
}

#[cfg(target_os = "linux")]
#[path = "display.rs"]
mod display;

#[cfg(target_os = "linux")]
mod facts {
    use std::collections::{BTreeSet, HashSet};
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};

    use super::{MARK, Ours, Process, display};

    /// Longer ones are cut, in characters.
    const MAX_LINE: usize = 80;

    /// What is the same for all.
    pub(super) struct Around {
        /// The sockets that are connected to a display.
        displays: HashSet<u32>,
        /// Whoever starts an app properly puts it into a control group of its own, and not into this one.
        group: Option<String>,
    }

    impl Around {
        pub(super) fn look() -> Self {
            Self {
                // A kernel that does not tell is one of a container or a server, without windows.
                displays: display::connected().unwrap_or_default(),
                group: fs::read_to_string("/proc/self/cgroup").ok(),
            }
        }
    }

    pub(super) fn is_marked(pid: i32, mark: &str) -> bool {
        let ours = format!("{MARK}={mark}");
        // Only of the user's own programs can it be read.
        let variables = fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
        let mut variables = variables.split(|byte| *byte == 0);
        !mark.is_empty() && variables.any(|one| one == ours.as_bytes())
    }

    pub(super) fn is_of_this_user(pid: i32) -> bool {
        // SAFETY: always succeeds, and changes nothing.
        let user = unsafe { libc::geteuid() };
        fs::metadata(format!("/proc/{pid}")).is_ok_and(|about| about.uid() == user)
    }

    pub(super) fn about(one: &Process, around: &Around, folders: &BTreeSet<PathBuf>) -> Ours {
        let there = PathBuf::from(format!("/proc/{}", one.pid));
        let group = fs::read_to_string(there.join("cgroup")).ok();
        let folder = fs::read_link(there.join("cwd")).unwrap_or_default();
        Ours {
            process: one.clone(),
            has_window: sockets(&there).any(|socket| around.displays.contains(&socket)),
            is_app: group.is_some() && group != around.group,
            in_project: folders.iter().any(|project| folder.starts_with(project)),
        }
    }

    /// The numbers of its sockets.
    fn sockets(process: &Path) -> impl Iterator<Item = u32> {
        let files = fs::read_dir(process.join("fd")).into_iter().flatten();
        let leads = files.filter_map(|file| fs::read_link(file.ok()?.path()).ok());
        leads.filter_map(|lead| {
            let number = lead.to_str()?.strip_prefix("socket:[")?;
            number.strip_suffix(']')?.parse().ok()
        })
    }

    pub(super) fn command_line(one: &Process) -> String {
        let line = fs::read(format!("/proc/{}/cmdline", one.pid)).unwrap_or_default();
        let line = String::from_utf8_lossy(&line).replace('\0', " ");
        match line.trim().char_indices().nth(MAX_LINE) {
            Some((end, _)) => format!("{}…", &line.trim()[..end]),
            None if line.trim().is_empty() => one.name.clone(),
            None => line.trim().to_owned(),
        }
    }
}

/// macOS starts an app on its own, so none of them is ours. Nothing there tells who has started a program
/// that left its command: only what is in the session of a command or below it is found.
#[cfg(not(target_os = "linux"))]
mod facts {
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    use super::{Ours, Process};

    pub(super) struct Around;

    impl Around {
        pub(super) fn look() -> Self {
            Self
        }
    }

    pub(super) fn is_marked(_: i32, _: &str) -> bool {
        false
    }

    /// A signal to another user's program is refused.
    pub(super) fn is_of_this_user(_: i32) -> bool {
        true
    }

    pub(super) fn about(one: &Process, _: &Around, _: &BTreeSet<PathBuf>) -> Ours {
        Ours {
            process: one.clone(),
            ..Ours::default()
        }
    }

    pub(super) fn command_line(one: &Process) -> String {
        one.name.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A process in the project, without a window.
    fn at(pid: i32, parent: i32, session: i32) -> Ours {
        Ours {
            process: Process {
                pid,
                parent,
                session,
                ..Process::default()
            },
            in_project: true,
            ..Ours::default()
        }
    }

    fn window(one: Ours) -> Ours {
        Ours {
            has_window: true,
            ..one
        }
    }

    fn terminal(mut one: Ours) -> Ours {
        one.process.terminal = true;
        one
    }

    fn elsewhere(one: Ours) -> Ours {
        Ours {
            in_project: false,
            ..one
        }
    }

    /// What is left alone of these, when the command 10 still runs.
    fn left(ours: &[Ours]) -> Vec<i32> {
        let Decision { end, leave } = decide(ours, &BTreeSet::from([10]));
        assert_eq!(
            end.len() + leave.len(),
            ours.len(),
            "each is one or the other"
        );
        assert!(end.is_disjoint(&leave));
        leave.into_iter().collect()
    }

    #[test]
    fn a_command_ends_with_all_that_it_has_started() {
        let of_command = [
            at(10, 1, 10),
            at(11, 10, 10),
            // It has left the session, or has a terminal of its own, but its command is still there.
            elsewhere(at(12, 11, 12)),
            terminal(at(13, 11, 13)),
            // What started it has ended.
            elsewhere(at(14, 1, 10)),
        ];
        assert!(left(&of_command).is_empty());
    }

    #[test]
    fn a_server_that_has_left_its_command_ends() {
        let server = [at(20, 1, 20), elsewhere(at(21, 20, 20)), at(22, 1, 22)];
        assert!(left(&server).is_empty());
        // Whoever held the other end of its terminal is gone.
        assert!(left(&[terminal(at(20, 1, 20))]).is_empty());
    }

    #[test]
    fn a_window_stays_and_the_server_that_opened_it_ends() {
        let page = [
            at(10, 1, 10),
            window(at(11, 10, 10)),
            at(12, 11, 10),
            at(13, 11, 13),
        ];
        assert_eq!(left(&page), [11, 12, 13]);
        assert_eq!(left(&[window(at(20, 1, 20)), at(21, 1, 20)]), [20, 21]);
    }

    #[test]
    fn a_terminal_stays_with_all_that_runs_in_it() {
        let tmux = [
            at(20, 1, 20),
            terminal(at(21, 20, 21)),
            terminal(at(22, 21, 21)),
            at(23, 22, 23),
        ];
        assert_eq!(left(&tmux), [20, 21, 22, 23]);
    }

    #[test]
    fn a_program_that_serves_more_than_the_project_stays() {
        // An agent for keys goes to `/`.
        assert_eq!(left(&[elsewhere(at(20, 1, 20))]), [20]);
        let app = Ours {
            is_app: true,
            ..at(20, 1, 20)
        };
        assert_eq!(left(&[app, at(21, 20, 20)]), [20, 21]);
    }
}
