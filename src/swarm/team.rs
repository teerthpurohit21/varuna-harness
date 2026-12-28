//! Several agents on one message of a chat. They work at the same time, each in its own copy of
//! the files as they are now, and what they change lands in the user's files, not on a branch.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;
use tokio_util::sync::CancellationToken;

use super::exec::{assign, check_repo, crew, drive, ignore_state_dir};
use super::journal::{Journal, forget};
use super::leftover::unrecorded;
use super::{Plan, SwarmReport, Task, TaskReport, TaskState, validate};
use crate::Result;
use crate::config::Config;
use crate::process::clip;
use crate::protocol::{AgentBackend, LiveSink};
use crate::vcs::git;
use crate::workspace::{Workspace, slashed};

/// One agent's part.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Job {
    /// `claude`, `codex:<model>` or `provider/model`.
    pub agent: String,
    pub task: String,
    pub read_only: bool,
    /// What the agent should know besides its task.
    #[serde(skip)]
    pub context: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct TeamReport {
    pub swarm: SwarmReport,
    /// Changed in the user's files, relative to the top of the checkout.
    pub landed: Vec<PathBuf>,
    /// Why finished work is still on the integration branch.
    pub kept: Option<String>,
}

impl TeamReport {
    /// Every agent did its part and all that git records of it is in the user's files.
    pub fn complete(&self) -> bool {
        let done = |state| matches!(state, TaskState::Merged | TaskState::NoChange);
        self.kept.is_none() && self.swarm.tasks.iter().all(|t| done(t.state))
    }

    /// What each agent said, what became of its work, and which files it changed.
    pub fn text(&self) -> String {
        let mut out = self.answers();
        if self.kept.is_none() && !self.landed.is_empty() {
            let files: Vec<_> = self
                .landed
                .iter()
                .map(|f| f.display().to_string())
                .collect();
            out.push_str(&format!("\n\nChanged in your files: {}", files.join(", ")));
        }
        out
    }

    /// The same without the files, which are shown to the user in another place.
    pub fn answers(&self) -> String {
        let mut out = String::new();
        for task in &self.swarm.tasks {
            let said = task.result.as_ref().map_or("", |r| r.summary.trim());
            out.push_str(&format!("## {}\n", task.agent));
            match task.state {
                TaskState::Merged | TaskState::NoChange => {
                    out.push_str(said);
                    if let Some(copy) = task
                        .worktree
                        .as_ref()
                        .filter(|_| !task.unrecorded.is_empty())
                    {
                        out.push_str(&format!(
                            "\n\nNOT in your files, because git does not record it: {}. It is in {}",
                            task.unrecorded.join(", "),
                            copy.display()
                        ));
                    }
                }
                _ => {
                    out.push_str(&format!(
                        "NOT DONE ({:?}): {}",
                        task.state,
                        task.note.trim()
                    ));
                    if let Some(branch) = &task.branch {
                        out.push_str(&format!("\nWhat it did is kept on branch {branch}."));
                    }
                }
            }
            out.push_str("\n\n");
        }
        if let Some(why) = &self.kept {
            out.push_str(why);
        }
        out.trim_end().to_owned()
    }
}

