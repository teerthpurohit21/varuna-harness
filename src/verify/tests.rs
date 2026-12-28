use std::path::Path;

use super::detect::{Kind, jobs, projects};
use super::*;

fn write(root: &Path, name: &str, text: &str) {
    let path = root.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn ladder(dir: &tempfile::TempDir, config: VerifyConfig) -> Ladder {
    Ladder::new(Workspace::at(dir.path()).unwrap(), config)
}

fn cmd(line: &str) -> Option<String> {
    Some(line.to_string())
}

async fn test_status(line: &str, timeout: u64) -> Evidence {
    let dir = tempfile::tempdir().unwrap();
    let config = VerifyConfig {
        test: cmd(line),
        timeout_secs: Some(timeout),
        ..Default::default()
    };
    let mut evidence = ladder(&dir, config)
        .tests(&[], &CancellationToken::new())
        .await;
    assert_eq!(evidence.len(), 1);
    evidence.remove(0)
}

#[tokio::test]
async fn statuses_never_turn_into_a_false_pass() {
    let passed = test_status("echo ok", 30).await;
    assert_eq!((passed.status, passed.exit_code), (Status::Passed, Some(0)));
    let json = serde_json::to_string(&passed).unwrap();
    assert_eq!(serde_json::from_str::<Evidence>(&json).unwrap(), passed);

    assert_eq!(test_status("exit 3", 30).await.status, Status::Failed);
    assert_eq!(
        test_status("definitely-not-a-tool-xyz", 30).await.status,
        Status::Unavailable
    );
    let killed = test_status("kill -TERM $$", 30).await;
    let expected = if cfg!(windows) {
        (Status::Failed, None)
    } else {
        (Status::Signalled, Some(15))
    };
    assert_eq!((killed.status, killed.signal), expected);
    let slow = test_status("sleep 30", 1).await;
    assert_eq!(slow.status, Status::TimedOut);
    assert!(slow.duration_ms < 10_000);
    assert_eq!(
        test_status("true # pytest; exit 5", 30).await.status,
        Status::Passed
    );
}

#[tokio::test]
async fn a_failing_run_is_a_failure_unless_nothing_ran() {
    let none = "No test files found, exiting with code 1";
    for (line, expected) in [
        ("echo 'No tests found'; exit 1", Status::Failed),
        (
            "echo 'packages/a: No test files found, exiting with code 0'; echo 'packages/b: 3 failed'; exit 1",
            Status::Failed,
        ),
        (
            "echo 'Expected: \"No tests found, exiting with code 1\"'; exit 1",
            Status::Failed,
        ),
        (
            "echo \"assert: 'claude' is not installed\"; echo '1 failed'; exit 1",
            Status::Failed,
        ),
        (
            "echo \"error: 'x' is not installed for the toolchain\"; exit 1",
            Status::Failed,
        ),
        ("echo 'error: no such command: x'; exit 1", Status::Failed),
        ("echo pytest; exit 5", Status::Failed),
        (
            &format!("echo ' 12 passed (12)'; echo '{none}'; exit 1"),
            Status::Failed,
        ),
        // The runner itself says that it found nothing, and that this is why it failed.
        (&format!("echo; echo ' {none}'; exit 1"), Status::Skipped),
        // Without a failure the question is only whether anything ran.
        ("echo 'packages/a: No test files found'", Status::Skipped),
        (
            "echo 'packages/a: No test files found'; echo '40 passed'",
            Status::Passed,
        ),
        ("echo '# tests 0'", Status::Skipped),
        ("echo '# tests 0'; echo '# tests 7'", Status::Passed),
    ] {
        assert_eq!(test_status(line, 30).await.status, expected, "{line}");
    }
}

// A script stands for the program, so no real one is started.
#[cfg(unix)]
#[tokio::test]
async fn what_the_program_itself_says_is_believed() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let run = async |name: &str, script: &str, line: &str| {
        let program = dir.path().join(name);
        std::fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let config = VerifyConfig {
            test: cmd(line),
            ..Default::default()
        };
        let ladder = ladder(&dir, config);
        let evidence = ladder.tests(&[], &CancellationToken::new()).await;
        evidence[0].status
    };
    assert_eq!(
        run("pytest", "exit 5", "./pytest -q").await,
        Status::Skipped
    );
    let line = "cd . && ./pytest -q";
    assert_eq!(run("pytest", "exit 5", line).await, Status::Skipped);
    let line = "false; ./pytest";
    assert_eq!(run("pytest", "exit 5", line).await, Status::Failed);
    let missing = "echo \"error: 'cargo-nope' is not installed for the toolchain 'x'\" >&2; exit 1";
    assert_eq!(
        run("cargo", missing, "./cargo nope").await,
        Status::Unavailable
    );
    let missing = "echo 'error: no such command: `nope`' >&2; exit 101";
    assert_eq!(
        run("cargo", missing, "./cargo nope").await,
        Status::Unavailable
    );
    let failed = "echo 'running 1 test'; echo 'error: no such command: `nope`'; exit 101";
    assert_eq!(run("cargo", failed, "./cargo test").await, Status::Failed);
}

