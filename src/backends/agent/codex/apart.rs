//! What codex's sandbox leaves lying about on Linux, and where it may do so. Elsewhere it works differently.

use std::path::{Path, PathBuf};

use tokio::process::Command;

use crate::process::{Placeholders, clear_unowned};
use crate::protocol::Delegation;

/// Before each command the sandbox makes an empty folder for each of these where the command may write, so
/// that the command cannot make one, and afterwards it takes them away. Killed in between it does not:
/// https://github.com/openai/codex/issues/31599
const PLACEHOLDERS: [&str; 4] = [".git", ".agents", ".aws", ".codex"];

/// Gives codex a temporary folder apart from everybody else's, and notes what its sandbox may leave in the
/// project.
#[cfg(target_os = "linux")]
pub(in super::super) fn set_apart(
    command: &mut Command,
    task: &Delegation,
) -> std::io::Result<Placeholders> {
    command.env("TMPDIR", own_temp()?);
    let mut left = Placeholders::noted_in(&notes());
    watch(&mut left, std::slice::from_ref(&task.workdir));
    Ok(left)
}

#[cfg(not(target_os = "linux"))]
pub(in super::super) fn set_apart(
    _: &mut Command,
    _: &Delegation,
) -> std::io::Result<Placeholders> {
    Ok(Placeholders::default())
}

/// What codex left in a project because Varuna was killed in the middle of its work.
pub(in super::super) fn clear_leftovers() {
    if cfg!(target_os = "linux") {
        clear_unowned(&notes());
    }
}

/// To be called before codex may write in these, so that what is there already is known.
pub(super) fn watch(left: &mut Placeholders, folders: &[PathBuf]) {
    if cfg!(target_os = "linux") {
        for folder in folders {
            left.watch(folder, &PLACEHOLDERS);
        }
    }
}

/// Whether codex's sandbox keeps this one in its place while the folder around it is open for writing.
/// Measured with 0.179.0 on Linux: only what is there already.
pub(super) fn is_kept(path: &Path, open: &Path) -> bool {
    let name = path.file_name().and_then(|name| name.to_str());
    cfg!(target_os = "linux")
        && path.parent() == Some(open)
        && name.is_some_and(|name| PLACEHOLDERS.contains(&name))
        && path.exists()
}

/// Where codex cannot write.
fn notes() -> PathBuf {
    let dir = match cfg!(test) {
        true => std::env::temp_dir().join("varuna-tests"),
        false => crate::config::user_data_dir(),
    };
    dir.join("placeholders")
}

/// The user's own, as the system gives it.
#[cfg(not(target_os = "linux"))]
pub(super) fn own_temp() -> std::io::Result<PathBuf> {
    Ok(std::env::temp_dir())
}

/// One for all that codex does for this user. It keeps count there of the sandboxes that share a folder, so
/// with one for each run the first to end would take away what protects the others.
#[cfg(target_os = "linux")]
pub(super) fn own_temp() -> std::io::Result<PathBuf> {
    use std::io::{Error, ErrorKind};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    let user = std::fs::metadata("/proc/self")?.uid();
    let folder = std::env::temp_dir().join(format!("varuna-codex-{user}"));
    match std::fs::DirBuilder::new().mode(0o700).create(&folder) {
        Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    // Anybody can make one with this name, or a link.
    let about = folder.symlink_metadata()?;
    let private = about.permissions().mode() & 0o077 == 0;
    if !(about.is_dir() && about.uid() == user && private) {
        let why = format!("{} is not a private folder of yours", folder.display());
        return Err(Error::new(ErrorKind::PermissionDenied, why));
    }
    Ok(folder)
}
