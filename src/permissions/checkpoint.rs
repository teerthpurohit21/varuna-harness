//! Undo. Snapshots the workspace into a shadow git repo under `.varuna/`, never the user's own refs or index.

use crate::Result;
use crate::workspace::Workspace;

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Checkpoint {
    /// Shadow commit id.
    pub id: String,
    pub label: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// Verification state when taken: "passed", "failed" or "unknown". Only "passed" is healthy.
    pub health: String,
}

/// Cheap when nothing changed: returns the latest checkpoint instead of a new one.
pub async fn create(_workspace: &Workspace, _label: &str, _health: &str) -> Result<Checkpoint> {
    todo!("group D")
}

/// Newest first.
pub async fn list(_workspace: &Workspace) -> Result<Vec<Checkpoint>> {
    todo!("group D")
}

/// Restore files to that state (including deleting files made since), then read back and verify.
/// Takes a checkpoint of the current state first, so undo can be undone. Returns changed paths.
pub async fn restore(_workspace: &Workspace, _id: &str) -> Result<Vec<std::path::PathBuf>> {
    todo!("group D")
}