#[tokio::test]
async fn a_straggler_grandchild_is_killed_and_does_not_hang_the_run() {
    let evidence = test_status("sleep 30 & echo $!", 30).await;
    assert_eq!(evidence.status, Status::Passed);
    assert!(evidence.duration_ms < 10_000);
    // The kernel finishes a killed process after the signal is sent.
    crate::extend::eventually(|| crate::extend::process_gone(&evidence.output)).await;
}

#[tokio::test]
async fn cancel_is_not_a_pass() {
    let dir = tempfile::tempdir().unwrap();
    let config = VerifyConfig {
        test: cmd("echo > started; sleep 30"),
        ..Default::default()
    };
    let ladder = ladder(&dir, config);
    let cancel = CancellationToken::new();
    let started = dir.path().join("started");
    let canceller = async {
        let start = async {
            while !started.exists() {
                tokio::task::yield_now().await;
            }
        };
        let limit = std::time::Duration::from_secs(20);
        let in_time = tokio::time::timeout(limit, start).await;
        cancel.cancel();
        in_time.expect("the check starts");
    };
    let (evidence, ()) = tokio::join!(ladder.tests(&[], &cancel), canceller);
    assert_eq!(evidence[0].status, Status::Inconclusive);
    assert_ne!(verdict(&ladder.tests(&[], &cancel).await), Status::Passed);
}

#[tokio::test]
async fn after_edit_stops_at_failure_but_not_for_format() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "a.py", "x = 1\n");
    let config = VerifyConfig {
        format: cmd("exit 1"),
        lint: cmd("exit 1"),
        check: cmd("echo never"),
        ..Default::default()
    };
    let changed = [PathBuf::from("a.py")];
    let evidence = ladder(&dir, config.clone())
        .after_edit(&changed, &CancellationToken::new())
        .await;
    let seen: Vec<_> = evidence.iter().map(|e| (e.rung, e.status)).collect();
    assert_eq!(
        seen,
        [
            (Rung::Syntax, Status::Passed),
            (Rung::Format, Status::Failed),
            (Rung::Lint, Status::Failed)
        ]
    );

    write(dir.path(), "a.py", "def a(:\n");
    let evidence = ladder(&dir, config)
        .after_edit(&changed, &CancellationToken::new())
        .await;
    assert_eq!(evidence.len(), 1);
    assert_eq!(
        (evidence[0].rung, evidence[0].status),
        (Rung::Syntax, Status::Failed)
    );
    assert!(
        evidence[0].output.starts_with("a.py:1:"),
        "{}",
        evidence[0].output
    );
}

#[tokio::test]
async fn no_project_means_skipped_and_long_output_leads_with_errors() {
    let dir = tempfile::tempdir().unwrap();
    let evidence = ladder(&dir, VerifyConfig::default())
        .full(&CancellationToken::new())
        .await;
    assert!(
        evidence.iter().all(|e| e.status == Status::Skipped),
        "{evidence:?}"
    );
    assert_eq!(verdict(&evidence), Status::Skipped);

    let long = test_status("echo 'error: boom'; seq 1 100000; exit 1", 30).await;
    assert!(
        long.output.starts_with("error: boom"),
        "{}",
        &long.output[..40]
    );
    assert!(long.output.len() < 9000 && long.output.trim_end().ends_with("100000"));
}

