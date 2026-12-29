//! A second Varuna that waits for the first one to end, and then ends what that one has left running. Only
//! so is nothing left after a `kill -9`, which gives the first one no moment for it.
//! opencode has a service for this, which ends its programs when the connection of their owner closes:
//! `packages/process-daemon/src/service/ownership.rs`.

use std::io::{ErrorKind, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use super::leftover::{self, Known};
use super::{begun, own_session};
use crate::process::Left;

/// What the second one is started with, and nothing else.
pub(super) const ARGUMENT: &str = "__guard";
/// Its name in the list of processes.
pub(super) const NAME: &str = "varuna-guard";
/// How often it looks whether the first one is still there: another program may hold its pipe open. In ms.
const LOOK: i32 = 5_000;
/// For `ps` on macOS.
const PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

#[derive(Default)]
struct State {
    /// This is the program itself, and not a test.
    is_on: bool,
    has_started: bool,
    known: Known,
    /// What the guard reads.
    pipe: Option<ChildStdin>,
}

fn state() -> MutexGuard<'static, State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    let state = STATE.get_or_init(Mutex::default);
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// From here on whatever is started ends with Varuna, however that ends.
pub(crate) fn guard() {
    let mut state = state();
    state.is_on = true;
    state.known.mark = mark().into();
}

/// What tells the programs of this Varuna from all others.
pub(super) fn mark() -> &'static str {
    static MARK: OnceLock<String> = OnceLock::new();
    MARK.get_or_init(|| uuid::Uuid::new_v4().simple().to_string())
}

/// What the guard is told, a line each.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Word {
    Mark(String),
    /// The number, and when it started.
    Started(i32, String),
    Ended(i32),
    Folder(PathBuf),
}

impl Word {
    fn line(&self) -> String {
        match self {
            Self::Mark(mark) => format!("mark {mark}\n"),
            Self::Started(pid, when) => format!("started {pid} {when}\n"),
            Self::Ended(pid) => format!("ended {pid}\n"),
            // One that is no text, or has a line break in it, is not found again. Nothing in it is ended then.
            Self::Folder(folder) => format!("folder {}\n", folder.display()),
        }
    }

    fn of(line: &str) -> Option<Self> {
        let (name, rest) = line.split_once(' ')?;
        match name {
            "mark" => Some(Self::Mark(rest.into())),
            "started" => {
                let (pid, when) = rest.split_once(' ')?;
                Some(Self::Started(pid.parse().ok()?, when.into()))
            }
            "ended" => rest.parse().ok().map(Self::Ended),
            "folder" => Some(Self::Folder(rest.into())),
            _ => None,
        }
    }

    fn learned_by(self, known: &mut Known) {
        match self {
            Self::Mark(mark) => known.mark = mark,
            Self::Started(pid, when) => drop(known.children.insert(pid, when)),
            Self::Ended(pid) => drop(known.children.remove(&pid)),
            Self::Folder(folder) => drop(known.folders.insert(folder)),
        }
    }
}

impl Known {
    fn lines(&self) -> String {
        let mark = [Word::Mark(self.mark.clone())].into_iter();
        let folders = self.folders.iter().cloned().map(Word::Folder);
        let children = self.children.iter();
        let children = children.map(|(pid, when)| Word::Started(*pid, when.clone()));
        let words = mark.chain(folders).chain(children);
        words.map(|word| word.line()).collect()
    }
}

fn note(word: Word) {
    let mut state = state();
    let line = word.line();
    word.learned_by(&mut state.known);
    state.has_started |= !state.known.children.is_empty();
    if !state.is_on {
        return;
    }
    let hears = |pipe: &mut ChildStdin| pipe.write_all(line.as_bytes()).is_ok();
    if state.pipe.as_mut().is_some_and(hears) || state.known.children.is_empty() {
        return;
    }
    // The first child, or the guard was ended. Without one, what is left after a `kill -9` stays, and
    // nothing else changes.
    let known = state.known.lines();
    state.pipe = start().and_then(|mut pipe| {
        let told = pipe.write_all(known.as_bytes());
        told.is_ok().then_some(pipe)
    });
}

pub(super) fn started(child: i32) {
    note(Word::Started(child, begun(child)));
}

pub(super) fn ended(child: i32) {
    note(Word::Ended(child));
}

/// A project that Varuna works in. A server that has left its command is ended when it works there too.
pub(crate) fn work_in(folder: &Path) {
    note(Word::Folder(folder.to_owned()));
}

