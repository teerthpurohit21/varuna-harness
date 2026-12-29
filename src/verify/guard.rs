//! Keeps a check that runs on a copy away from the project, by the operating system: whatever a
//! script does, it cannot write there, and cannot take present files for earlier ones.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use tokio::process::Command;

/// What a check on a copy may do. All paths are real ones.
#[derive(Debug, Clone)]
pub(super) struct Rules {
    /// Nothing is written here, and nothing read unless `shows_project`.
    pub project: PathBuf,
    pub shows_project: bool,
    /// Nothing is written here either.
    pub closed: Vec<PathBuf>,
    /// May be read although they are in the project.
    pub readable: Vec<PathBuf>,
    /// The copy, and what else belongs to it.
    pub own: Vec<PathBuf>,
}

/// Folders of tools, from the home folder, that they fill for all projects.
const TOOLS: [&str; 17] = [
    ".bun",
    ".cargo",
    ".deno",
    ".gradle",
    ".ivy2",
    ".local/share/pnpm",
    ".local/share/uv",
    ".m2",
    ".npm",
    ".nuget",
    ".pnpm-store",
    ".rustup",
    ".sbt",
    ".yarn",
    "Library/Caches",
    "Library/pnpm",
    "go/pkg",
];
/// Variables that name such a folder.
const TOOL_SETTINGS: [&str; 7] = [
    "CARGO_HOME",
    "GOCACHE",
    "GOMODCACHE",
    "GRADLE_USER_HOME",
    "TMPDIR",
    "XDG_CACHE_HOME",
    "XDG_RUNTIME_DIR",
];
#[cfg(unix)]
const SHARED: [&str; 4] = ["/dev", "/proc", "/tmp", "/var/tmp"];
#[cfg(not(unix))]
const SHARED: [&str; 0] = [];

impl Rules {
    /// What may be written: the copy, temporary files and what tools keep for all projects.
    fn writable(&self) -> Vec<PathBuf> {
        let home = dirs::home_dir().into_iter();
        let tools = home.flat_map(|home| TOOLS.map(|tool| home.join(tool)));
        let set = TOOL_SETTINGS.iter().filter_map(std::env::var_os);
        let others = SHARED
            .iter()
            .map(PathBuf::from)
            .chain(tools)
            .chain(dirs::cache_dir());
        let others = others
            .chain(set.map(PathBuf::from))
            .chain([std::env::temp_dir()]);
        // Those that are not there are not needed.
        let real = others.filter_map(|path| path.canonicalize().ok());
        let mut found: Vec<PathBuf> = real.filter(|path| path.parent().is_some()).collect();
        found.extend(self.own.iter().cloned());
        found.sort();
        found.dedup();
        found
    }

    /// What nothing is written to although it is in a folder that may be written.
    fn never_written(&self) -> Vec<&Path> {
        let closed = std::iter::once(&self.project).chain(&self.closed);
        closed.map(PathBuf::as_path).collect()
    }
}

/// Whether this system offers a way to do it.
pub(super) fn is_there() -> bool {
    static IS_THERE: OnceLock<bool> = OnceLock::new();
    *IS_THERE.get_or_init(os::is_there)
}

pub(super) struct Guard(os::Guard);

impl Guard {
    /// `None` when this system offers no way to do it.
    pub fn new(rules: &Rules) -> io::Result<Option<Self>> {
        is_there()
            .then(|| os::Guard::new(rules).map(Self))
            .transpose()
    }

    /// The same command, held to the rules.
    pub fn hold(&self, command: Command) -> Command {
        self.0.hold(command)
    }
}

/// Landlock: a program gives up rights for itself and all that it starts, and never gets them back.
/// It knows only what is allowed, so everything but the project is.
///
/// It has no right for changing the times and the mode of a file, so those can still be changed
/// through a link or a full path. What is in a file cannot.
#[cfg(target_os = "linux")]
mod os {
    use std::ffi::CString;
    use std::fs::File;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::sync::Arc;

    use super::*;

    /// The first version that can forbid to cut a file short.
    const NEEDED: libc::c_long = 3;
    /// Asks for the version instead of making a set of rules.
    const VERSION: u32 = 1;
    const BELOW: i32 = 1;

    // From <linux/landlock.h>.
    const WRITE_FILE: u64 = 1 << 1;
    const READ_FILE: u64 = 1 << 2;
    const READ_DIR: u64 = 1 << 3;
    const TRUNCATE: u64 = 1 << 14;
    /// Everything that makes, moves or removes a name in a folder.
    const NAMES: u64 = 0b11_1111_1111 << 4;
    const READ: u64 = READ_FILE | READ_DIR;
    const WRITE: u64 = WRITE_FILE | NAMES | TRUNCATE;
    /// What a rule about something that is no folder can hold.
    const OF_FILES: u64 = WRITE_FILE | READ_FILE | TRUNCATE;

