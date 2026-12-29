//! What is left of the programs that Varuna started, and what of it may be ended.
//! opencode knows only the group of a command, `packages/process-daemon/src/service/pipe/unix.rs`, so there
//! a server that has left the group goes on for good. Here it is found by a mark in its environment.
//!
//! What the user may be using by now is left alone: a program with a window, one that the desktop runs as an
//! app of its own, a terminal such as tmux, and one that has left its command and works outside the project.
// shortcut: a program that writes over its own environment, as postgres does, cannot be found once it has
// left the session of its command; make Varuna the parent of orphans if one is ever missed.

use std::collections::{BTreeMap, BTreeSet};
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
    /// Its children that it still waits for, and when each started. Each leads a session, whose number can be
    /// that of somebody else after that.
    pub children: BTreeMap<i32, String>,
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

/// The sessions of the commands that still run. Varuna may have been killed before it could say that one had
/// ended, and then the user can have a session with its number.
fn commands(known: &Known, all: &[Process], is_marked: impl Fn(i32) -> bool) -> BTreeSet<i32> {
    let is_ours = |session: i32, started: &str| {
        let leader = all.iter().find(|one| one.pid == session);
        let mut members = all.iter().filter(|one| one.session == session);
        match leader {
            Some(leader) => leader.started == started,
            // A number is not given away while somebody is left in the session.
            None => members.any(|one| is_marked(one.pid)),
        }
    };
    let children = known.children.iter();
    let ours = children.filter(|(session, started)| is_ours(**session, started));
    ours.map(|(session, _)| *session).collect()
}

/// Everything of one Varuna that still runs, and which sessions of it are commands.
fn all_of(known: &Known) -> (Vec<Ours>, BTreeSet<i32>) {
    let all = processes();
    let is_marked = |pid| facts::is_marked(pid, &known.mark);
    let commands = commands(known, &all, is_marked);
    let mut pids: BTreeSet<i32> = BTreeSet::new();
    for one in &all {
        if commands.contains(&one.session) || is_marked(one.pid) {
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
    let ours = all
        .iter()
        .filter(|one| pids.contains(&one.pid) && facts::is_of_this_user(one.pid))
        // One of a Varuna that a command has started. It ends by itself, after what that one leaves.
        .filter(|one| !is_guard(one))
        .map(|one| facts::about(one, &around, &known.folders))
        .collect();
    (ours, commands)
}

/// Ends what one Varuna has left running, except what the user may be using. Takes a moment.
pub(super) fn end(known: &Known) -> Left {
    let mut left = Left::default();
    for round in 0..ROUNDS {
        let (ours, commands) = all_of(known);
        let Decision { end, leave } = decide(&ours, &commands);
        let is_command = |one: &&Ours| commands.contains(&one.process.session);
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

/// Those that no other one of these has started. Without their arguments, which can hold a password.
fn names<'a>(among: impl Iterator<Item = &'a Ours> + Clone) -> Vec<String> {
    let is_first = |one: &&Ours| !among.clone().any(|it| it.process.pid == one.process.parent);
    let first = among.clone().filter(is_first);
    let named = first.map(|one| {
        format!(
            "{} (process {})",
            facts::name(&one.process),
            one.process.pid
        )
    });
    named.collect()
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

    pub(super) fn name(one: &Process) -> &str {
        &one.name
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

    /// Without what it was started with.
    pub(super) fn name(one: &Process) -> &str {
        let program = one.name.split(' ').next().unwrap_or_default();
        program.rsplit('/').next().unwrap_or_default()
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
    fn a_session_of_the_user_with_the_number_of_a_command_is_not_ours() {
        let process = |pid, started: &str| Process {
            pid,
            session: 10,
            started: started.into(),
            ..Process::default()
        };
        let known = Known {
            children: BTreeMap::from([(10, "then".into())]),
            ..Known::default()
        };
        let is_ours = |all: &[Process], marked: &[i32]| {
            !commands(&known, all, |pid| marked.contains(&pid)).is_empty()
        };
        assert!(is_ours(&[process(10, "then"), process(11, "later")], &[]));
        assert!(!is_ours(&[process(10, "now"), process(11, "later")], &[]));
        // The one that led it has ended.
        assert!(is_ours(
            &[process(11, "later"), process(12, "later")],
            &[12]
        ));
        assert!(!is_ours(&[process(11, "later")], &[]));
    }

    #[test]
    fn only_the_command_itself_is_ended_and_not_the_next_program_with_its_number() {
        let mut command = std::process::Command::new("sleep");
        crate::process::os::own_session(command.arg("30"));
        let mut child = command.spawn().unwrap();
        let pid = i32::try_from(child.id()).unwrap();
        let known = |started: String| Known {
            children: BTreeMap::from([(pid, started)]),
            ..Known::default()
        };
        assert_eq!(end(&known("another time".into())), Left::default());
        assert!(child.try_wait().unwrap().is_none());
        end(&known(super::super::begun(pid)));
        assert!(!child.wait().unwrap().success());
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
