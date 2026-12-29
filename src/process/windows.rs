//! Windows: an invisible console, and job objects. Closing a job ends every process in it.

use std::ffi::OsStr;
use std::io::{Error, ErrorKind, Result};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, OnceLock, Weak};

use tokio::process::{Child, Command};

use super::Left;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, GetCurrentProcess, OpenProcess, PROCESS_QUERY_INFORMATION,
};

/// What a program's file may end with, in the order they are tried.
const ENDINGS: [&str; 3] = ["exe", "cmd", "bat"];
const NO_GIT_BASH: &str =
    "Varuna runs commands in the bash of Git for Windows. Install it from https://git-scm.com";

/// Windows itself only finds `name.exe`. npm installs `name.cmd`.
pub(crate) fn program(name: impl AsRef<OsStr>) -> Command {
    let name = name.as_ref();
    let Some(found) = find(Path::new(name)) else {
        return Command::new(name);
    };
    match started_by(&found) {
        // Without `cmd.exe` in between, which changes some arguments and refuses others.
        Some(target) if target.extension().is_some_and(|e| e == "exe") => Command::new(target),
        Some(script) => {
            let beside = found.with_file_name("node.exe");
            let node = if beside.is_file() {
                beside
            } else {
                "node".into()
            };
            let mut command = Command::new(node);
            command.arg(script);
            command
        }
        None => Command::new(found),
    }
}

/// Looked up on every call so a program installed mid-session is found.
pub(crate) fn find(program: &Path) -> Option<PathBuf> {
    let file = |path: PathBuf| {
        let named = ENDINGS.iter().any(|end| {
            path.extension()
                .is_some_and(|have| have.eq_ignore_ascii_case(end))
        });
        if named {
            return Some(path).filter(|path| path.is_file());
        }
        ENDINGS
            .iter()
            .map(|end| {
                let mut path = path.clone().into_os_string();
                path.push(format!(".{end}"));
                PathBuf::from(path)
            })
            .find(|path| path.is_file())
    };
    if program.components().count() > 1 {
        return file(program.to_path_buf());
    }
    std::env::split_paths(&std::env::var_os("PATH")?).find_map(|dir| file(dir.join(program)))
}

/// The program or script behind a `.cmd` file made by npm. It names it before its last `%*`:
/// `"%_prog%"  "%dp0%\node_modules\a\cli.js" %*`.
fn started_by(file: &Path) -> Option<PathBuf> {
    if !file.extension()?.eq_ignore_ascii_case("cmd") {
        return None;
    }
    let text = std::fs::read_to_string(file).ok()?;
    let line = text
        .lines()
        .rev()
        .find(|line| line.trim_end().ends_with("%*"))?;
    let quoted = line.rsplit('"').nth(1)?;
    let target = file.parent()?.join(quoted.strip_prefix(r"%dp0%\")?);
    let known = ["exe", "js", "mjs", "cjs"].map(OsStr::new);
    (known.contains(&target.extension()?) && target.is_file()).then_some(target)
}

/// `shell -c script`, in Git for Windows. The `bash` that Windows finds by itself is the one of WSL,
/// which is another computer as far as files are concerned.
pub(crate) fn shell(shell: &str, script: &str) -> Result<Command> {
    let shell = Path::new(shell).file_name().unwrap_or_default();
    let missing = || Error::new(ErrorKind::NotFound, NO_GIT_BASH);
    let file = git_for_windows().ok_or_else(missing)?.join(shell);
    let mut command = Command::new(file.with_extension("exe"));
    command.arg("-c").raw_arg(quoted(script));
    Ok(command)
}

/// The folder with `bash.exe`. git is asked, because it may be installed anywhere.
fn git_for_windows() -> Option<&'static Path> {
    static FOLDER: OnceLock<PathBuf> = OnceLock::new();
    if FOLDER.get().is_none() {
        let said = std::process::Command::new(find(Path::new("git"))?)
            .arg("--exec-path")
            .stdin(Stdio::null())
            .output()
            .ok()?;
        // Such as `C:/Program Files/Git/mingw64/libexec/git-core`.
        let inside = PathBuf::from(String::from_utf8(said.stdout).ok()?.trim());
        let folder = inside
            .ancestors()
            .map(|dir| dir.join("bin"))
            .find(|bin| bin.join("bash.exe").is_file())?;
        let _ = FOLDER.set(folder);
    }
    FOLDER.get().map(PathBuf::as_path)
}

/// Git's shell does not read its arguments as other Windows programs do: between quotes, a backslash
/// always stands for the character after it.
fn quoted(script: &str) -> String {
    format!("\"{}\"", script.replace('\\', r"\\").replace('"', "\\\""))
}

/// Windows has no signals.
pub(crate) fn signal(_: ExitStatus) -> Option<i32> {
    None
}

/// The job knows what belongs to it.
pub(super) fn mark(_: &mut Command) {}

pub(super) fn own_session(command: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    // No window opens, and Ctrl-C in the user's console reaches only Varuna.
    command.creation_flags(CREATE_NO_WINDOW);
}

#[derive(Debug)]
struct Job(OwnedHandle);

impl Job {
    fn new() -> Result<Self> {
        // SAFETY: null stands for the default rights and no name. The handle is owned once it is valid.
        let job = unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return Err(Error::last_os_error());
            }
            Self(OwnedHandle::from_raw_handle(handle))
        };
        // Never allow a breakaway here: the programs of Git's shell use it when they can.
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the struct belongs to the class that is named, and its size goes along.
        let done = unsafe {
            SetInformationJobObject(
                job.0.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
        };
        if done == 0 {
            return Err(Error::last_os_error());
        }
        Ok(job)
    }

    /// Everything the process starts from now on is in the job too.
    fn add(&self, process: RawHandle) -> Result<()> {
        // SAFETY: both handles are open for the whole call.
        if unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), process) } == 0 {
            return Err(Error::last_os_error());
        }
        Ok(())
    }

    fn has(&self, pid: u32) -> bool {
        // SAFETY: it returns null or a handle that is ours to close.
        let process = unsafe {
            let handle = OpenProcess(PROCESS_QUERY_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            OwnedHandle::from_raw_handle(handle)
        };
        let mut is_in = 0;
        // SAFETY: both handles are open for the whole call, and `is_in` outlives it.
        let asked = unsafe {
            IsProcessInJob(
                process.as_raw_handle(),
                self.0.as_raw_handle(),
                &raw mut is_in,
            )
        };
        asked != 0 && is_in != 0
    }
}

