//! Many agents, one goal: isolated worktrees, verified results, sequential merges.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::Result;
use crate::config::Config;
use crate::protocol::{DelegationResult, LiveSink};
use crate::verify::Evidence;
use crate::workspace::Workspace;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    /// Short and branch-safe.
    pub id: String,
    pub objective: String,
    /// "claude", "codex" or "agy". Unset: spread across the installed ones.
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub scope: Vec<String>,
    /// Task ids that must be merged first.
    #[serde(default)]
    pub needs: Vec<String>,
    /// Shell command that proves the task is done. Falls back to the project ladder.
    #[serde(default)]
    pub verify: Option<String>,
}

/// `[[task]]` tables in a TOML file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    #[serde(default, rename = "task")]
    pub tasks: Vec<Task>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    /// Verified and merged into the integration branch.
    Merged,
    /// Finished without changing anything.
    NoChange,
    AgentFailed,
    VerifyFailed,
    Conflict,
    /// A task it needs did not merge.
    Blocked,
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskReport {
    pub id: String,
    pub agent: String,
    pub state: TaskState,
    /// Kept whenever the work did not merge, so nothing is lost.
    pub branch: Option<String>,
    pub worktree: Option<PathBuf>,
    pub result: Option<DelegationResult>,
    pub evidence: Vec<Evidence>,
    pub note: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SwarmReport {
    /// Holds the merged work. The user's own branch is never touched.
    pub integration_branch: String,
    pub tasks: Vec<TaskReport>,
}

/// Unknown or cyclic `needs`, duplicate ids and unsafe ids are refused before anything starts.
pub fn validate(_plan: &Plan) -> Result<()> {
    todo!("group F")
}

/// Ask one agent, read-only, to split a goal into independent tasks.
pub async fn plan(
    _goal: &str,
    _agent: &str,
    _workspace: &Workspace,
    _live: LiveSink,
    _cancel: CancellationToken,
) -> Result<Plan> {
    todo!("group F")
}

pub async fn run(
    _plan: Plan,
    _workspace: &Workspace,
    _config: &Config,
    _live: LiveSink,
    _cancel: CancellationToken,
) -> Result<SwarmReport> {
    todo!("group F")
}
