//! Project trust gates project-supplied executable config. An input-loading guard, not a sandbox.

use crate::Result;
use crate::workspace::Workspace;

/// Saved per canonical directory in the user data dir. Untrusted by default.
pub fn is_trusted(_workspace: &Workspace) -> bool {
    todo!("group D")
}

pub fn set_trusted(_workspace: &Workspace, _trusted: bool) -> Result<()> {
    todo!("group D")
}
