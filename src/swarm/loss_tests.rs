//! What a swarm must never do: touch the user's own checkout, or lose finished work without a word.

use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::*;
use crate::config::VerifyConfig;
use crate::protocol::LiveEvent;

fn sh(dir: &Path, script: &str) -> String {
    let out = std::process::Command::new("sh")
        .args(["-c", script])
        .current_dir(dir)
        .output()
        .unwrap();
    let text = [out.stdout, out.stderr].concat();
    String::from_utf8_lossy(&text).trim().to_owned()
}

/// A repository in which the user is in the middle of something.
async fn busy() -> tempfile::TempDir {
    let dir = repo().await;
    std::fs::write(dir.path().join("base.txt"), "MY EDIT\n").unwrap();
    std::fs::write(dir.path().join("staged.txt"), "MY STAGED FILE\n").unwrap();
    std::fs::write(dir.path().join("new.txt"), "MY NEW FILE\n").unwrap();
    git::run(dir.path(), &["add", "staged.txt"]).await.unwrap();
    dir
}

/// Everything of the user's that a swarm could spoil.
fn users(root: &Path) -> String {
    sh(
        root,
        "git status --porcelain; git symbolic-ref HEAD; git log --oneline main; git ls-files -s; \
         cat base.txt staged.txt new.txt",
    )
}

/// A task whose check runs `script`, a file that its agent wrote.
fn checked(id: &str, objective: &str, script: &'static str) -> (Task, Arc<Fake>) {
    let agent = Arc::new(Fake::new(move |task, n| {
        std::fs::write(task.workdir.join("test.sh"), script).unwrap();
        writes(task, n)
    }));
    let task = Task {
        verify: Some("sh test.sh".into()),
        ..task(id, objective)
    };
    (task, agent)
}

fn notices(live: &mut UnboundedReceiver<LiveEvent>) -> String {
    let mut all = String::new();
    while let Ok(event) = live.try_recv() {
        if let LiveEvent::Notice { text } = event {
            all += &format!("{text}\n");
        }
    }
    all
}

async fn team_with(
    dir: &Path,
    config: Config,
    agent: Arc<Fake>,
    jobs: Vec<Job>,
) -> (TeamReport, String) {
    let workspace = Workspace::at(dir).unwrap();
    let (sender, mut live) = unbounded_channel();
    let report = team(
        jobs,
        &workspace,
        &config,
        vec![agent],
        LiveSink::new(sender),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    (report, notices(&mut live))
}

#[cfg(unix)]
#[tokio::test]
async fn an_agent_that_breaks_its_copys_git_file_cannot_reach_the_users_checkout() {
    for broken in [
        "rm .git",
        "rm .git; git init -q",
        "echo gitdir: ../../../../.git > .git",
        "rm .git; ln -s ../../../../.git .git",
    ] {
        for read_only in [false, true] {
            let dir = busy().await;
            let before = users(dir.path());
            let agent = Arc::new(Fake::new(move |task, n| {
                sh(&task.workdir, broken);
                writes(task, n)
            }));
            let mine = Task {
                read_only,
                ..task("a", "a.txt=A")
            };
            let cancel = CancellationToken::new();
            let report = swarm(dir.path(), &agent, vec![mine], cancel).await;
            assert_eq!(users(dir.path()), before, "{broken}");
            let task = &report.tasks[0];
            assert_eq!(task.state, TaskState::AgentFailed, "{broken}");
            assert!(task.note.contains(".git"), "{broken}: {}", task.note);
            let copy = task.worktree.as_ref().unwrap();
            assert_eq!(read(copy, "a.txt"), "A", "its files are still there");
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_check_that_breaks_a_copys_git_file_cannot_reach_the_users_checkout() {
    for script in [
        "case $PWD in */a) rm -rf .git;; esac",
        "case $PWD in */_integration) rm -rf .git;; esac",
        "case $PWD in */_integration) rm -rf .git; exit 1;; esac",
        // What the check itself does with git must not get there either.
        "rm -rf .git; git add -A; git commit -qm fixture; git checkout -q -B other; true",
    ] {
        let dir = busy().await;
        let before = users(dir.path());
        let (task, agent) = checked("a", "a.txt=A", script);
        let cancel = CancellationToken::new();
        let report = swarm(dir.path(), &agent, vec![task], cancel).await;
        assert_eq!(users(dir.path()), before, "{script}");
        let task = &report.tasks[0];
        assert_eq!(task.state, TaskState::AgentFailed, "{script}");
        assert!(task.note.contains(".git"), "{script}: {}", task.note);
        assert_eq!(
            show(dir.path(), &report.integration_branch, "a.txt").await,
            None,
            "{script}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_check_that_breaks_the_merge_copy_costs_only_its_own_task() {
    let dir = repo().await;
    let agent = Arc::new(Fake::new(writes));
    let breaks = Task {
        verify: Some("case $PWD in */_integration) rm -rf .git;; esac".into()),
        ..needs("b", "b.txt=B", "a")
    };
    let tasks = vec![task("a", "a.txt=A"), breaks, needs("c", "c.txt=C", "a")];
    let report = swarm(dir.path(), &agent, tasks, CancellationToken::new()).await;
    assert_eq!(
        states(&report),
        [TaskState::Merged, TaskState::AgentFailed, TaskState::Merged]
    );
    let files = ["ls-tree", "--name-only", &report.integration_branch];
    let files = git::run(dir.path(), &files).await.unwrap();
    assert_eq!(files, "a.txt\nbase.txt\nc.txt");
}

#[cfg(unix)]
#[tokio::test]
async fn a_check_that_switches_branches_moves_none_of_them() {
    for end in ["exit 0", "exit 1"] {
        let dir = repo().await;
        let root = dir.path();
        git::run(root, &["branch", "dev"]).await.unwrap();
        let dev = git::run(root, &["rev-parse", "dev"]).await.unwrap();
        let agent = Arc::new(Fake::new(writes));
        let script = format!("case $PWD in */_integration) git checkout -q dev; {end};; esac");
        let switches = Task {
            verify: Some(script),
            ..task("a", "a.txt=A")
        };
        let tasks = vec![switches, task("b", "b.txt=B")];
        let report = swarm(root, &agent, tasks, CancellationToken::new()).await;
        assert_eq!(git::run(root, &["rev-parse", "dev"]).await.unwrap(), dev);
        let b = show(root, &report.integration_branch, "b.txt").await;
        assert_eq!(b.as_deref(), Some("B"), "{end}: {:?}", states(&report));
    }
}

const IGNORED: &str = "*.local\n*.xml\ndata/\ntarget/\nnode_modules/\n__pycache__/\n";

fn put(dir: &Path, file: &str, text: &str) {
    let path = dir.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}
