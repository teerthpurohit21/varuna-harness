//! A team in a folder that is no git repository.

use super::*;
use crate::permissions::checkpoint;
use crate::workspace::real_path;

/// A project without git, with line ends that must stay, a private file and an ignored one.
fn plain() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in [
        ("a.txt", "one\r\ntwo\r\n"),
        (".gitignore", "out/\n"),
        (".env", "KEY=1"),
    ] {
        std::fs::write(dir.path().join(name), text).unwrap();
    }
    std::fs::create_dir(dir.path().join("out")).unwrap();
    std::fs::write(dir.path().join("out/built"), "x").unwrap();
    dir
}

/// What is left of the run.
fn left(root: &Path) -> Vec<String> {
    let runs = std::fs::read_dir(root.join(".varuna/worktrees"));
    let runs = runs.into_iter().flatten().flatten();
    let all = runs.flat_map(|run| std::fs::read_dir(run.path()).unwrap().flatten());
    let mut names: Vec<String> = all
        .map(|entry| entry.file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn runs(root: &Path) -> usize {
    std::fs::read_dir(root.join(".varuna/worktrees")).map_or(0, Iterator::count)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_team_works_in_a_folder_without_git_and_leaves_nothing_else_there() {
    let dir = plain();
    let root = dir.path();
    let (claude, codex) = pair();
    let jobs = vec![
        job("claude", "b.txt=B"),
        job("codex", "a.txt=one\r\nTWO\r\n"),
    ];
    let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
    let report = heard_team(
        root,
        vec![claude.clone(), codex],
        jobs,
        LiveSink::new(sender),
    )
    .await;

    assert!(report.complete(), "{report:?}");
    assert_eq!(
        read(root, "a.txt") + &read(root, "b.txt"),
        "one\r\nTWO\r\nB"
    );
    assert_eq!(report.landed, [Path::new("a.txt"), Path::new("b.txt")]);
    assert_eq!(read(root, ".env") + &read(root, "out/built"), "KEY=1x");
    assert!(!root.join(".git").exists());
    assert_eq!(runs(root), 0, "{:?}", left(root));
    assert!(report.change.is_some(), "undo knows of it");
    let outside: Vec<_> = report.swarm.tasks.iter().map(|t| &t.outside).collect();
    assert!(outside.iter().all(|files| files.is_empty()), "{outside:?}");
    let workdir = claude.calls.lock().unwrap()[0].workdir.clone();
    assert!(!workdir.exists() && workdir.starts_with(real_path(root).unwrap()));

    let mut notices = String::new();
    while let Ok(event) = events.try_recv() {
        if let LiveEvent::Notice { text } = event {
            notices += &text;
        }
    }
    assert_eq!(
        notices,
        "The agents do not get these files as they are now: .env (it may hold credentials)"
    );
}

#[tokio::test]
async fn each_gets_the_files_as_they_are_now_without_what_is_private_ignored_or_large() {
    let dir = plain();
    let root = dir.path();
    std::fs::write(root.join("large"), vec![b'x'; (2 << 20) + 1]).unwrap();
    let agent = Arc::new(Fake::new(|task, _| {
        let at = &task.workdir;
        assert_eq!(read(at, "a.txt"), "one\r\ntwo\r\n");
        for absent in [".env", "out", "large", ".varuna"] {
            assert!(!at.join(absent).exists(), "{absent}");
        }
        // It makes a private file of its own. The user has one there.
        std::fs::write(at.join(".env"), "KEY=2").unwrap();
        writes(task, 1)
    }));
    let report = run_team(root, vec![agent], vec![job("claude", "b.txt=B")]).await;
    assert_eq!(read(root, "b.txt") + &read(root, ".env"), "BKEY=1");
    assert!(
        report.answers[0].1.contains("NOT in your files"),
        "{report:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_collides_is_kept_in_a_folder_that_is_named() {
    let dir = plain();
    let root = dir.path();
    let (claude, codex) = pair();
    let jobs = vec![job("claude", "b.txt=mine"), job("codex", "b.txt=no, mine")];
    let report = run_team(root, vec![claude, codex], jobs).await;
    assert!(!report.complete());
    let landed = read(root, "b.txt");
    let (kept, lost) = match landed.as_str() {
        "mine" => ("codex", "no, mine"),
        "no, mine" => ("claude", "mine"),
        other => panic!("{other}"),
    };
    let text = report.text();
    assert!(text.contains("merge conflict in b.txt"), "{text}");
    assert!(
        !text.contains("branch") && !text.contains("merge varuna"),
        "{text}"
    );
    let copy = text.split("What it did is kept in ").nth(1).unwrap();
    let copy = Path::new(copy.split(".\n").next().unwrap().trim_end_matches('.'));
    assert!(copy.ends_with(kept), "{text}");
    assert_eq!(read(copy, "b.txt"), lost);
    // Its history needs the repository beside it.
    assert_eq!(left(root), ["_own", kept]);
    assert!(git::run(copy, &["log", "-1"]).await.is_ok());
}

#[tokio::test]
async fn work_that_no_longer_fits_is_laid_out_in_a_folder() {
    let dir = plain();
    let root = real_path(dir.path()).unwrap();
    let users = root.join("a.txt");
    let agent = Arc::new(Fake::new(move |task, _| {
        std::fs::write(task.workdir.join("a.txt"), "agent\n").unwrap();
        std::fs::write(task.workdir.join("b.txt"), "agent\n").unwrap();
        std::fs::write(&users, "typed meanwhile\n").unwrap();
        DelegateStatus::Completed
    }));
    let report = run_team(&root, vec![agent], vec![job("claude", "edit it")]).await;
    assert!(!report.complete() && report.landed.is_empty(), "{report:?}");
    assert_eq!(read(&root, "a.txt"), "typed meanwhile\n");
    assert!(!root.join("b.txt").exists(), "all or nothing");
    let kept = report.kept.unwrap();
    let runs = root.join(".varuna").join("worktrees");
    let finished = runs.join(&report.swarm.id).join("finished");
    assert!(
        kept.contains(&format!("It is in {}.", finished.display())),
        "{kept}"
    );
    assert!(kept.contains("patch failed: a.txt"), "{kept}");
    assert_eq!(
        read(&finished, "a.txt") + &read(&finished, "b.txt"),
        "agent\nagent\n"
    );
}

#[tokio::test]
async fn a_change_outside_its_copy_is_noticed_without_git_too() {
    let dir = plain();
    let root = dir.path().to_path_buf();
    let users = root.join("a.txt");
    let agent = Arc::new(Fake::new(move |task, _| {
        std::fs::write(&users, "from outside").unwrap();
        writes(task, 1)
    }));
    let report = run_team(&root, vec![agent], vec![job("claude", "b.txt=B")]).await;
    assert_eq!(report.swarm.tasks[0].outside, ["a.txt"]);
}

/// Its git works on a repository that is not the one with the history.
#[tokio::test]
async fn no_git_of_an_agent_reaches_the_undo_store() {
    let dir = plain();
    let root = dir.path();
    let workspace = Workspace::at(root).unwrap();
    let first = checkpoint::create(&workspace, "first", "unknown")
        .await
        .unwrap();
    let agent = Arc::new(Fake::new(|task, _| {
        let script = "git checkout -q -b mine; echo B > b.txt; git add -A; \
            git -c user.name=x -c user.email=x@example.com commit -qm mine; \
            git reflog expire --expire=now --all; git gc -q --prune=now; git branch -D varuna/x; true";
        let mut shell = std::process::Command::new("sh");
        let done = shell
            .args(["-c", script])
            .current_dir(&task.workdir)
            .status();
        assert!(done.unwrap().success());
        DelegateStatus::Completed
    }));
    let report = run_team(root, vec![agent], vec![job("claude", "x")]).await;
    assert!(report.complete(), "{report:?}");
    assert_eq!(read(root, "b.txt"), "B\n");
    let known = checkpoint::list(&workspace).await.unwrap();
    assert!(known.iter().any(|point| point.id == first.id));
    let before = report.change.unwrap().before;
    checkpoint::restore(&workspace, &before).await.unwrap();
    assert!(!root.join("b.txt").exists());
}

#[tokio::test]
async fn a_stopped_team_leaves_no_repository() {
    let dir = plain();
    let root = dir.path();
    let (started, mut waits) = tokio::sync::mpsc::unbounded_channel();
    let agent = Arc::new(Fake {
        hang: Some(started),
        ..Fake::new(|_, _| DelegateStatus::Completed)
    });
    let workspace = Workspace::at(root).unwrap();
    let cancel = CancellationToken::new();
    let config = Config::default();
    let team = team(
        vec![job("claude", "x")],
        Audience::User,
        &workspace,
        &config,
        vec![agent as Arc<dyn AgentBackend>],
        LiveSink::null(),
        cancel.clone(),
    );
    let stop = async {
        waits.recv().await;
        cancel.cancel();
    };
    let (report, ()) = tokio::join!(team, stop);
    assert!(!report.unwrap().complete());
    assert_eq!(runs(root), 0, "{:?}", left(root));
}

#[tokio::test]
async fn a_folder_that_is_too_wide_is_not_copied() {
    let wide = Workspace::at("/").unwrap();
    let error = can_copy(&wide).await.unwrap_err().to_string();
    let root = wide.root().display();
    assert!(
        error.contains(&format!("{root} is too wide for that")),
        "{error}"
    );
}