/// A child started after `detach`. Dropping it kills everything the child left running.
// shortcut: what a child starts before `of` returns is missed until Varuna ends (`guard`); start
// children suspended if that ever happens in practice.
pub(crate) struct Group {
    job: Option<Arc<Job>>,
    child: Option<u32>,
}

impl Group {
    pub(crate) fn of(child: &Child) -> Self {
        let job = child.raw_handle().and_then(|process| {
            let job = Job::new().ok()?;
            job.add(process).ok()?;
            Some(Arc::new(job))
        });
        let child = child.id();
        Self { job, child }
    }

    pub(super) fn kin(&self) -> Option<Kin> {
        let job = self.job.as_ref().map_or_else(Weak::new, Arc::downgrade);
        self.child.map(|child| Kin { child, job })
    }

    /// The job knows them all.
    pub(super) fn look(&mut self) {}

    pub(crate) fn kill(&self) {
        if let Some(job) = &self.job {
            // SAFETY: the handle is open. An empty job is no error.
            unsafe { TerminateJobObject(job.0.as_raw_handle(), 1) };
        }
    }

    /// The child has ended, and what it left behind goes too.
    pub(super) fn finish(self) {
        self.kill();
    }

    /// At once: a program without a window cannot be asked to end.
    // shortcut: a window that the child has opened ends too, a job makes no difference between them; list what
    // is in the job first if that ever closes a browser.
    pub(super) async fn stop(self, child: &mut Child, _: bool) {
        self.kill();
        let _ = child.kill().await;
    }
}

/// How a child and what it started are recognised. It keeps nothing alive.
#[derive(Debug, Clone)]
pub(super) struct Kin {
    child: u32,
    job: Weak<Job>,
}

impl Kin {
    #[cfg(test)]
    pub(super) fn of(child: u32) -> Self {
        let job = Weak::new();
        Self { child, job }
    }

    pub(super) fn has(&self, pid: u32) -> bool {
        pid == self.child || self.job.upgrade().is_some_and(|job| job.has(pid))
    }
}

