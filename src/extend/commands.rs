//! Markdown slash commands from `.claude/commands/` and the user's config dir.

use crate::workspace::Workspace;

/// Expand `/name args` into a prompt (`$ARGUMENTS`, `$1`...). `None` when no such command exists.
pub fn expand(_workspace: &Workspace, _name: &str, _args: &str, _trusted: bool) -> Option<String> {
    todo!("group G")
}

/// `(name, description)`, sorted.
pub fn list(_workspace: &Workspace, _trusted: bool) -> Vec<(String, String)> {
    todo!("group G")
}
