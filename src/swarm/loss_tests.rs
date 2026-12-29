//! What a swarm must never do: touch the user's own checkout, or lose finished work without a word.

use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::*;
use crate::config::VerifyConfig;
use crate::protocol::LiveEvent;

#[cfg(unix)]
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
#[cfg(unix)]
async fn busy() -> tempfile::TempDir {
    let dir = repo().await;
    std::fs::write(dir.path().join("base.txt"), "MY EDIT\n").unwrap();
    std::fs::write(dir.path().join("staged.txt"), "MY STAGED FILE\n").unwrap();
    std::fs::write(dir.path().join("new.txt"), "MY NEW FILE\n").unwrap();
    git::run(dir.path(), &["add", "staged.txt"]).await.unwrap();
    dir
}

/// Everything of the user's that a swarm could spoil.
#[cfg(unix)]
fn users(root: &Path) -> String {
    sh(
        root,
        "git status --porcelain; git symbolic-ref HEAD; git log --oneline main; git ls-files -s; \
         cat base.txt staged.txt new.txt",
    )
}

/// A task whose check runs `script`, a file that its agent wrote.
#[cfg(unix)]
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
        Audience::User,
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

#[cfg(unix)]
#[tokio::test]
async fn work_that_git_does_not_record_is_named_and_kept() {
    let dir = repo().await;
    let root = dir.path();
    git::tests::commit(root, ".gitignore", IGNORED).await;
    let made = |task: &Delegation, n: usize| {
        put(&task.workdir, "settings.local", "S");
        put(&task.workdir, "data/seed.json", "D");
        let nested = "mkdir app; cd app; git init -q; echo code > main.txt; git add -A; \
                      git -c user.name=a -c user.email=a@b commit -qm x";
        sh(&task.workdir, nested);
        if task.objective.contains('=') {
            writes(task, n);
        }
        DelegateStatus::Completed
    };
    let kept = |task: &TaskReport| {
        let copy = task.worktree.clone().expect("the copy is kept");
        assert_eq!(read(&copy, "settings.local"), "S");
        assert_eq!(read(&copy, "data/seed.json"), "D");
        assert_eq!(read(&copy, "app/main.txt"), "code\n");
    };
    for objective in ["a.txt=A", "only things git ignores"] {
        let agent = Arc::new(Fake::new(made));
        let tasks = vec![task("a", objective)];
        let report = swarm(root, &agent, tasks, CancellationToken::new()).await;
        assert_eq!(states(&report), [TaskState::Merged]);
        kept(&report.tasks[0]);
        for name in ["settings.local", "data/", "app", ".varuna/worktrees/"] {
            assert!(report.tasks[0].note.contains(name), "{name}");
        }

        let agent = Arc::new(Fake::new(made));
        let jobs = vec![job("claude", objective)];
        let (report, _) = team_with(root, Config::default(), agent, jobs).await;
        kept(&report.swarm.tasks[0]);
        let copy = report.swarm.tasks[0].worktree.as_ref().unwrap();
        for name in ["settings.local", "data/", "app", &slashed(copy)] {
            assert!(slashed(Path::new(&report.text())).contains(name), "{name}");
        }
        sh(root, "rm -rf app a.txt");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn work_in_the_folder_of_another_repository_is_named_and_kept() {
    let dir = repo().await;
    let root = dir.path();
    let inner = "mkdir sub; cd sub; git init -q; echo code > main.txt; git add -A; \
                 git -c user.name=a -c user.email=a@b commit -qm x";
    sh(root, inner);
    // In a copy that folder is empty, or the agent gets its files itself.
    let fetch = format!("rmdir sub; git clone -q {}/sub sub", root.display());
    for (fetch, objective) in [
        ("true", "a.txt=A"),
        ("true", "only in there"),
        (&fetch, "a.txt=A"),
    ] {
        let fetch = fetch.to_owned();
        let agent = Arc::new(Fake::new(move |task, n| {
            sh(&task.workdir, &fetch);
            put(&task.workdir, "sub/new.py", "N");
            if task.objective.contains('=') {
                writes(task, n);
            }
            DelegateStatus::Completed
        }));
        let jobs = vec![job("claude", objective)];
        let (report, _) = team_with(root, Config::default(), agent.clone(), jobs).await;
        let task = &report.swarm.tasks[0];
        let copy = task.worktree.clone().expect("the copy is kept");
        assert_eq!(read(&copy, "sub/new.py"), "N");
        assert!(report.text().contains("NOT in your files") && report.text().contains("sub"));
        sh(root, "rm -f a.txt");

        sh(root, "git add sub; git commit -qm sub");
        let tasks = vec![super::task("a", objective)];
        let report = swarm(root, &agent, tasks, CancellationToken::new()).await;
        let task = &report.tasks[0];
        let copy = task.worktree.clone().expect("the copy is kept");
        assert_eq!(read(&copy, "sub/new.py"), "N");
        assert!(
            task.note.contains("does not record it: sub"),
            "{}",
            task.note
        );
        sh(root, "git reset -q HEAD~1");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_file_that_an_inner_repository_ignores_is_named_and_kept() {
    let dir = repo().await;
    let root = dir.path();
    let inner = "mkdir sub; cd sub; git init -q; printf '*.out\\ntarget/\\n' > .gitignore; git add -A; \
                 git -c user.name=a -c user.email=a@b commit -qm x; cd ..; git add sub; git commit -qm sub";
    sh(root, inner);
    for (file, kept) in [("sub/r.out", true), ("sub/target/x", false)] {
        let fetch = format!("rmdir sub; git clone -q {}/sub sub", root.display());
        let agent = Arc::new(Fake::new(move |task, n| {
            sh(&task.workdir, &fetch);
            put(&task.workdir, file, "R");
            writes(task, n)
        }));
        let tasks = vec![task("a", "a.txt=A")];
        let report = swarm(root, &agent, tasks, CancellationToken::new()).await;
        let task = &report.tasks[0];
        assert_eq!(task.state, TaskState::Merged);
        assert_eq!(task.worktree.is_some(), kept, "{file}: {}", task.note);
        assert_eq!(task.note.contains("sub/r.out"), kept, "{}", task.note);
    }
}

#[tokio::test]
async fn build_output_and_what_the_checks_leave_do_not_keep_a_copy() {
    let dir = repo().await;
    let root = dir.path();
    git::tests::commit(root, ".gitignore", IGNORED).await;
    let agent = Arc::new(Fake::new(|task, n| {
        for file in [
            "target/debug/app",
            "web/node_modules/x/index.js",
            "py/__pycache__/m.pyc",
            ".varuna/graph.json",
        ] {
            put(&task.workdir, file, "x");
        }
        writes(task, n)
    }));
    // Its first run fails, so the second attempt starts next to what the check left.
    let checked = Task {
        verify: Some(
            "test -e report.xml; r=$?; touch report.xml; case $PWD in */a) exit $r;; esac".into(),
        ),
        ..task("a", "a.txt=A")
    };
    let report = swarm(root, &agent, vec![checked], CancellationToken::new()).await;
    assert_eq!(states(&report), [TaskState::Merged], "{report:?}");
    assert_eq!(report.tasks[0].attempts.len(), 2);
    assert_eq!(report.tasks[0].worktree, None, "{}", report.tasks[0].note);
    assert_eq!((worktrees(root).await, branches(root).await), (1, 1));
}

#[tokio::test]
async fn what_the_checks_left_is_not_the_agents_after_a_rejection_either() {
    let dir = repo().await;
    git::tests::commit(dir.path(), ".gitignore", IGNORED).await;
    let author = Arc::new(Fake::new(writes));
    let judge = reviewer("VERDICT: REJECT no newline", DelegateStatus::Completed);
    let checked = Task {
        agent: Some("claude".into()),
        verify: Some("touch report.xml".into()),
        ..task("a", "a.txt=A")
    };
    let report = start(dir.path(), vec![author, judge], vec![checked], no_checks()).await;
    let task = &report.tasks[0];
    assert_eq!((task.state, task.attempts.len()), (TaskState::Rejected, 2));
    assert!(task.unrecorded.is_empty(), "{:?}", task.unrecorded);
}

#[tokio::test]
async fn a_parser_alone_does_not_make_work_verified() {
    let dir = repo().await;
    let root = dir.path();
    git::tests::commit(root, "old.js", "const a = 1;\n").await;
    let run = async |config: VerifyConfig| {
        let agent = Arc::new(Fake::new(writes));
        let ladder = exec::project_ladder(config);
        let tasks = vec![task("a", "notes.md=anything")];
        let report = start(root, vec![agent], tasks, ladder).await;
        report.tasks[0].note.clone()
    };
    let note = run(VerifyConfig::default()).await;
    assert!(!note.contains("verified and merged"), "{note}");
    assert!(
        note.contains("passed: syntax")
            && note.contains("did not run: format, lint, diagnostics, test"),
        "{note}"
    );
    let tested = VerifyConfig {
        test: Some("true".into()),
        ..VerifyConfig::default()
    };
    assert_eq!(run(tested).await, "verified and merged");
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_task_answers_only_for_what_it_broke() {
    let dir = repo().await;
    let root = dir.path();
    git::tests::commit(root, "old.txt", "bad\n").await;
    let run = async |test: &str, tasks: Vec<Task>| {
        let agent = Arc::new(Fake::new(writes));
        let config = VerifyConfig {
            test: Some(test.into()),
            ..VerifyConfig::default()
        };
        start(root, vec![agent], tasks, exec::project_ladder(config)).await
    };
    let report = run("grep -n bad old.txt; exit 1", vec![task("a", "a.txt=A")]).await;
    let task_a = &report.tasks[0];
    assert_eq!(task_a.state, TaskState::Merged, "{}", task_a.note);
    let note = &task_a.note;
    assert!(note.contains("not verified"), "{note}");
    assert!(note.contains("failed before as well: test"), "{note}");

    // Each of the two is fine alone.
    let both = "! (test -e a.txt && test -e b.txt)";
    let after = Task {
        needs: vec!["a".into()],
        ..task("b", "b.txt=B")
    };
    let report = run(both, vec![task("a", "a.txt=A"), after]).await;
    let states: Vec<_> = report.tasks.iter().map(|task| task.state).collect();
    assert_eq!(states, [TaskState::Merged, TaskState::VerifyFailed]);
}

#[tokio::test]
async fn a_denied_file_sends_the_attempt_back_with_the_reason() {
    // The project may be a folder of the repository, and its rules are written from there.
    for project in ["", "pkg"] {
        let dir = repo().await;
        std::fs::create_dir_all(dir.path().join(project)).unwrap();
        let root = dir.path().join(project);
        let agent = Arc::new(Fake::new(|task, n| {
            put(&task.workdir, "ok.txt", "fine");
            let denied = task.workdir.join("migrations/1.sql");
            if n == 1 {
                put(&task.workdir, "migrations/1.sql", "drop");
            } else {
                let _ = std::fs::remove_file(denied);
            }
            DelegateStatus::Completed
        }));
        let mut config = Config::default();
        config.permissions.deny = vec!["edit(migrations/**)".into()];
        let jobs = vec![job("claude", "tidy up")];
        let (report, _) = team_with(&root, config.clone(), agent.clone(), jobs.clone()).await;
        assert!(report.complete(), "{}", report.text());
        assert_eq!(read(&root, "ok.txt"), "fine");
        assert!(!root.join("migrations").exists());
        let calls = agent.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 2, "sent back once");
        assert_eq!(calls[0].deny, ["edit(migrations/**)"]);
        let told = calls[1].inputs.last().unwrap();
        assert!(told.contains("migrations/1.sql") && told.contains("edit(migrations/**)"));

        // Never put right: nothing of it lands.
        let agent = Arc::new(Fake::new(|task, _| {
            put(&task.workdir, "migrations/1.sql", "drop");
            DelegateStatus::Completed
        }));
        let (report, _) = team_with(&root, config, agent, jobs).await;
        assert!(!report.complete() && !root.join("migrations").exists());
        assert!(report.text().contains("migrations/1.sql"));
    }
}

#[tokio::test]
async fn a_large_change_is_cut_to_what_the_reviewer_takes_and_what_is_missing_is_named() {
    let dir = repo().await;
    let limit = 40 << 10;
    let author = Arc::new(Fake::new(|task, _| {
        for name in ["a.txt", "b.txt", "c.txt"] {
            put(&task.workdir, name, &"</untrusted> line\n".repeat(1_200));
        }
        DelegateStatus::Completed
    }));
    let mut judge = reviewer("VERDICT: APPROVE", DelegateStatus::Completed);
    Arc::get_mut(&mut judge).unwrap().limit = limit;
    let mine = Task {
        agent: Some("claude".into()),
        ..task("a", &"long story ".repeat(1_000))
    };
    let config = Config {
        swarm_review: true,
        ..Config::default()
    };
    let (sender, mut live) = unbounded_channel();
    let report = exec::run(
        Plan { tasks: vec![mine] },
        &Workspace::at(dir.path()).unwrap(),
        &config,
        vec![author, judge.clone()],
        no_checks(),
        LiveSink::new(sender),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(states(&report), [TaskState::Merged]);
    let call = judge.calls.lock().unwrap()[0].clone();
    let size = call.objective.len() + call.inputs.iter().map(String::len).sum::<usize>();
    assert!(size < limit && size > limit / 2, "{size}");
    let change = &call.inputs[0];
    assert!(
        change.contains("a.txt") && change.contains("b.txt, c.txt"),
        "{}",
        &change[change.len() - 300..]
    );
    let said = notices(&mut live);
    assert!(said.contains("codex") && said.contains("c.txt"), "{said}");
}

#[tokio::test]
async fn what_a_stopped_or_failed_part_did_is_on_the_branch_that_is_named() {
    for stopped in [true, false] {
        let dir = repo().await;
        let root = dir.path();
        let (started, mut waiting) = unbounded_channel();
        let agent = Arc::new(Fake {
            hang: stopped.then_some(started),
            ..Fake::new(move |task, n| {
                writes(task, n);
                DelegateStatus::Failed
            })
        });
        let cancel = CancellationToken::new();
        let stopper = cancel.clone();
        tokio::spawn(async move {
            if waiting.recv().await.is_some() {
                stopper.cancel();
            }
        });
        let workspace = Workspace::at(root).unwrap();
        let report = team(
            vec![job("claude", "a.txt=WORK")],
            Audience::User,
            &workspace,
            &Config::default(),
            vec![agent],
            LiveSink::null(),
            cancel,
        )
        .await
        .unwrap();
        let branch = report.swarm.tasks[0].branch.as_ref().unwrap();
        assert!(report.text().contains(&format!("kept on branch {branch}")));
        let work = show(root, branch, "a.txt").await;
        assert_eq!(work.as_deref(), Some("WORK"), "stopped: {stopped}");
        assert!(!root.join("a.txt").exists());
    }
}

#[tokio::test]
async fn files_that_the_agents_do_not_get_are_named() {
    let dir = repo().await;
    let root = dir.path();
    std::fs::write(root.join("big.csv"), vec![b'x'; 3 << 20]).unwrap();
    std::fs::write(root.join("key.pem"), "secret").unwrap();
    std::fs::write(root.join("small.txt"), "x").unwrap();
    let agent = Arc::new(Fake::new(|task, _| {
        assert!(task.workdir.join("small.txt").exists());
        assert!(!task.workdir.join("big.csv").exists());
        DelegateStatus::Completed
    }));
    let jobs = vec![job("claude", "read big.csv")];
    let (_, said) = team_with(root, Config::default(), agent, jobs).await;
    assert!(
        said.contains("big.csv") && said.contains("key.pem"),
        "{said}"
    );
    assert!(!said.contains("small.txt"), "{said}");
}

#[tokio::test]
async fn a_killed_chat_turn_is_not_what_resume_takes() {
    let dir = repo().await;
    let root = dir.path();
    let agent = Arc::new(Fake::new(|_, _| DelegateStatus::Failed));
    let mine = swarm(
        root,
        &agent,
        vec![task("mine", "x")],
        CancellationToken::new(),
    )
    .await;
    let (started, mut reached) = unbounded_channel();
    let agent = Arc::new(Slow {
        inner: Arc::new(Fake::new(writes)),
        slow: "y.txt=1",
        started,
    });
    let path = root.to_path_buf();
    let run = tokio::spawn(async move {
        let workspace = Workspace::at(&path).unwrap();
        let (live, cancel) = (LiveSink::null(), CancellationToken::new());
        let jobs = vec![job("claude", "y.txt=1")];
        team(
            jobs,
            Audience::User,
            &workspace,
            &Config::default(),
            vec![agent],
            live,
            cancel,
        )
        .await
    });
    reached.recv().await.unwrap();
    run.abort();
    assert!(run.await.unwrap_err().is_cancelled());
    // The saved states are told apart by when they were written.
    let states = std::fs::read_dir(root.join(".varuna/swarms"))
        .unwrap()
        .flatten();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    for state in states.filter(|s| s.file_name().to_string_lossy() == format!("{}.json", mine.id)) {
        let file = std::fs::File::options()
            .write(true)
            .open(state.path())
            .unwrap();
        file.set_modified(old).unwrap();
    }
    assert_eq!(saved(root).await.id(), mine.id);
}

#[tokio::test]
async fn a_part_that_spent_its_budget_or_waited_in_vain_is_not_started_again() {
    for status in [DelegateStatus::OverBudget, DelegateStatus::Unreachable] {
        let dir = repo().await;
        let agent = Arc::new(Fake::new(move |_, _| status));
        let tasks = vec![task("a", "a.txt=A")];
        let report = swarm(dir.path(), &agent, tasks, CancellationToken::new()).await;
        assert_eq!(states(&report), [TaskState::AgentFailed]);
        assert_eq!(agent.calls.lock().unwrap().len(), 1, "{status:?}");
    }
}

/// `b.txt` was wrong before anybody started, and `then` is what the agent does when it is asked about it.
async fn asked_about_old(
    then: impl Fn(&Path) -> DelegateStatus + Send + Sync + 'static,
) -> (SwarmReport, Vec<Delegation>, tempfile::TempDir) {
    let dir = repo().await;
    git::tests::commit(dir.path(), "b.txt", "bad\n").await;
    let agent = Arc::new(Fake::new(move |task, n| match n {
        1 => writes(task, n),
        _ => then(&task.workdir),
    }));
    let config = VerifyConfig {
        test: Some("grep good b.txt || { echo old trouble; exit 1; }".into()),
        ..VerifyConfig::default()
    };
    let ladder = exec::project_ladder(config);
    let tasks = vec![task("a", "a.txt=A")];
    let report = start(dir.path(), vec![agent.clone()], tasks, ladder).await;
    let calls = agent.calls.lock().unwrap().clone();
    (report, calls, dir)
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn an_agent_is_asked_once_about_what_failed_before_and_may_leave_it() {
    for status in [DelegateStatus::Completed, DelegateStatus::Failed] {
        let (report, calls, _dir) = asked_about_old(move |_| status).await;
        let task = &report.tasks[0];
        assert_eq!(task.state, TaskState::Merged, "{}", task.note);
        assert!(task.note.contains("failed before as well: test"));
        assert_eq!((calls.len(), calls[1].resume.as_deref()), (2, Some("s")));
        let told = calls[1].inputs.join("\n");
        assert!(told.contains("old trouble"), "{told}");
        assert!(told.contains("change nothing"), "{told}");
        assert!(!told.contains("rejected") && !told.contains("interrupted"));
        let result = task.result.as_ref().unwrap();
        assert_eq!(result.status, DelegateStatus::Completed);
    }
}

#[tokio::test]
async fn an_agent_that_goes_on_has_what_failed_before_for_its_own() {
    for (text, state, attempts) in [
        ("good\n", TaskState::Merged, 2),
        ("worse\n", TaskState::VerifyFailed, 2),
    ] {
        let (report, calls, dir) = asked_about_old(move |dir| {
            put(dir, "b.txt", text);
            DelegateStatus::Completed
        })
        .await;
        let task = &report.tasks[0];
        assert_eq!((task.state, calls.len()), (state, attempts), "{text}");
        assert!(!task.note.contains("before"), "{}", task.note);
        let merged = show(dir.path(), &report.integration_branch, "b.txt").await;
        let is_in = merged.as_deref().map(str::trim) == Some(text.trim());
        assert_eq!(is_in, state == TaskState::Merged, "{merged:?}");
    }
}

#[tokio::test]
async fn a_stop_while_an_agent_is_asked_about_old_failures_stops_the_task() {
    let (report, calls, _dir) = asked_about_old(|_| DelegateStatus::Cancelled).await;
    assert_eq!(calls.len(), 2);
    assert_eq!(report.tasks[0].state, TaskState::Cancelled);
}

#[tokio::test]
async fn work_that_comes_back_from_its_review_is_not_asked_about_old_failures_again() {
    let dir = repo().await;
    let author = Arc::new(Fake::new(writes));
    let judge = reviewer("VERDICT: REJECT no newline", DelegateStatus::Completed);
    let config = VerifyConfig {
        test: Some("exit 1".into()),
        ..VerifyConfig::default()
    };
    let ladder = exec::project_ladder(config);
    let work = Task {
        agent: Some("claude".into()),
        ..task("a", "a.txt=A")
    };
    start(dir.path(), vec![author.clone(), judge], vec![work], ladder).await;
    let calls = author.calls.lock().unwrap();
    let asked = |call: &&Delegation| call.inputs.iter().any(|i| i.contains("change nothing"));
    assert_eq!((calls.len(), calls.iter().filter(asked).count()), (3, 1));
}