    #[repr(C)]
    struct Handled {
        files: u64,
    }

    #[repr(C, packed)]
    struct Allowed {
        rights: u64,
        path: i32,
    }

    pub(super) fn is_there() -> bool {
        let none = std::ptr::null::<Handled>();
        // SAFETY: with this flag nothing is read from the pointer.
        let version =
            unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, none, 0usize, VERSION) };
        version >= NEEDED
    }

    pub(super) struct Guard(Arc<OwnedFd>);

    impl Guard {
        pub fn new(rules: &Rules) -> io::Result<Self> {
            let handled = Handled {
                files: READ | WRITE,
            };
            let size = size_of::<Handled>();
            // SAFETY: the pointer is to a live struct of this size, which the kernel only reads.
            let made = unsafe {
                libc::syscall(
                    libc::SYS_landlock_create_ruleset,
                    &raw const handled,
                    size,
                    0u32,
                )
            };
            let made = i32::try_from(made).map_err(io::Error::other)?;
            if made < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: the kernel has just given us this descriptor, and nobody else has it.
            let set = unsafe { OwnedFd::from_raw_fd(made) };
            let hidden: &[&Path] = if rules.shows_project {
                &[]
            } else {
                &[&rules.project]
            };
            allow(&set, Path::new("/"), hidden, READ)?;
            for path in &rules.readable {
                allow(&set, path, &[], READ)?;
            }
            let closed = rules.never_written();
            for path in rules.writable() {
                let is_own = rules.own.contains(&path);
                allow(
                    &set,
                    &path,
                    if is_own { &[] } else { &closed },
                    READ | WRITE,
                )?;
            }
            Ok(Self(Arc::new(set)))
        }

        pub fn hold(&self, mut command: Command) -> Command {
            let set = self.0.clone();
            // SAFETY: both calls are async-signal-safe, take plain integers and concern only the new
            // child. The descriptor is open as long as this closure lives.
            unsafe {
                command.pre_exec(move || {
                    let held = libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0
                        && libc::syscall(libc::SYS_landlock_restrict_self, set.as_raw_fd(), 0u32)
                            == 0;
                    if held {
                        Ok(())
                    } else {
                        Err(io::Error::last_os_error())
                    }
                });
            }
            command
        }
    }

    /// Allows it for `path` and all in it, but not for what is `closed` and the folders above that.
    /// What is made in those later is not allowed either.
    fn allow(set: &OwnedFd, path: &Path, closed: &[&Path], rights: u64) -> io::Result<()> {
        if closed.iter().any(|closed| path.starts_with(closed)) {
            return Ok(());
        }
        if !closed.iter().any(|closed| closed.starts_with(path)) {
            return add(set, path, rights);
        }
        for entry in path.read_dir()? {
            allow(set, &entry?.path(), closed, rights)?;
        }
        Ok(())
    }

    /// Stands for the path without opening what is there: to open a pipe waits for its other end.
    /// `OpenOptions` cannot do it, because with musl it takes `O_PATH` out of `custom_flags`.
    fn name(path: &Path) -> io::Result<File> {
        let path = CString::new(path.as_os_str().as_bytes())?;
        let flags = libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: the path ends with a zero and is only read.
        let opened = unsafe { libc::open(path.as_ptr(), flags) };
        if opened < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the kernel has just given us this descriptor, and nobody else has it.
        Ok(unsafe { File::from_raw_fd(opened) })
    }

    fn add(set: &OwnedFd, path: &Path, rights: u64) -> io::Result<()> {
        // Gone in the meantime, or not for this user: then there is nothing to allow.
        let Ok(opened) = name(path) else {
            return Ok(());
        };
        let found = opened.metadata()?;
        // Where a link leads to has its own rule, if it may have one.
        if found.is_symlink() {
            return Ok(());
        }
        let rights = if found.is_dir() {
            rights
        } else {
            rights & OF_FILES
        };
        let rule = Allowed {
            rights,
            path: opened.as_raw_fd(),
        };
        // SAFETY: the pointer is to a live struct of the kind that `BELOW` stands for, and the kernel
        // only reads it. Both descriptors are open.
        let added = unsafe {
            libc::syscall(
                libc::SYS_landlock_add_rule,
                set.as_raw_fd(),
                BELOW,
                &raw const rule,
                0u32,
            )
        };
        match added {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

/// The sandbox that comes with macOS. The last rule that fits decides.
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod seatbelt {
    use super::*;

    const PROGRAM: &str = "/usr/bin/sandbox-exec";

    /// It cannot be used by what is in a sandbox itself.
    pub(super) fn is_there() -> bool {
        let tried = std::process::Command::new(PROGRAM)
            .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
            .stdin(std::process::Stdio::null())
            .output();
        tried.is_ok_and(|tried| tried.status.success())
    }

    pub(super) struct Guard(String);

    impl Guard {
        pub fn new(rules: &Rules) -> io::Result<Self> {
            Ok(Self(profile(rules)))
        }

        pub fn hold(&self, command: Command) -> Command {
            let command = command.as_std();
            let mut held = Command::new(PROGRAM);
            held.args(["-p", &self.0])
                .arg(command.get_program())
                .args(command.get_args());
            held
        }
    }

    pub(super) fn profile(rules: &Rules) -> String {
        let quoted = |path: &Path| {
            let text = path.display().to_string();
            format!("\"{}\"", text.replace('\\', r"\\").replace('"', "\\\""))
        };
        let mut lines = vec!["(version 1)(allow default)(deny file-write*)".to_owned()];
        let mut say = |what: &str, path: &Path| {
            lines.push(format!("({what} (subpath {}))", quoted(path)));
        };
        for path in rules.writable() {
            say("allow file-write*", &path);
        }
        for path in rules.never_written() {
            say("deny file-write*", path);
        }
        if !rules.shows_project {
            say("deny file-read-data", &rules.project);
        }
        for path in &rules.readable {
            say("allow file-read-data", path);
        }
        for path in &rules.own {
            say("allow file-read-data file-write*", path);
        }
        lines.join("\n")
    }
}
#[cfg(target_os = "macos")]
use seatbelt as os;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod os {
    use super::*;

    pub(super) fn is_there() -> bool {
        false
    }

    pub(super) struct Guard;

    impl Guard {
        pub fn new(_: &Rules) -> io::Result<Self> {
            Ok(Self)
        }

        pub fn hold(&self, command: Command) -> Command {
            command
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_check_reaches_the_copy_and_not_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().canonicalize().unwrap();
        for folder in ["project/lib", "project/a", "copy", "beside", "closed"] {
            std::fs::create_dir_all(top.join(folder)).unwrap();
            std::fs::write(top.join(folder).join("x"), folder).unwrap();
        }
        // Whoever opens it waits for ever: nobody has the other end.
        let pipe = std::process::Command::new("mkfifo")
            .arg(top.join("pipe"))
            .status();
        assert!(pipe.unwrap().success());
        let mut rules = Rules {
            project: top.join("project"),
            shows_project: false,
            closed: vec![top.join("closed")],
            readable: vec![top.join("project/lib")],
            own: vec![top.join("copy")],
        };
        let run = async |rules: &Rules, script: &str| {
            let Some(guard) = Guard::new(rules).unwrap() else {
                // An older kernel, on which nothing runs on a copy.
                return None;
            };
            let command = crate::process::shell("sh", script).unwrap();
            let mut command = guard.hold(command);
            command.current_dir(&top);
            Some(command.output().await.unwrap().status.success())
        };
        for (script, works) in [
            ("cat project/a/x", false),
            ("ls project", false),
            ("cat project/lib/x copy/x beside/x /etc/passwd", true),
            ("echo 1 > project/a/x", false),
            ("echo 1 > project/new", false),
            ("echo 1 > project/lib/x", false),
            ("rm project/a/x", false),
            ("mv project/a project/b", false),
            ("mv copy/x project/a/", false),
            (
                "ln -s ../project/a copy/link && echo 1 > copy/link/x",
                false,
            ),
            (
                "mkdir copy/d && echo 1 > copy/d/x && mv copy/d/x copy/y && rm copy/y",
                true,
            ),
            ("echo 1 > /dev/null; echo 1 > beside/x; cat closed/x", true),
            ("echo 1 > closed/x", false),
        ] {
            let Some(did) = run(&rules, script).await else {
                return;
            };
            assert_eq!(did, works, "{script}");
        }
        rules.shows_project = true;
        assert_eq!(run(&rules, "cat project/a/x").await, Some(true));
        assert_eq!(run(&rules, "echo 1 > project/a/x").await, Some(false));
        assert_eq!(
            std::fs::read_to_string(top.join("project/a/x")).unwrap(),
            "project/a"
        );
    }

    #[test]
    fn on_a_mac_the_copy_is_opened_again_after_the_project_was_closed() {
        let rules = Rules {
            project: "/me/my \"app\"".into(),
            shows_project: false,
            closed: vec!["/me/data".into()],
            readable: vec!["/me/my \"app\"/.venv".into()],
            own: vec!["/me/copy".into()],
        };
        let text = seatbelt::profile(&rules);
        let at = |line: &str| text.find(line).unwrap_or_else(|| panic!("{line}\n{text}"));
        let closed = at("(deny file-write* (subpath \"/me/my \\\"app\\\"\"))");
        assert!(at("(deny file-read-data (subpath \"/me/my \\\"app\\\"\"))") > closed);
        assert!(at("(allow file-read-data (subpath \"/me/my \\\"app\\\"/.venv\"))") > closed);
        assert!(at("(allow file-read-data file-write* (subpath \"/me/copy\"))") > closed);
    }
}
