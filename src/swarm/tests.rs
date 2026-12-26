use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tokio::sync::Barrier;

use super::exec::{self, ProjectChecks};
use super::*;
use crate::protocol::{AgentBackend, DelegateStatus, Delegation};
use crate::vcs::git::{self, tests::repo};

type Script = Box<dyn Fn(&Delegation, usize) -> DelegateStatus + Send + Sync>;

struct Fake {
    id: &'static str,
    script: Script,
    calls: Mutex<Vec<Delegation>>,
    /// Every run waits here, proving they overlap.
    barrier: Option<Barrier>,
    /// Signalled once a run has started; it then waits to be cancelled.
    hang: Option<tokio::sync::mpsc::UnboundedSender<()>>,
}

impl Fake {
    fn new(script: impl Fn(&Delegation, usize) -> DelegateStatus + Send + Sync + 'static) -> Self {
        Self {
            id: "claude",
            script: Box::new(script),
            calls: Mutex::default(),
            barrier: None,
            hang: None,
        }
    }
}

#[async_trait]
impl AgentBackend for Fake {
    fn id(&self) -> &str {
        self.id
    }
    fn family(&self) -> &str {
        "test"
    }
    fn available(&self) -> bool {
        true
    }
    async fn run(
        &self,
        task: Delegation,
        _: LiveSink,
        cancel: CancellationToken,
    ) -> Result<DelegationResult> {
        if let Some(barrier) = &self.barrier {
            barrier.wait().await;
        }
        let attempt = {
            let mut calls = self.calls.lock().unwrap();
            calls.push(task.clone());
            calls
                .iter()
                .filter(|c| c.objective == task.objective)
                .count()
        };
        let mut status = (self.script)(&task, attempt);
        if let Some(started) = &self.hang {
            let _ = started.send(());
            cancel.cancelled().await;
            status = DelegateStatus::Cancelled;
        }
        Ok(DelegationResult {
            agent: self.id.into(),
            status,
            summary: "done".into(),
            session_ref: Some("s".into()),
            usage: None,
            exit_code: Some(0),
            trace_path: None,
        })
    }
}

/// Each task's objective is `file=content`.
fn writes(task: &Delegation, _: usize) -> DelegateStatus {
    let (file, content) = task.objective.split_once('=').unwrap();
    std::fs::write(task.workdir.join(file), content).unwrap();
    DelegateStatus::Completed
}

fn task(id: &str, objective: &str) -> Task {
    Task {
        id: id.into(),
        objective: objective.into(),
        agent: None,
        scope: vec![],
        needs: vec![],
        verify: None,
    }
}

fn no_checks() -> ProjectChecks {
    Arc::new(|_, _| Box::pin(async { Vec::new() }))
}

async fn swarm(
    dir: &Path,
    agent: &Arc<Fake>,
    tasks: Vec<Task>,
    cancel: CancellationToken,
) -> SwarmReport {
    let workspace = Workspace::at(dir).unwrap();
    let agents: Vec<Arc<dyn AgentBackend>> = vec![agent.clone()];
    let config = Config::default();
    exec::run(
        Plan { tasks },
        &workspace,
        &config,
        agents,
        no_checks(),
        LiveSink::null(),
        cancel,
    )
    .await
    .unwrap()
}

async fn show(dir: &Path, branch: &str, file: &str) -> Option<String> {
    git::run(dir, &["show", &format!("{branch}:{file}")])
        .await
        .ok()
}

fn states(report: &SwarmReport) -> Vec<TaskState> {
    report.tasks.iter().map(|t| t.state).collect()
}

async fn worktrees(dir: &Path) -> usize {
    git::run(dir, &["worktree", "list"])
        .await
        .unwrap()
        .lines()
        .count()
}

async fn branches(dir: &Path) -> usize {
    git::run(dir, &["branch", "--list", "varuna/*"])
        .await
        .unwrap()
        .lines()
        .count()
}

#[tokio::test]
async fn parallel_tasks_merge_without_touching_the_checkout() {
    let dir = repo().await;
    let dir = dir.path();
    std::fs::write(dir.join("dirty.txt"), "mine").unwrap();
    let head = git::run(dir, &["rev-parse", "HEAD"]).await.unwrap();
    let agent = Arc::new(Fake {
        barrier: Some(Barrier::new(2)),
        ..Fake::new(writes)
    });
    let tasks = vec![task("a", "a.txt=A"), task("b", "b.txt=B")];
    let report = swarm(dir, &agent, tasks, CancellationToken::new()).await;
    assert_eq!(states(&report), [TaskState::Merged; 2]);
    assert_eq!(
        show(dir, &report.integration_branch, "a.txt")
            .await
            .as_deref(),
        Some("A")
    );
    assert_eq!(
        show(dir, &report.integration_branch, "b.txt")
            .await
            .as_deref(),
        Some("B")
    );
    assert_eq!(git::run(dir, &["rev-parse", "HEAD"]).await.unwrap(), head);
    // The only visible change is still the user's own; .varuna/ is excluded.
    assert_eq!(
        git::changed_files(dir).await.unwrap(),
        [PathBuf::from("dirty.txt")]
    );
    assert!(!dir.join(".gitignore").exists());
    assert_eq!((worktrees(dir).await, branches(dir).await), (1, 1));
    assert!(
        std::fs::read_dir(dir.join(".varuna/worktrees"))
            .unwrap()
            .next()
            .is_none()
    );
}

