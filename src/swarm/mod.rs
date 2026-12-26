//! Many agents, one goal: isolated worktrees, verified results, sequential merges.

mod exec;
mod planner;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::config::Config;
use crate::protocol::{DelegationResult, LiveSink};
use crate::verify::Evidence;
use crate::workspace::Workspace;
use crate::{Error, Result, backends};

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
pub fn validate(plan: &Plan) -> Result<()> {
    let refuse = |why: String| Err(Error::Config(format!("swarm plan: {why}")));
    if plan.tasks.is_empty() {
        return refuse("add at least one [[task]]".into());
    }
    let mut needs = BTreeMap::new();
    for task in &plan.tasks {
        let id = task.id.as_str();
        let safe = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
        if id.is_empty() || id.len() > 40 || !id.chars().all(safe) {
            return refuse(format!(
                "task id '{id}' must be 1-40 characters of a-z, 0-9 or '-'"
            ));
        }
        if task.objective.trim().is_empty() {
            return refuse(format!("task '{id}' needs an objective"));
        }
        if needs.insert(id, &task.needs).is_some() {
            return refuse(format!("task id '{id}' is used twice"));
        }
    }
    for (id, wanted) in &needs {
        if let Some(missing) = wanted.iter().find(|n| !needs.contains_key(n.as_str())) {
            return refuse(format!("task '{id}' needs unknown task '{missing}'"));
        }
    }
    let mut ordered = BTreeSet::new();
    while ordered.len() < needs.len() {
        let before = ordered.len();
        for (id, wanted) in &needs {
            if wanted.iter().all(|n| ordered.contains(n.as_str())) {
                ordered.insert(*id);
            }
        }
        if ordered.len() == before {
            let stuck: Vec<_> = needs
                .keys()
                .filter(|id| !ordered.contains(*id))
                .copied()
                .collect();
            return refuse(format!("`needs` forms a cycle among: {}", stuck.join(", ")));
        }
    }
    Ok(())
}

/// Ask one agent, read-only, to split a goal into independent tasks.
///
/// The caller must have checked project trust, and must show the returned plan to the user
/// before running it: every `verify` is a shell command written by a model.
pub async fn plan(
    goal: &str,
    agent: &str,
    workspace: &Workspace,
    live: LiveSink,
    cancel: CancellationToken,
) -> Result<Plan> {
    let backend = backends::agent(agent).ok_or_else(|| {
        Error::Config(format!("unknown agent '{agent}'; use claude, codex or agy"))
    })?;
    planner::plan(goal, backend.as_ref(), workspace, live, cancel).await
}

/// Run every task in its own worktree and merge verified work into a new `varuna/swarm-*` branch.
///
/// The caller must have checked project trust for the workspace.
pub async fn run(
    plan: Plan,
    workspace: &Workspace,
    config: &Config,
    live: LiveSink,
    cancel: CancellationToken,
) -> Result<SwarmReport> {
    let ladder = exec::project_ladder(config.verify.clone());
    exec::run(
        plan,
        workspace,
        config,
        backends::agents(),
        ladder,
        live,
        cancel,
    )
    .await
}