/// Ends what is left running, except what the user may be using. For the end: also what still belongs to a
/// command. Takes a moment.
pub(crate) fn clear() -> Left {
    let (has_started, known) = {
        let state = state();
        (state.has_started, state.known.clone())
    };
    match has_started {
        true => leftover::end(&known),
        false => Left::default(),
    }
}

fn start() -> Option<ChildStdin> {
    // Linux finds it also when an update has put another file in its place.
    let program = match cfg!(target_os = "linux") {
        true => PathBuf::from("/proc/self/exe"),
        false => std::env::current_exe().ok()?,
    };
    let mut command = Command::new(program);
    command
        // For the list of processes.
        .arg0("varuna")
        .arg(ARGUMENT)
        .env_clear()
        .env("PATH", PATH)
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // What ends everything in the terminal must not end it.
    own_session(&mut command);
    command.spawn().ok()?.stdin.take()
}

/// Whether this process is the guard of another one. If so, its work is done when this returns.
pub fn was_guard() -> bool {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    if arguments != [ARGUMENT] {
        return false;
    }
    prepare();
    leftover::end(&listen());
    true
}

/// It holds nothing but its pipe, and nothing ends it before the first one has ended.
fn prepare() {
    let files = std::fs::read_dir("/dev/fd").into_iter().flatten().flatten();
    let numbers = files.filter_map(|file| file.file_name().to_str()?.parse().ok());
    let numbers: Vec<i32> = numbers.filter(|number| *number > 2).collect();
    for number in numbers {
        // SAFETY: nothing in this process has a file open that it still uses. The one of the list itself is
        // closed already, which is only an error.
        unsafe { libc::close(number) };
    }
    for signal in [libc::SIGINT, libc::SIGHUP, libc::SIGTERM, libc::SIGQUIT] {
        // SAFETY: no code of ours runs for a signal that is ignored.
        unsafe { libc::signal(signal, libc::SIG_IGN) };
    }
    #[cfg(target_os = "linux")]
    if let Ok(name) = std::ffi::CString::new(NAME) {
        // SAFETY: the name ends with a zero, and is copied.
        unsafe { libc::prctl(libc::PR_SET_NAME, name.as_ptr()) };
    }
}

/// Reads until the first one is gone, and gives what it has said.
fn listen() -> Known {
    // SAFETY: always succeeds, and changes nothing.
    let parent = || unsafe { libc::getppid() };
    let first = parent();
    let mut known = Known::default();
    let mut held: Vec<u8> = Vec::new();
    loop {
        let mut pipe = libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one entry, as is said.
        let ready = unsafe { libc::poll(&raw mut pipe, 1, LOOK) };
        let is_interrupted = || std::io::Error::last_os_error().kind() == ErrorKind::Interrupted;
        if ready == 0 && parent() == first || ready < 0 && is_interrupted() {
            continue;
        }
        let mut chunk = [0_u8; 4096];
        let read = match ready {
            // SAFETY: the buffer is as long as is said.
            1.. => unsafe { libc::read(0, chunk.as_mut_ptr().cast(), chunk.len()) },
            _ => 0,
        };
        let Some(read) = usize::try_from(read).ok().filter(|read| *read > 0) else {
            return known;
        };
        held.extend_from_slice(&chunk[..read]);
        while let Some(end) = held.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = held.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line[..end]);
            Word::of(&line)
                .into_iter()
                .for_each(|word| word.learned_by(&mut known));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_guard_learns_all_that_the_one_before_knew() {
        let mut known = Known::default();
        let words = [
            Word::Mark("abc".into()),
            Word::Folder("/work/my project".into()),
            Word::Started(20, "4711".into()),
            Word::Started(30, "Tue Dec 29 01:02:03 2026".into()),
            // It ended before anybody could look.
            Word::Started(40, String::new()),
            Word::Ended(20),
        ];
        for word in words {
            word.learned_by(&mut known);
        }
        assert_eq!(known.children.keys().collect::<Vec<_>>(), [&30, &40]);
        let mut next = Known::default();
        for line in known.lines().lines() {
            Word::of(line).unwrap().learned_by(&mut next);
        }
        assert_eq!(next, known);
        assert_eq!(Word::of("started x 1"), None);
        assert_eq!(Word::of("started 1"), None, "nobody knows which one");
        assert_eq!(Word::of("other 1"), None);
    }
}
