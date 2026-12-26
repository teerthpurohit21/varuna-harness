//! The phase gate's durable half: an approved plan on disk.

use crate::Result;
use crate::workspace::Workspace;

const FILE: &str = "plan.md";

pub fn approved(workspace: &Workspace) -> bool {
    workspace.state_dir().join(FILE).is_file()
}

/// Only a user action calls this. No tool can: writes under `.varuna/` are always denied.
pub fn approve(workspace: &Workspace, text: &str) -> Result<()> {
    let dir = workspace.state_dir();
    std::fs::create_dir_all(&dir)?;
    let stamp = chrono::Utc::now().to_rfc3339();
    std::fs::write(
        dir.join(FILE),
        format!("<!-- approved {stamp} -->\n{text}\n"),
    )?;
    Ok(())
}

pub fn clear(workspace: &Workspace) -> Result<()> {
    match std::fs::remove_file(workspace.state_dir().join(FILE)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}
