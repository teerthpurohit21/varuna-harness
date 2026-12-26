//! The swarm scheduler. Agents run concurrently; merges happen one at a time.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use tokio::process::Command;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use super::{Plan, SwarmReport, Task, TaskReport, TaskState, validate};
use crate::backends::agent::process::{self, End, clip};
use crate::config::{Config, VerifyConfig};
use crate::protocol::{
    AgentBackend, DelegateAccess, DelegateStatus, Delegation, LiveEvent, LiveSink,
};
use crate::vcs::git::{self, MergeOutcome};
use crate::verify::{Evidence, Ladder, Rung, Status};
use crate::workspace::{STATE_DIR, Workspace};
use crate::{Error, Result};

const AGENT_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const VERIFY_TIMEOUT_SECS: u64 = 600;
const MAX_ATTEMPTS: u32 = 2;

/// The project's own checks, used by tasks without a `verify` command.
pub(super) type ProjectChecks =
    Arc<dyn Fn(PathBuf, CancellationToken) -> BoxFuture<'static, Vec<Evidence>> + Send + Sync>;

pub(super) fn project_ladder(config: VerifyConfig) -> ProjectChecks {
    Arc::new(move |dir, cancel| {
        let config = config.clone();
        Box::pin(async move {
            let Ok(workspace) = Workspace::at(&dir) else {
                return Vec::new();
            };
            Ladder::new(workspace, config).full(&cancel).await
        })
    })
}

#[derive(Clone)]
struct Checks {
    project: ProjectChecks,
    timeout: Duration,
}

impl Checks {
    async fn run(&self, task: &Task, dir: &Path, cancel: &CancellationToken) -> Vec<Evidence> {
        match &task.verify {
            Some(command) => vec![shell(command, dir, self.timeout, cancel).await],
            None => (self.project)(dir.to_path_buf(), cancel.clone()).await,
        }
    }
}

async fn shell(script: &str, dir: &Path, limit: Duration, cancel: &CancellationToken) -> Evidence {
    let mut command = Command::new(if cfg!(windows) { "cmd" } else { "sh" });
    command.arg(if cfg!(windows) { "/C" } else { "-c" });
    command
        .arg(format!("{{ {script}\n}} 2>&1"))
        .current_dir(dir);
    process::scrub_env(&mut command);
    let started = Instant::now();
    let mut output = String::new();
    let finished = process::run(command, None, limit, None, cancel, |line| {
        output.push_str(&String::from_utf8_lossy(line));
        output.push('\n');
        if output.len() > 16 << 10 {
            let mut cut = output.len() - (8 << 10);
            while !output.is_char_boundary(cut) {
                cut += 1;
            }
            output.drain(..cut);
        }
    })
    .await;
    let mut evidence = Evidence {
        rung: Rung::Test,
        status: Status::Unavailable,
        command: script.to_owned(),
        exit_code: None,
        signal: None,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        scope: Vec::new(),
        output,
    };
    match finished {
        Err(e) => evidence.output = format!("could not start the shell: {e}"),
        Ok(done) => {
            evidence.exit_code = done.status.code();
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                evidence.signal = done.status.signal();
            }
            evidence.status = match done.end {
                End::Cancelled => Status::Inconclusive,
                End::TimedOut | End::Stalled => Status::TimedOut,
                End::Exited if done.status.success() => Status::Passed,
                End::Exited if evidence.signal.is_some() => Status::Signalled,
                End::Exited => Status::Failed,
            };
        }
    }
    evidence
}

fn rejected(evidence: &[Evidence]) -> bool {
    evidence.iter().any(|e| {
        matches!(
            e.status,
            Status::Failed | Status::TimedOut | Status::Signalled
        )
    })
}

/// What a retry is told about the failed checks.
fn failures(evidence: &[Evidence]) -> String {
    let text: Vec<String> = evidence
        .iter()
        .filter(|e| !matches!(e.status, Status::Passed | Status::Skipped))
        .map(|e| {
            format!(
                "`{}` {:?} (exit {:?}):\n{}",
                e.command, e.status, e.exit_code, e.output
            )
        })
        .collect();
    clip(&text.join("\n"), 8 << 10)
}