/// Put Varuna into a job as well. The system closes it when Varuna ends, even when it is killed, and
/// everything it started ends with it.
pub(crate) fn guard() {
    // SAFETY: this only returns a constant that stands for this process.
    let own = unsafe { GetCurrentProcess() };
    // Without it Varuna still works, and stops its children one by one.
    if let Ok(job) = Job::new()
        && job.add(own).is_ok()
    {
        std::mem::forget(job);
    }
}

/// `guard` does it when the process ends.
pub(crate) fn kill_all() {}

/// The same.
pub(crate) fn clear() -> Left {
    Left::default()
}

/// A job knows its programs wherever they work.
pub(crate) fn work_in(_: &Path) {}

/// The system does here what needs a second process elsewhere.
pub fn was_guard() -> bool {
    false
}

/// Nothing outlives a Varuna on Windows, see `guard`.
pub(crate) fn at_work_in(_: &Path) -> Option<u32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn said(mut command: Command) -> String {
        let out = command.output().await.unwrap();
        String::from_utf8_lossy(&out.stdout).trim_end().to_owned()
    }

    #[tokio::test]
    async fn the_shell_gets_the_script_as_it_was_written() {
        let script = r#"printf '%s\n' "a\\b" 'c\d' "e\"f" '*' '{1,2}' "é ü" "$((1+1))"
echo "C:\Users\x" @y"#;
        let command = shell("bash", script).unwrap();
        assert_eq!(
            said(command).await.replace('\r', ""),
            "a\\b\nc\\d\ne\"f\n*\n{1,2}\né ü\n2\nC:\\Users\\x @y"
        );
    }

    #[tokio::test]
    async fn the_shell_is_not_the_one_of_wsl() {
        let system = said(shell("sh", "uname -o").unwrap()).await;
        assert_eq!(system, "Msys");
    }

    #[test]
    fn a_program_installed_by_npm_is_started_without_cmd() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join(r"node_modules\a\cli.js");
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::write(&script, "").unwrap();
        let file = dir.path().join("a.cmd");
        let text = "@ECHO off\r\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \"%dp0%\\node_modules\\a\\cli.js\" %*\r\n";
        std::fs::write(&file, text).unwrap();
        assert_eq!(find(&dir.path().join("a")).as_ref(), Some(&file));
        let command = program(dir.path().join("a"));
        let command = command.as_std();
        assert_eq!(command.get_program(), "node");
        assert_eq!(command.get_args().collect::<Vec<_>>(), [script.as_os_str()]);
    }

    #[test]
    fn another_cmd_file_is_started_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("b.cmd");
        std::fs::write(&file, "@\"%~dp0\\other.exe\" %*\r\n").unwrap();
        let command = program(dir.path().join("b"));
        assert_eq!(command.as_std().get_program(), file.as_os_str());
    }

    #[tokio::test]
    async fn killing_a_group_ends_what_the_child_started() {
        // `cmd` starts `ping`, which holds the pipe open for as long as it lives.
        let mut command = Command::new("cmd");
        command
            .args(["/c", "ping -n 60 127.0.0.1"])
            .stdout(Stdio::piped());
        own_session(command.as_std_mut());
        let mut child = command.spawn().unwrap();
        let group = Group::of(&child);
        let mut out = child.stdout.take().unwrap();
        // Its first words say that it runs.
        tokio::io::AsyncReadExt::read_u8(&mut out).await.unwrap();
        group.kill();
        let mut rest = Vec::new();
        let read = tokio::io::AsyncReadExt::read_to_end(&mut out, &mut rest);
        tokio::time::timeout(std::time::Duration::from_secs(5), read)
            .await
            .expect("ping is still there")
            .unwrap();
    }
    #[tokio::test]
    async fn a_program_belongs_to_the_job_that_it_was_started_in() {
        let start = || {
            let mut command = Command::new("ping");
            command
                .args(["-n", "60", "127.0.0.1"])
                .stdout(Stdio::null());
            own_session(command.as_std_mut());
            command.kill_on_drop(true).spawn().unwrap()
        };
        let (one, two) = (start(), start());
        let (group, _other) = (Group::of(&one), Group::of(&two));
        // Without the number of the child itself, only the job can tell.
        let kin = Kin {
            child: 0,
            ..group.kin().unwrap()
        };
        assert!(kin.has(one.id().unwrap()));
        assert!(!kin.has(two.id().unwrap()));
        assert!(!kin.has(std::process::id()));
        drop(group);
        assert!(!kin.has(one.id().unwrap()), "it keeps nothing alive");
    }
}