#[test]
fn detects_the_nearest_manifest_and_its_commands() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "Cargo.toml", "");
    write(
        root,
        "web/package.json",
        r#"{"scripts":{"lint":"eslint .","test":"vitest run"},"devDependencies":{"typescript":"5"}}"#,
    );
    write(root, "pnpm-lock.yaml", "");
    write(root, "py/pyproject.toml", "");
    write(root, "py/tests/test_a.py", "");
    write(root, "go/go.mod", "");
    write(root, "go/pkg/a.go", "");

    let line = |file: &str, rung| -> Vec<String> {
        projects(root, &[PathBuf::from(file)])
            .iter()
            .flat_map(|((k, d), f)| jobs(root, *k, d, f, rung))
            .map(|j| j.command())
            .collect()
    };
    assert_eq!(
        line("src/lib.rs", Rung::Lint),
        ["cargo clippy --all-targets"]
    );
    assert_eq!(line("web/src/a.ts", Rung::Lint), ["pnpm run lint"]);
    assert_eq!(line("web/src/a.ts", Rung::Test), ["pnpm run test"]);
    assert_eq!(line("web/src/a.ts", Rung::Diagnostics), ["tsc --noEmit"]);
    assert!(line("web/src/a.ts", Rung::Format).is_empty());
    assert!(line("py/tests/test_a.py", Rung::Test)[0].ends_with("pytest tests/test_a.py"));
    assert!(line("py/app.py", Rung::Test)[0].ends_with("pytest"));
    assert_eq!(line("go/pkg/a.go", Rung::Test), ["go test ./pkg"]);
    assert_eq!(line("go/go.mod", Rung::Test), ["go test ./..."]);
    // A whole run covers what the root's own tool does not: other kinds, but no member crates.
    write(root, "member/Cargo.toml", "");
    write(root, "scripts/requirements.txt", "");
    let all = projects(root, &[]);
    let all: Vec<_> = all
        .keys()
        .map(|(kind, dir)| (*kind, dir.strip_prefix(root).unwrap()))
        .collect();
    assert_eq!(
        all,
        [
            (Kind::Cargo, Path::new("")),
            (Kind::Node, Path::new("web")),
            (Kind::Python, Path::new("py")),
            (Kind::Go, Path::new("go")),
        ]
    );
}

#[tokio::test]
async fn a_project_without_a_command_is_named() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "web/package.json",
        r#"{"scripts":{"test":"exit 0"}}"#,
    );
    write(dir.path(), "api/package.json", "{}");
    let evidence = ladder(&dir, VerifyConfig::default())
        .tests(
            &[PathBuf::from("api/a.ts"), PathBuf::from("web/a.ts")],
            &CancellationToken::new(),
        )
        .await;
    let skipped: Vec<_> = evidence
        .iter()
        .filter(|e| e.status == Status::Skipped)
        .collect();
    assert_eq!((evidence.len(), skipped.len()), (2, 1));
    assert!(skipped[0].output.contains("api"), "{}", skipped[0].output);
}

#[test]
fn verdict_needs_a_real_pass() {
    let job = |status| {
        Job {
            rung: Rung::Test,
            argv: vec![],
            dir: PathBuf::new(),
            scope: vec![],
            output_fails: false,
        }
        .evidence(status, "")
    };
    assert_eq!(
        verdict(&[job(Status::Passed), job(Status::Unavailable)]),
        Status::Inconclusive
    );
    assert_eq!(
        verdict(&[job(Status::Passed), job(Status::Skipped)]),
        Status::Passed
    );
    // The change may be what makes it hang or crash.
    for status in [Status::TimedOut, Status::Signalled] {
        assert_eq!(verdict(&[job(Status::Passed), job(status)]), Status::Failed);
    }
}