/// One task's state as it moves between the queue, its agent and the merge.
struct Work {
    index: usize,
    task: Task,
    agent: Arc<dyn AgentBackend>,
    branch: String,
    worktree: PathBuf,
    /// The task's directory inside the worktree.
    workdir: PathBuf,
    created: bool,
    attempts: u32,
    feedback: Option<String>,
    report: TaskReport,
}

enum Attempt {
    /// Committed and verified; `changed` is false when there is nothing to merge.
    Ready { changed: bool },
    Failed {
        state: TaskState,
        why: String,
        retry: bool,
    },
}

fn failed(state: TaskState, why: impl Into<String>, retry: bool) -> Attempt {
    Attempt::Failed {
        state,
        why: why.into(),
        retry,
    }
}

/// Git in a directory the swarm owns, without hooks or signing prompts.
async fn git_in(dir: &Path, args: &[&str]) -> Result<String> {
    git::run(dir, &git::unattended(dir, args).await).await
}

/// Drop whatever a check left behind, so it is neither committed nor in a merge's way.
async fn tidy(dir: &Path) -> Result<()> {
    git_in(dir, &["reset", "--hard", "-q"]).await?;
    git_in(dir, &["clean", "-fdq"]).await.map(drop)
}

/// Commit whatever the agent left in its worktree onto the task branch.
async fn commit_all(work: &Work) -> Result<()> {
    let dir = &work.worktree;
    // The agent may have switched branches; bring the task branch back to where it ended up.
    git_in(dir, &["checkout", "-q", "-B", &work.branch]).await?;
    git_in(dir, &["add", "-A"]).await?;
    if git_in(dir, &["status", "--porcelain"]).await?.is_empty() {
        return Ok(());
    }
    let message = format!(
        "--message=swarm({}): {}",
        work.task.id,
        clip(first_line(&work.task.objective), 60)
    );
    git_in(dir, &["commit", "-q", &message]).await.map(drop)
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

async fn attempt(
    work: &mut Work,
    integration_head: &str,
    checks: &Checks,
    live: &LiveSink,
    cancel: &CancellationToken,
) -> Result<Attempt> {
    let agent_live = live.for_agent(work.task.id.clone());
    let mut inputs = vec![
        "Work only inside the current directory. Do not commit, push or switch branches; the harness does that."
            .to_owned(),
    ];
    inputs.extend(
        work.task
            .verify
            .iter()
            .map(|v| format!("This command must succeed when you are done: {v}")),
    );
    inputs.extend(
        work.feedback
            .iter()
            .map(|f| format!("A previous attempt was rejected. Fix this:\n{f}")),
    );
    let previous = work
        .report
        .result
        .as_ref()
        .and_then(|r| r.session_ref.clone());
    let task = Delegation {
        objective: work.task.objective.clone(),
        inputs,
        scope: work.task.scope.clone(),
        workdir: work.workdir.clone(),
        access: DelegateAccess::WorkspaceWrite,
        timeout: AGENT_TIMEOUT,
        model: None,
        resume: previous,
        started: None,
    };
    std::fs::create_dir_all(&work.workdir)?;
    let result = match work.agent.run(task, agent_live, cancel.clone()).await {
        Ok(result) => result,
        Err(Error::Cancelled) => return Ok(failed(TaskState::Cancelled, "cancelled", false)),
        Err(error) => return Ok(failed(TaskState::AgentFailed, error.to_string(), false)),
    };
    let (status, summary) = (result.status, clip(&result.summary, 2 << 10));
    work.report.result = Some(result);
    match status {
        DelegateStatus::Completed => {}
        DelegateStatus::Cancelled => return Ok(failed(TaskState::Cancelled, "cancelled", false)),
        DelegateStatus::Failed | DelegateStatus::TimedOut => {
            let why = format!("agent {status:?}: {summary}");
            return Ok(failed(TaskState::AgentFailed, why, true));
        }
    }
    commit_all(work).await?;
    let range = format!("{integration_head}...HEAD");
    let changed = !git::run(&work.worktree, &["diff", "--name-only", &range])
        .await?
        .is_empty();
    // With no change and no explicit command there is nothing to prove.
    if changed || work.task.verify.is_some() {
        let evidence = checks.run(&work.task, &work.workdir, cancel).await;
        tidy(&work.worktree).await?;
        if cancel.is_cancelled() {
            return Ok(failed(
                TaskState::Cancelled,
                "cancelled during verification",
                false,
            ));
        }
        let verdict = rejected(&evidence).then(|| failures(&evidence));
        record(work, evidence, live);
        if let Some(why) = verdict {
            return Ok(failed(TaskState::VerifyFailed, why, true));
        }
    }
    Ok(Attempt::Ready { changed })
}

fn record(work: &mut Work, evidence: Vec<Evidence>, live: &LiveSink) {
    for item in &evidence {
        live.for_agent(work.task.id.clone())
            .send(LiveEvent::Verify {
                evidence: item.clone(),
            });
    }
    work.report.evidence.extend(evidence);
}

struct Swarm {
    /// Root of the user's repository, where git bookkeeping commands run.
    repo: PathBuf,
    integration: PathBuf,
    /// Path of the workspace inside the repository.
    prefix: String,
    checks: Checks,
    live: LiveSink,
    cancel: CancellationToken,
}

impl Swarm {
    /// Merge a ready task and check the result. `Failed` leaves the integration branch as it was.
    async fn merge(&self, work: &mut Work) -> Result<Attempt> {
        let before = git::run(&self.integration, &["rev-parse", "HEAD"]).await?;
        let message = format!("merge swarm task {}", work.task.id);
        if let MergeOutcome::Conflict(files) =
            git::merge(&self.integration, &work.branch, &message).await?
        {
            let files: Vec<_> = files.iter().map(|f| f.display().to_string()).collect();
            let why = format!(
                "merge conflict in {}; merge {} by hand",
                files.join(", "),
                work.branch
            );
            return Ok(failed(TaskState::Conflict, why, false));
        }
        let dir = self.integration.join(&self.prefix);
        std::fs::create_dir_all(&dir)?;
        let evidence = self.checks.run(&work.task, &dir, &self.cancel).await;
        tidy(&self.integration).await?;
        let cancelled = self.cancel.is_cancelled();
        let why = rejected(&evidence).then(|| failures(&evidence));
        let verified = evidence.iter().any(|e| e.status == Status::Passed)
            && evidence
                .iter()
                .all(|e| matches!(e.status, Status::Passed | Status::Skipped));
        record(work, evidence, &self.live);
        if cancelled || why.is_some() {
            git_in(&self.integration, &["reset", "--hard", "-q", &before]).await?;
            return Ok(match why {
                Some(why) if !cancelled => failed(
                    TaskState::VerifyFailed,
                    format!("failed after merging with other tasks:\n{why}"),
                    true,
                ),
                _ => failed(TaskState::Cancelled, "cancelled during verification", false),
            });
        }
        work.report.note = if verified {
            "verified and merged".into()
        } else {
            "merged, but no check proved it: set `verify` on the task".into()
        };
        Ok(Attempt::Ready { changed: true })
    }

    /// The commit the attempt starts from, or `None` when a retry cannot be brought up to date.
    async fn start(&self, work: &mut Work) -> Result<Option<String>> {
        let head = git::run(&self.integration, &["rev-parse", "HEAD"]).await?;
        if !work.created {
            git::worktree_add(&self.repo, &work.worktree, &work.branch, &head).await?;
            work.created = true;
        } else if work.feedback.is_some() {
            // Give a retry the code it has to fit with.
            let message = "merge the integration branch before retrying";
            if let MergeOutcome::Conflict(_) = git::merge(&work.worktree, &head, message).await? {
                return Ok(None);
            }
        }
        Ok(Some(head))
    }

    /// Success removes the task's worktree and branch.
    async fn discard(&self, work: &mut Work) {
        let removed = git::worktree_remove(&self.repo, &work.worktree, true).await;
        let deleted = git_in(&self.repo, &["branch", "-D", "--", &work.branch]).await;
        if let Some(error) = removed.err().or(deleted.err()) {
            self.live
                .notice(format!("Could not clean up task {}: {error}", work.task.id));
        }
        work.created = false;
    }

    /// Fill in where unmerged work was left.
    async fn close(&self, mut work: Work, state: TaskState) -> TaskReport {
        work.report.state = state;
        if work.created {
            let untouched = state == TaskState::Cancelled && work.report.result.is_none() && {
                git::changed_files(&work.worktree)
                    .await
                    .is_ok_and(|files| files.is_empty())
            };
            if untouched {
                self.discard(&mut work).await;
            } else {
                work.report.branch = Some(work.branch.clone());
                work.report.worktree = Some(work.worktree.clone());
            }
        }
        self.live
            .notice(format!("Task {}: {state:?}", work.task.id));
        work.report
    }
}

/// Keep `.varuna/` out of `git status` without touching the user's `.gitignore`.
async fn ignore_state_dir(repo: &Path) -> Result<()> {
    let exclude = repo.join(git::run(repo, &["rev-parse", "--git-path", "info/exclude"]).await?);
    let line = format!("{STATE_DIR}/");
    let mut text = match std::fs::read_to_string(&exclude) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    if text.lines().any(|l| l.trim() == line) {
        return Ok(());
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&line);
    text.push('\n');
    if let Some(parent) = exclude.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(exclude, text)?;
    Ok(())
}

pub(super) async fn run(
    plan: Plan,
    workspace: &Workspace,
    config: &Config,
    agents: Vec<Arc<dyn AgentBackend>>,
    project: ProjectChecks,
    live: LiveSink,
    cancel: CancellationToken,
) -> Result<SwarmReport> {
    validate(&plan)?;
    let repo = workspace.root();
    if !git::is_repo(repo).await {
        return Err(Error::Config(format!(
            "a swarm needs a git repository; run `git init` and commit in {}",
            repo.display()
        )));
    }
    if git::run(repo, &["rev-parse", "--verify", "-q", "HEAD^{commit}"])
        .await
        .is_err()
    {
        return Err(Error::Config(
            "a swarm needs at least one commit; commit your files first".into(),
        ));
    }
    let installed: Vec<_> = agents.iter().filter(|a| a.available()).collect();
    let mut assigned = Vec::new();
    let mut next = 0;
    for task in &plan.tasks {
        let agent = match &task.agent {
            Some(id) => installed
                .iter()
                .find(|a| a.id() == id)
                .copied()
                .ok_or_else(|| {
                    Error::Config(format!(
                        "task '{}': agent '{id}' is not installed; use claude, codex or agy",
                        task.id
                    ))
                })?,
            None => {
                let agent = installed
                    .get(next % installed.len().max(1))
                    .copied()
                    .ok_or_else(|| {
                        Error::Config("no agent CLI found; install claude, codex or agy".into())
                    })?;
                next += 1;
                agent
            }
        };
        assigned.push(Arc::clone(agent));
    }

    ignore_state_dir(repo).await?;
    if !git::changed_files(repo).await?.is_empty() {
        live.notice("You have uncommitted changes. Agents start from HEAD and will not see them.");
    }
    let prefix = git::run(repo, &["rev-parse", "--show-prefix"]).await?;
    let id = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
    let root = workspace.state_dir().join("worktrees").join(&id);
    std::fs::create_dir_all(&root)?;
    let branch = format!("varuna/swarm-{id}");
    let integration = root.join("_integration");
    git::worktree_add(repo, &integration, &branch, "HEAD").await?;

    let mut queue: VecDeque<Work> = plan
        .tasks
        .into_iter()
        .zip(assigned)
        .enumerate()
        .map(|(index, (task, agent))| {
            let worktree = root.join(&task.id);
            Work {
                index,
                branch: format!("{branch}-{}", task.id),
                workdir: worktree.join(&prefix),
                worktree,
                created: false,
                attempts: 0,
                feedback: None,
                report: TaskReport {
                    id: task.id.clone(),
                    agent: agent.id().to_owned(),
                    state: TaskState::Cancelled,
                    branch: None,
                    worktree: None,
                    result: None,
                    evidence: Vec::new(),
                    note: String::new(),
                },
                task,
                agent,
            }
        })
        .collect();

    let swarm = Swarm {
        repo: repo.to_path_buf(),
        integration,
        prefix,
        checks: Checks {
            project,
            timeout: Duration::from_secs(config.verify.timeout_secs.unwrap_or(VERIFY_TIMEOUT_SECS)),
        },
        live: live.clone(),
        cancel: cancel.clone(),
    };
    let mut reports: BTreeMap<usize, TaskReport> = BTreeMap::new();
    let mut states: BTreeMap<String, TaskState> = BTreeMap::new();
    // Dropping the set aborts the agents, whose process guards kill their groups.
    let mut running = JoinSet::new();
    let done = |s: &TaskState| matches!(s, TaskState::Merged | TaskState::NoChange);

    loop {
        let mut i = 0;
        while i < queue.len() && !cancel.is_cancelled() {
            let needs = &queue[i].task.needs;
            let blocker = needs
                .iter()
                .find(|n| states.get(*n).is_some_and(|s| !done(s)))
                .cloned();
            let ready = needs.iter().all(|n| states.get(n).is_some_and(done));
            if blocker.is_none() && (!ready || running.len() >= config.swarm_parallel.max(1)) {
                i += 1;
                continue;
            }
            let Some(mut work) = queue.remove(i) else {
                break;
            };
            if let Some(blocker) = blocker {
                work.report.note = format!("needs '{blocker}', which did not merge");
                states.insert(work.task.id.clone(), TaskState::Blocked);
                reports.insert(work.index, swarm.close(work, TaskState::Blocked).await);
                // Earlier tasks may depend on this one.
                i = 0;
                continue;
            }
            match swarm.start(&mut work).await {
                Ok(Some(head)) => {
                    work.attempts += 1;
                    live.notice(format!(
                        "Task {} started on {}",
                        work.task.id,
                        work.agent.id()
                    ));
                    let (checks, live, cancel) =
                        (swarm.checks.clone(), live.clone(), cancel.clone());
                    running.spawn(async move {
                        let outcome = attempt(&mut work, &head, &checks, &live, &cancel).await;
                        (work, outcome)
                    });
                }
                not_started => {
                    let state = match not_started {
                        Err(error) => {
                            work.report.note = error.to_string();
                            TaskState::AgentFailed
                        }
                        Ok(_) => {
                            work.report
                                .note
                                .push_str("\nNot retried: it conflicts with newly merged work.");
                            TaskState::Conflict
                        }
                    };
                    states.insert(work.task.id.clone(), state);
                    reports.insert(work.index, swarm.close(work, state).await);
                    i = 0;
                }
            }
        }
        let Some(joined) = running.join_next().await else {
            break;
        };
        let (mut work, outcome) =
            joined.map_err(|e| Error::Other(format!("a swarm task crashed: {e}")))?;
        let outcome = match outcome {
            Ok(Attempt::Ready { changed: true }) if !cancel.is_cancelled() => {
                swarm.merge(&mut work).await
            }
            Ok(Attempt::Ready { changed: true }) => Ok(failed(
                TaskState::Cancelled,
                "cancelled before merging",
                false,
            )),
            other => other,
        };
        let state = match outcome {
            Ok(Attempt::Ready { changed }) => {
                if !changed {
                    let summary = work
                        .report
                        .result
                        .as_ref()
                        .map_or("", |r| first_line(&r.summary));
                    work.report.note = format!("the agent changed nothing: {}", clip(summary, 300));
                }
                swarm.discard(&mut work).await;
                if changed {
                    TaskState::Merged
                } else {
                    TaskState::NoChange
                }
            }
            Ok(Attempt::Failed { state, why, retry }) => {
                work.report.note = why.clone();
                if retry && work.attempts < MAX_ATTEMPTS && !cancel.is_cancelled() {
                    live.notice(format!(
                        "Task {} failed ({state:?}), retrying once",
                        work.task.id
                    ));
                    work.feedback = Some(why);
                    queue.push_front(work);
                    continue;
                }
                state
            }
            Err(error) => {
                work.report.note = error.to_string();
                TaskState::AgentFailed
            }
        };
        states.insert(work.task.id.clone(), state);
        reports.insert(work.index, swarm.close(work, state).await);
    }

    // Only cancellation leaves tasks queued.
    for mut work in queue {
        if work.report.note.is_empty() {
            work.report.note = "cancelled before it started".into();
        }
        reports.insert(work.index, swarm.close(work, TaskState::Cancelled).await);
    }
    // Everything on the integration branch is committed; freeing it lets the user check it out.
    if let Err(error) = git::worktree_remove(repo, &swarm.integration, true).await {
        live.notice(format!(
            "Could not remove the integration worktree: {error}"
        ));
    }
    // Fails while kept task worktrees are inside, which is intended.
    let _ = std::fs::remove_dir(&root);
    Ok(SwarmReport {
        integration_branch: branch,
        tasks: reports.into_values().collect(),
    })
}