#[tokio::test]
async fn a_dependency_sees_the_merged_work_it_needs() {
    let dir = repo().await;
    let agent = Arc::new(Fake::new(|task, attempt| {
        if task.objective.starts_with("second") {
            assert!(task.workdir.join("first.txt").exists());
        }
        writes(task, attempt)
    }));
    let second = Task {
        needs: vec!["a".into()],
        ..task("b", "second.txt=2")
    };
    let report = swarm(
        dir.path(),
        &agent,
        vec![second, task("a", "first.txt=1")],
        CancellationToken::new(),
    )
    .await;
    assert_eq!(states(&report), [TaskState::Merged; 2]);
}

#[tokio::test]
async fn a_conflict_keeps_the_branch_and_blocks_dependants() {
    let dir = repo().await;
    let dir = dir.path();
    let agent = Arc::new(Fake {
        barrier: Some(Barrier::new(2)),
        ..Fake::new(writes)
    });
    let report = swarm(
        dir,
        &agent,
        vec![task("a", "base.txt=A"), task("b", "base.txt=B")],
        CancellationToken::new(),
    )
    .await;
    let mut got = states(&report);
    got.sort_by_key(|s| *s != TaskState::Merged);
    assert_eq!(got, [TaskState::Merged, TaskState::Conflict]);
    let lost = report
        .tasks
        .iter()
        .find(|t| t.state == TaskState::Conflict)
        .unwrap();
    assert!(lost.note.contains("base.txt"));
    assert!(lost.worktree.as_ref().unwrap().join("base.txt").exists());
    assert!(
        show(dir, lost.branch.as_ref().unwrap(), "base.txt")
            .await
            .is_some()
    );

    // Blocked: the needed task produced nothing that merged.
    let agent = Arc::new(Fake::new(|_, _| DelegateStatus::Failed));
    let blocked = Task {
        needs: vec!["x".into()],
        ..task("y", "y=1")
    };
    let report = swarm(
        dir,
        &agent,
        vec![blocked, task("x", "x=1")],
        CancellationToken::new(),
    )
    .await;
    assert_eq!(
        states(&report),
        [TaskState::Blocked, TaskState::AgentFailed]
    );
    assert_eq!(
        agent.calls.lock().unwrap().len(),
        2,
        "one retry, and nothing for the blocked task"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_failed_check_is_retried_once_with_the_evidence() {
    let dir = repo().await;
    let dir = dir.path();
    let agent = Arc::new(Fake::new(|task, attempt| {
        std::fs::write(
            task.workdir.join("a.txt"),
            if attempt == 1 { "bad" } else { "good" },
        )
        .unwrap();
        DelegateStatus::Completed
    }));
    let checked = Task {
        verify: Some("echo checking; touch junk; grep -q good a.txt".into()),
        ..task("a", "o")
    };
    let report = swarm(dir, &agent, vec![checked], CancellationToken::new()).await;
    assert_eq!(states(&report), [TaskState::Merged]);
    let calls = agent.calls.lock().unwrap().clone();
    assert!(
        calls[1]
            .inputs
            .iter()
            .any(|i| i.contains("rejected") && i.contains("checking"))
    );
    assert_eq!(calls[1].resume.as_deref(), Some("s"));
    assert_eq!(show(dir, &report.integration_branch, "junk").await, None);

    let never = Task {
        verify: Some("false".into()),
        ..task("b", "b.txt=1")
    };
    let agent = Arc::new(Fake::new(writes));
    let report = swarm(dir, &agent, vec![never], CancellationToken::new()).await;
    assert_eq!(states(&report), [TaskState::VerifyFailed]);
    assert_eq!(agent.calls.lock().unwrap().len(), 2);
    assert!(report.tasks[0].branch.is_some() && report.tasks[0].evidence.len() == 2);
}

#[cfg(unix)]
#[tokio::test]
async fn a_check_that_fails_only_after_merging_is_undone() {
    let dir = repo().await;
    let dir = dir.path();
    // Both first attempts start together, so neither sees the other's file until it merges.
    let both = Barrier::new(2);
    let agent = Arc::new(Fake::new(writes));
    let gate = Arc::new(Gate {
        inner: agent.clone(),
        both,
        waited: Default::default(),
    });
    let workspace = Workspace::at(dir).unwrap();
    // Whichever merges second finds the other file next to its own.
    let exclusive = |id: &str, objective: &str| Task {
        verify: Some("! { test -e a.txt && test -e b.txt; }".into()),
        ..task(id, objective)
    };
    let tasks = vec![exclusive("a", "a.txt=A"), exclusive("b", "b.txt=B")];
    let agents: Vec<Arc<dyn AgentBackend>> = vec![gate];
    let report = exec::run(
        Plan { tasks },
        &workspace,
        &Config::default(),
        agents,
        no_checks(),
        LiveSink::null(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let mut got = states(&report);
    got.sort_by_key(|s| *s != TaskState::Merged);
    assert_eq!(got, [TaskState::Merged, TaskState::VerifyFailed]);
    assert_eq!(agent.calls.lock().unwrap().len(), 3);
    let files = git::run(dir, &["ls-tree", "--name-only", &report.integration_branch])
        .await
        .unwrap();
    assert_eq!(
        files
            .lines()
            .filter(|f| *f == "a.txt" || *f == "b.txt")
            .count(),
        1
    );
}

/// Holds the first two runs until both have arrived.
struct Gate {
    inner: Arc<Fake>,
    both: Barrier,
    waited: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl AgentBackend for Gate {
    fn id(&self) -> &str {
        "claude"
    }
    fn family(&self) -> &str {
        "test"
    }
    fn available(&self) -> bool {
        true
    }
    async fn run(
        &self,
        task: Delegation,
        live: LiveSink,
        cancel: CancellationToken,
    ) -> Result<DelegationResult> {
        if self
            .waited
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            < 2
        {
            self.both.wait().await;
        }
        self.inner.run(task, live, cancel).await
    }
}

#[tokio::test]
async fn cancellation_keeps_unmerged_work() {
    let dir = repo().await;
    let dir = dir.path();
    let (started, mut waiting) = tokio::sync::mpsc::unbounded_channel();
    let agent = Arc::new(Fake {
        hang: Some(started),
        ..Fake::new(writes)
    });
    let cancel = CancellationToken::new();
    let stopper = cancel.clone();
    tokio::spawn(async move {
        waiting.recv().await;
        stopper.cancel();
    });
    let queued = Task {
        needs: vec!["a".into()],
        ..task("b", "b.txt=B")
    };
    let report = swarm(dir, &agent, vec![task("a", "a.txt=A"), queued], cancel).await;
    assert_eq!(states(&report), [TaskState::Cancelled; 2]);
    assert!(
        report.tasks[0]
            .worktree
            .as_ref()
            .unwrap()
            .join("a.txt")
            .exists()
    );
    assert_eq!(report.tasks[1].worktree, None);
    assert_eq!(worktrees(dir).await, 2);
}

#[tokio::test]
async fn no_change_leaves_nothing_behind_and_bad_setups_are_refused() {
    let dir = repo().await;
    let agent = Arc::new(Fake::new(|_, _| DelegateStatus::Completed));
    let report = swarm(
        dir.path(),
        &agent,
        vec![task("a", "o")],
        CancellationToken::new(),
    )
    .await;
    assert_eq!(states(&report), [TaskState::NoChange]);
    assert_eq!(
        (worktrees(dir.path()).await, branches(dir.path()).await),
        (1, 1)
    );

    let plain = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(plain.path()).unwrap();
    let plan = Plan {
        tasks: vec![task("a", "o")],
    };
    let config = Config::default();
    for _ in 0..2 {
        let refused = run(
            plan.clone(),
            &workspace,
            &config,
            LiveSink::null(),
            CancellationToken::new(),
        );
        assert!(matches!(refused.await, Err(Error::Config(_))));
        // The second round is a repository with no commit.
        git::run(plain.path(), &["init", "-q"]).await.unwrap();
    }
}

#[test]
fn validate_refuses_bad_plans() {
    let needs = |id: &str, on: &str| Task {
        needs: vec![on.into()],
        ..task(id, "o")
    };
    let ok = Plan {
        tasks: vec![task("a", "o"), needs("b-2", "a")],
    };
    assert!(validate(&ok).is_ok());
    for (tasks, why) in [
        (vec![], "at least one"),
        (vec![task("A", "o")], "a-z"),
        (vec![task("../x", "o")], "a-z"),
        (vec![task(&"a".repeat(41), "o")], "1-40"),
        (vec![task("a", "o"), task("a", "o")], "twice"),
        (vec![needs("a", "z")], "unknown"),
        (vec![needs("a", "b"), needs("b", "a")], "cycle"),
        (vec![needs("a", "a")], "cycle"),
        (vec![task("a", " ")], "objective"),
    ] {
        let error = validate(&Plan { tasks }).unwrap_err().to_string();
        assert!(error.contains(why), "{error}");
    }
}
