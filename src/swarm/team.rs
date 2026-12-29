//! Several agents on one message of a chat. They work at the same time, each in its own copy of
//! the files as they are now, and what they change lands in the user's files, not on a branch.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;
use tokio_util::sync::CancellationToken;

use super::answer::Voices;
use super::exec::{Purpose, assign, crew, drive};
use super::journal::{Journal, State, forget};
use super::source::{Source, can_copy};
use super::{Plan, SwarmReport, Task, TaskReport, TaskState, validate};
use crate::Result;
use crate::config::Config;
use crate::permissions::checkpoint;
use crate::permissions::take_back::Change;
use crate::process::clip;
use crate::protocol::{AgentBackend, Enclosed, LiveSink};
use crate::vcs::git;
use crate::verify::Beside;
use crate::workspace::Workspace;

/// One agent's part.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Job {
    /// `claude`, `codex:<model>` or `provider/model`.
    pub agent: String,
    pub task: String,
    pub read_only: bool,
    /// It waits for this many of the jobs before it, and gets their answers.
    pub after: usize,
    /// What the agent should know besides its task.
    #[serde(skip)]
    pub context: Option<String>,
    /// What the user attached to it.
    #[serde(skip)]
    pub enclosed: Vec<Enclosed>,
}

/// Who the answers are for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Audience {
    /// The user, who gets every answer as soon as it is final.
    User,
    /// The agent or model that gave out the work. It gets the whole report, and then answers itself.
    Lead,
}

#[derive(Debug)]
pub struct TeamReport {
    pub swarm: SwarmReport,
    /// The name of each agent and its final answer.
    pub answers: Vec<(String, String)>,
    /// Changed in the user's files, relative to the project. Those outside of it with their whole path.
    pub landed: Vec<PathBuf>,
    /// The project right before and right after that. `None` when it could not be saved, too.
    pub change: Option<Change>,
    /// What no snapshot holds, from right before that.
    pub beside: Beside,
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
        let answers = self.answers.iter();
        let mut parts: Vec<String> = answers
            .map(|(agent, text)| format!("## {agent}\n{text}"))
            .collect();
        parts.extend(self.kept.clone());
        if self.kept.is_none() && !self.landed.is_empty() {
            let files = self.landed.iter().map(|f| f.display().to_string());
            let files: Vec<_> = files.collect();
            parts.push(format!("Changed in your files: {}", files.join(", ")));
        }
        parts.join("\n\n")
    }
}

/// Run every job at once. The caller must have checked project trust and asked for write access.
pub async fn team(
    jobs: Vec<Job>,
    audience: Audience,
    workspace: &Workspace,
    config: &Config,
    agents: Vec<Arc<dyn AgentBackend>>,
    live: LiveSink,
    cancel: CancellationToken,
) -> Result<TeamReport> {
    let names = names(jobs.iter().map(|job| job.agent.as_str()));
    let plan = Plan { tasks: tasks(jobs) };
    let ids = plan.tasks.iter().map(|task| task.id.clone());
    let names = ids.zip(names).collect();
    validate(&plan)?;
    can_copy(workspace).await?;
    let records = assign(plan, &agents, config)?;
    let crew = crew(&records, agents, config)?;

    let journal = Journal::create(workspace, records, true)?;
    let State {
        id,
        integration_branch: branch,
        ..
    } = journal.state();
    let ready: Result<_> = async {
        let ready = Source::as_it_is(workspace, &id).await?;
        let (source, base, _) = &ready;
        let make = ["branch", "--no-track", "--", &branch, base];
        git::run(&source.repo, &make).await?;
        Ok(ready)
    }
    .await;
    // Nothing has started yet, so nobody will look for it.
    let (source, base, left_out) = ready.inspect_err(|_| forget(workspace, &id))?;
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
    let source = Arc::new(source);
    let depth = Path::new(&source.prefix).components().count();
    let has_branches = source.has_branches();
    let voices = Arc::new(Voices::new(workspace, &id, depth, names, has_branches));
    let purpose = Purpose::Chat {
        voices: Arc::clone(&voices),
        audience,
    };
    let stop = cancel.clone();
    let told = live.clone();
    let swarm = drive(journal, crew, source.clone(), config, purpose, live, stop).await?;

    let answered = |task: &TaskReport| (voices.name(&task.id).to_owned(), voices.answer(task));
    let mut report = TeamReport {
        answers: swarm.tasks.iter().map(answered).collect(),
        swarm,
        landed: Vec::new(),
        change: None,
        beside: Beside::default(),
        kept: None,
    };
    // What is left to do is said in the chat and retried there, not with `swarm --resume`.
    forget(workspace, &report.swarm.id);
    let merged = |t: &TaskReport| t.state == TaskState::Merged;
    if report.swarm.tasks.iter().any(merged) {
        if cancel.is_cancelled() {
            report.kept = Some(format!(
                "Stopped, so nothing was put into your files. What was finished is {}.",
                source.shown(&branch).await
            ));
            return Ok(report);
        }
        let save = |label| checkpoint::create(workspace, label, "unknown");
        // That takes longer than a snapshot, so the one that counts is taken after it: what the user
        // does until then is theirs.
        if let Ok(now) = save("before the team's work").await {
            report.beside = Beside::now(workspace, &now.id).await;
        }
        let before = save("before the team's work").await;
        match source.land(&base, &branch).await {
            Ok(files) => {
                let files = files.iter().map(|file| source.checkout.join(file));
                report.landed = files
                    .map(|file| workspace.relative(&file).into_owned())
                    .collect();
                if let Ok(before) = before {
                    let after = save("after the team's work").await;
                    report.change = Some(Change {
                        before: before.id,
                        after: after.ok().map(|after| after.id),
                    });
                }
            }
            Err(error) => {
                report.kept = Some(format!(
                    "The work does not fit your files as they are now, so nothing was put into them. It is {}. ({error})",
                    source.shown(&branch).await
                ));
            }
        }
    }
    if report.kept.is_none() {
        // Everything on it is in the user's files now. Failed parts have branches of their own.
        // The work is done all the same when that fails.
        let removed = source.forget(&branch).await;
        if let Err(error) = removed {
            told.notice(format!(
                "The branch {branch} is not needed any more, and could not be removed: {error}"
            ));
        }
    }
    Ok(report)
}

/// What each is called, on the screen, in its questions and over its answer: as it was named, with a
/// number when another one has that name already.
pub fn names<'a>(agents: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut used = BTreeSet::new();
    agents.map(|agent| numbered(agent, &mut used)).collect()
}

fn numbered(name: &str, used: &mut BTreeSet<String>) -> String {
    let more = (2..).map(|number| format!("{name}-{number}"));
    let mut names = std::iter::once(name.to_owned()).chain(more);
    names
        .find(|name| used.insert(name.clone()))
        .expect("the numbers do not end")
}

/// Their ids are the names in a form that can also be a branch and a folder.
fn tasks(jobs: Vec<Job>) -> Vec<Task> {
    let mut used = BTreeSet::new();
    let mut before: Vec<String> = Vec::new();
    jobs.into_iter()
        .map(|job| {
            let name: String = job
                .agent
                .to_lowercase()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .take(36)
                .collect();
            let id = numbered(&name, &mut used);
            let needs = before.iter().take(job.after).cloned().collect();
            before.push(id.clone());
            Task {
                id,
                objective: job.task,
                agent: Some(job.agent),
                scope: Vec::new(),
                needs,
                verify: None,
                read_only: job.read_only,
                context: job.context,
                enclosed: job.enclosed,
            }
        })
        .collect()
}
