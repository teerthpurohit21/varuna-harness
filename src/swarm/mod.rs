//! Many agents, one goal: isolated worktrees, verified results, sequential merges.

mod answer;
mod exec;
mod journal;
mod leftover;
mod planner;
mod source;
mod team;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::config::Config;
use crate::protocol::{AgentBackend, DelegateStatus, DelegationResult, Enclosed, LiveSink, Usage};
use crate::session::Origin;
use crate::verify::Evidence;
use crate::workspace::Workspace;
use crate::{Error, Result, backends};

pub(crate) use source::can_copy;
pub use team::{Audience, Job, TeamReport, names, team};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    /// Short and branch-safe.
    pub id: String,
    pub objective: String,
    /// "claude", "codex" or "agy", or one with a model: "claude:haiku". Unset: spread across
    /// the installed ones.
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
    /// Its answer is wanted, not a change.
    #[serde(default)]
    pub read_only: bool,
    /// What the agent should know besides its task.
    #[serde(default)]
    pub context: Option<String>,
    /// What the user attached to it.
    #[serde(skip)]
    pub enclosed: Vec<Enclosed>,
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
    /// Not started, or waiting for another attempt.
    Pending,
    /// Its agent, checks, review or merge had begun.
    Running,
    /// Verified and merged into the integration branch.
    Merged,
    /// Finished without changing anything.
    NoChange,
    AgentFailed,
    /// Its checks failed, or it changed a file that a rule forbids.
    VerifyFailed,
    /// The reviewing agent turned it down.
    Rejected,
    /// The review gave no verdict, which is neither a yes nor a no.
    NotReviewed,
    Conflict,
    /// A task it needs did not merge.
    Blocked,
    Cancelled,
}

impl TaskState {
    /// For the user.
    pub fn told(self) -> &'static str {
        match self {
            Self::Pending => "waiting",
            Self::Running => "working",
            Self::Merged => "merged",
            Self::NoChange => "nothing changed",
            Self::AgentFailed => "failed",
            Self::VerifyFailed => "checks failed",
            Self::Rejected => "turned down",
            Self::NotReviewed => "not reviewed",
            Self::Conflict => "does not fit",
            Self::Blocked => "not started",
            Self::Cancelled => "stopped",
        }
    }

    /// The same for the state in a `LiveEvent::Task`, which can also be a sentence already.
    pub fn told_of(state: &str) -> &str {
        let ends = [
            Self::Merged,
            Self::NoChange,
            Self::AgentFailed,
            Self::VerifyFailed,
            Self::Rejected,
            Self::NotReviewed,
            Self::Conflict,
            Self::Blocked,
            Self::Cancelled,
        ];
        let named = ends.into_iter().find(|end| format!("{end:?}") == state);
        named.map_or(state, |end| end.told())
    }
}

/// One run of a vendor agent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRun {
    pub agent: String,
    /// `None` when Varuna stopped before the run ended.
    pub status: Option<DelegateStatus>,
    pub usage: Option<Usage>,
    pub session_ref: Option<String>,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskReport {
    pub id: String,
    pub agent: String,
    pub state: TaskState,
    /// Kept whenever the work did not merge, so nothing is lost.
    pub branch: Option<String>,
    pub worktree: Option<PathBuf>,
    /// Of the latest attempt.
    pub result: Option<DelegationResult>,
    /// Oldest first.
    pub attempts: Vec<AgentRun>,
    pub reviews: Vec<AgentRun>,
    pub evidence: Vec<Evidence>,
    /// Changed in the user's own checkout while this task ran, by it or by anyone else.
    pub outside: Vec<String>,
    /// Made by the agent, but git does not record it. The worktree of a merged task is kept for these.
    #[serde(default)]
    pub unrecorded: Vec<String>,
    pub note: String,
}

impl TaskReport {
    /// What every attempt and review reported together, and whether all of them reported.
    pub fn tokens(&self) -> (u64, bool) {
        let runs = self.attempts.iter().chain(&self.reviews);
        runs.fold((0, true), |(sum, all), run| match run.usage {
            Some(u) => {
                let cached = u.cache_read_tokens + u.cache_write_tokens;
                (sum + u.input_tokens + u.output_tokens + cached, all)
            }
            None => (sum, false),
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SwarmReport {
    /// Names the swarm for `--resume`.
    pub id: String,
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
        // The shell would call an empty command a success.
        if task.verify.as_ref().is_some_and(|v| v.trim().is_empty()) {
            return refuse(format!(
                "task '{id}' has an empty `verify`; leave it out to use the project's own checks"
            ));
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
    config: &Config,
    live: LiveSink,
    cancel: CancellationToken,
) -> Result<Plan> {
    let backend = backends::agent(agent).ok_or_else(|| {
        Error::Config(format!("unknown agent '{agent}'; use claude, codex or agy"))
    })?;
    planner::plan(goal, backend.as_ref(), workspace, config, live, cancel).await
}

/// Run every task in its own worktree and merge verified work into a new `varuna/swarm-*` branch.
///
/// The caller must have checked project trust for the workspace, and says whom the agents ask.
pub async fn run(
    plan: Plan,
    workspace: &Workspace,
    config: &Config,
    agents: Vec<Arc<dyn AgentBackend>>,
    live: LiveSink,
    cancel: CancellationToken,
) -> Result<SwarmReport> {
    let ladder = exec::project_ladder(config.verify.clone());
    exec::run(plan, workspace, config, agents, ladder, live, cancel).await
}

/// A swarm that did not finish. Holds its lock, so no other process can resume it meanwhile.
#[derive(Debug)]
pub struct Interrupted(journal::Journal, Origin);

impl Interrupted {
    pub fn id(&self) -> String {
        self.0.state().id
    }

    /// Whose it is. Of another one than the user's, show `orders` before resuming.
    pub fn origin(&self) -> &Origin {
        &self.1
    }

    /// What the agents of the tasks that are left are told, by the id of the task.
    pub fn orders(&self) -> Vec<(String, String)> {
        let tasks = self.0.state().tasks.into_iter();
        let left = tasks.filter(|record| !record.finished());
        left.map(|record| {
            let task = record.task;
            let more = task.context.into_iter().chain(record.feedback);
            let all: Vec<String> = std::iter::once(task.objective).chain(more).collect();
            (task.id, all.join("\n\n"))
        })
        .collect()
    }

    /// One line per task: what `resume` will do with it. Show it before resuming.
    pub fn describe(&self) -> Vec<String> {
        self.0
            .state()
            .tasks
            .iter()
            .map(journal::Record::next)
            .collect()
    }
}

/// Open a saved swarm by id, or with "latest" the newest one that still has work to do.
pub fn interrupted(id: &str, workspace: &Workspace) -> Result<Interrupted> {
    journal::Journal::open(workspace, id).map(|(journal, origin)| Interrupted(journal, origin))
}

/// Carry on where the swarm stopped. Merged tasks are kept as they are; the others continue
/// in their worktree and vendor session.
///
/// The caller must have checked project trust for the workspace, and says whom the agents ask.
pub async fn resume(
    swarm: Interrupted,
    workspace: &Workspace,
    config: &Config,
    agents: Vec<Arc<dyn AgentBackend>>,
    live: LiveSink,
    cancel: CancellationToken,
) -> Result<SwarmReport> {
    let ladder = exec::project_ladder(config.verify.clone());
    exec::resume(swarm.0, workspace, config, agents, ladder, live, cancel).await
}