/// Run every job at once. The caller must have checked project trust and asked for write access.
pub async fn team(
    jobs: Vec<Job>,
    workspace: &Workspace,
    config: &Config,
    agents: Vec<Arc<dyn AgentBackend>>,
    live: LiveSink,
    cancel: CancellationToken,
) -> Result<TeamReport> {
    let plan = Plan { tasks: tasks(jobs) };
    validate(&plan)?;
    let repo = workspace.root();
    check_repo(repo).await?;
    let records = assign(plan, &agents)?;
    let crew = crew(&records, agents, config)?;
    ignore_state_dir(repo).await?;

    let (base, left_out) = git::snapshot(repo).await?;
    if !left_out.is_empty() {
        let files: Vec<String> = left_out
            .iter()
            .map(|(file, why)| format!("{} ({why})", file.display()))
            .collect();
        live.notice(format!(
            "The agents do not get these files as they are now: {}",
            clip(&files.join(", "), 2 << 10)
        ));
    }
    let journal = Journal::create(workspace, records, true)?;
    let branch = journal.state().integration_branch;
    git::run(repo, &["branch", "--no-track", "--", &branch, &base]).await?;
    // The checks run once, on the user's own files: a fresh copy has no build cache and no
    // installed dependencies, so they would be slow or fail there.
    let unchecked = Arc::new(|_, _| Box::pin(async { Vec::new() }) as _);
    let mut swarm = drive(
        journal,
        crew,
        workspace,
        config,
        unchecked,
        live,
        cancel.clone(),
    )
    .await?;

    for task in &mut swarm.tasks {
        drop_empty(repo, &base, task).await;
    }

    // Agents name files by their path in a copy that is gone now.
    let copies = workspace.state_dir().join(git::COPIES).join(&swarm.id);
    let top = git::run(repo, &["rev-parse", "--show-toplevel"]).await?;
    let top: PathBuf = Path::new(&top).components().collect();
    for task in swarm.tasks.iter_mut().filter(|t| t.worktree.is_none()) {
        if let Some(result) = &mut task.result {
            let copy = copies.join(&task.id);
            // Windows has two ways to write a path, and an agent may use either.
            for text in [|path: &Path| path.display().to_string(), slashed] {
                result.summary = result.summary.replace(&text(&copy), &text(&top));
            }
        }
    }

    let mut report = TeamReport {
        swarm,
        landed: Vec::new(),
        kept: None,
    };
    // What is left to do is said in the chat and retried there, not with `swarm --resume`.
    forget(workspace, &report.swarm.id);
    let merged = |t: &TaskReport| t.state == TaskState::Merged;
    if report.swarm.tasks.iter().any(merged) {
        if cancel.is_cancelled() {
            report.kept = Some(format!(
                "Stopped, so nothing was put into your files. What was finished is on branch {branch}."
            ));
            return Ok(report);
        }
        match git::land(repo, &base, &branch).await {
            Ok(files) => report.landed = files,
            Err(error) => {
                report.kept = Some(format!(
                    "Your files changed meanwhile and the work does not fit them any more, so nothing was put into them. It is on branch {branch}. ({error})"
                ));
            }
        }
    }
    if report.kept.is_none() {
        // Everything on it is in the user's files now. Failed parts have branches of their own.
        git::run(repo, &["branch", "-D", "--", &branch]).await?;
    }
    Ok(report)
}

/// A swarm keeps a stopped task's copy to resume in. Here one with nothing in it is only litter.
async fn drop_empty(repo: &Path, base: &str, task: &mut TaskReport) {
    let (Some(worktree), Some(branch)) = (&task.worktree, &task.branch) else {
        return;
    };
    let range = format!("{base}..{branch}");
    let commits = git::run(repo, &["rev-list", "--count", &range]).await;
    let changed = git::changed_files(worktree).await;
    let made = unrecorded(worktree, &format!("{base}...HEAD")).await;
    if commits.is_ok_and(|n| n == "0")
        && changed.is_ok_and(|files| files.is_empty())
        && made.is_ok_and(|files| files.is_empty())
        && git::worktree_remove(repo, worktree, true).await.is_ok()
        && git::run(repo, &["branch", "-D", "--", branch])
            .await
            .is_ok()
    {
        task.worktree = None;
        task.branch = None;
    }
}

/// Named after the agents, because the names label the live output.
fn tasks(jobs: Vec<Job>) -> Vec<Task> {
    let mut used = BTreeSet::new();
    jobs.into_iter()
        .map(|job| {
            let name: String = job
                .agent
                .to_lowercase()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .take(36)
                .collect();
            let mut id = name.clone();
            let mut number = 1;
            while !used.insert(id.clone()) {
                number += 1;
                id = format!("{name}-{number}");
            }
            Task {
                id,
                objective: job.task,
                agent: Some(job.agent),
                scope: Vec::new(),
                needs: Vec::new(),
                verify: None,
                read_only: job.read_only,
                context: job.context,
            }
        })
        .collect()
}
