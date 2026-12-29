//! A failure is only called old when that is certain, and finding it out changes nothing.

use std::path::{Path, PathBuf};

use tokio_util::sync::CancellationToken;

use super::*;
use crate::permissions::checkpoint;
use crate::protocol::LiveSink;
use crate::workspace::{can_link, symlink};

struct Project {
    dir: tempfile::TempDir,
    root: PathBuf,
    ladder: Ladder,
    before: Before,
}

impl Project {
    /// With this as its test, and `kept/`, `dist/`, `node_modules/` and `*cache/` in no snapshot.
    fn new(test: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir(&root).unwrap();
        let workspace = Workspace::at(&root).unwrap();
        let config = VerifyConfig {
            test: Some(test.into()),
            timeout_secs: Some(20),
            ..Default::default()
        };
        let project = Self {
            root: workspace.root().to_path_buf(),
            ladder: Ladder::new(workspace.clone(), config),
            before: Before::new(workspace, LiveSink::null()),
            dir,
        };
        project.put(".gitignore", "kept/\ndist/\nnode_modules/\n*cache/\n");
        project
    }

    /// `name` begins in the folder that the project is in.
    fn put_outside(&self, name: &str, text: &str) {
        let path = self.dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn put(&self, name: &str, text: &str) {
        self.put_outside(&format!("project/{name}"), text);
    }

    fn text(&self, name: &str) -> String {
        std::fs::read_to_string(self.root.join(name)).unwrap()
    }

    async fn start(&mut self) {
        let point = checkpoint::create(self.ladder.workspace(), "now", "unknown").await;
        let id = point.unwrap().id;
        self.before.start(Some(&id), History::default()).await;
    }

    /// What this checker says of everything.
    async fn lint(&mut self, checker: &str) -> Evidence {
        self.ladder.config.lint = Some(checker.into());
        let cancel = CancellationToken::new();
        let before = Some(&mut self.before);
        self.ladder
            .rung(Rung::Lint, &[], before, &cancel)
            .await
            .remove(0)
    }

    async fn test(&mut self) -> Evidence {
        let cancel = CancellationToken::new();
        let before = Some(&mut self.before);
        self.ladder.tests(&[], before, &cancel).await.remove(0)
    }

    /// What the program says of a test that runs on `old` before and on `new` after the change.
    async fn after(&mut self, file: &str, old: &str, new: &str) -> Evidence {
        self.put(file, old);
        self.start().await;
        self.put(file, new);
        self.test().await
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_folder_that_is_only_called_a_cache_is_there_for_the_earlier_files() {
    let test = "cat fixture_cache/x && grep good a.txt || { echo 'not ok 1 - a'; exit 1; }";
    let mut project = Project::new(test);
    project.put("fixture_cache/x", "data\n");
    let test = project.after("a.txt", "good\n", "broken\n").await;
    assert_eq!(test.status, Status::Failed, "{}", test.output);
}

#[tokio::test]
async fn a_check_that_needs_something_beside_the_project_is_unclear() {
    for test in [
        "test -f ../beside/f && grep -q good a.txt",
        "cat ../beside/f && grep good a.txt || { echo 'error: it is broken'; exit 1; }",
        "ls ../beside/f >found 2>&1; grep good a.txt || { echo 'error: it is broken'; exit 1; }",
    ] {
        let mut project = Project::new(test);
        project.put_outside("beside/f", "f\n");
        let said = project.after("a.txt", "good\n", "broken\n").await;
        assert_ne!(said.status, Status::FailedBefore, "{test}: {}", said.output);
    }
}

#[tokio::test]
async fn a_check_that_goes_to_the_project_by_its_full_path_is_unclear() {
    let mut project = Project::new("");
    let root = project.root.display().to_string();
    for test in [
        format!("cd '{root}' && grep -n good a.txt"),
        format!("cd '{root}' && grep good a.txt || {{ echo 'error: it is broken'; exit 1; }}"),
        format!("test ! -e '{root}/b.txt' || {{ echo 'error: it is broken'; exit 1; }}"),
        "sh check.sh".to_owned(),
    ] {
        project.put(
            "check.sh",
            &format!("test ! -e '{root}/b.txt' || {{ echo 'error: b'; exit 1; }}\n"),
        );
        project.ladder.config.test = Some(test.clone());
        project.put("a.txt", "good\n");
        // The file may be left from the round before.
        let _ = std::fs::remove_file(project.root.join("b.txt"));
        project.start().await;
        project.put("a.txt", "broken\n");
        project.put("b.txt", "new\n");
        let said = project.test().await;
        assert_ne!(said.status, Status::FailedBefore, "{test}: {}", said.output);
    }
}

#[tokio::test]
async fn a_check_that_reaches_the_present_files_in_a_hidden_way_is_unclear() {
    let mut project = Project::new("");
    let root = project.root.display().to_string();
    project.put_outside("where", &root);
    let place = project.dir.path().join("where");
    let test = format!(
        "cd \"$(cat '{}')\"; grep good a.txt || {{ echo 'error: it is broken'; exit 1; }}",
        place.display()
    );
    project.ladder.config.test = Some(test);
    let test = project.after("a.txt", "good\n", "broken\n").await;
    assert_ne!(test.status, Status::FailedBefore, "{}", test.output);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn another_reason_or_more_failures_are_not_the_old_ones() {
    let minitest = "n=0; for name in $(cat a.txt); do n=$((n+1)); printf '  %s) Failure:\\nTestCart#test_%s [t.rb:6]:\\nExpected: 3\\n' $n $name; done; echo \"3 runs, $n failures\"; exit 1";
    for (test, old, new) in [
        (
            "echo 'not ok 1 - cart'; echo '  ---'; echo \"  error: '$(cat a.txt)'\"; echo '  ...'; exit 1",
            "f gives 1",
            "g is gone",
        ),
        ("echo $(cat a.txt) problems with the lamp; exit 1", "1", "4"),
        (minitest, "sum", "sum tax total"),
    ] {
        let mut project = Project::new(test);
        let said = project.after("a.txt", old, new).await;
        assert_ne!(said.status, Status::FailedBefore, "{test}: {}", said.output);

        let said = project.after("a.txt", new, new).await;
        assert_eq!(said.status, Status::FailedBefore, "{test}: {}", said.output);
    }
}

/// The complaint that all this began with.
#[cfg(unix)]
#[tokio::test]
async fn old_type_errors_are_not_blamed_on_a_new_page() {
    use std::os::unix::fs::PermissionsExt;
    // Found by itself, which names the program by its full path, and as somebody would write it.
    for written in [None, Some("node_modules/.bin/tsc")] {
        let mut project = Project::new("");
        project.ladder.config.check = written.map(str::to_owned);
        project.put(
            "package.json",
            r#"{"devDependencies": {"typescript": "5"}}"#,
        );
        project.put("tsconfig.json", "{}");
        project.put("src/app.ts", "x;\n");
        let tsc = "#!/bin/sh\ncat src/errors\necho\necho \"Found 2 errors in 1 file.\"\nexit 2\n";
        project.put("node_modules/.bin/tsc", tsc);
        project.put(
            "src/errors",
            "src/app.ts(3,7): error TS2322: Type 'string' is not assignable to type 'number'.\nsrc/app.ts(9,1): error TS2304: Cannot find name 'x'.\n",
        );
        let program = project.root.join("node_modules/.bin/tsc");
        std::fs::set_permissions(program, std::fs::Permissions::from_mode(0o755)).unwrap();
        project.start().await;
        project.put("page.html", "<h1>Hello</h1>\n");
        let changed = [PathBuf::from("page.html")];
        let cancel = CancellationToken::new();
        let before = Some(&mut project.before);
        let evidence = project.ladder.after_edit(&changed, before, &cancel).await;
        let types = evidence.iter().find(|e| e.rung == Rung::Diagnostics);
        let types = types.unwrap();
        assert_eq!(types.status, Status::FailedBefore, "{}", types.output);
        assert!(
            types.output.starts_with("2 problems, all there"),
            "{}",
            types.output
        );
    }
}

/// As a script `node build.js && node --test` does.
const BUILDS_FIRST: &str = "mkdir -p dist node_modules/.client
cat a.txt > node_modules/.client/index.js
cat a.txt > dist/app.js
grep good dist/app.js || { echo 'not ok 1 - app'; echo '  error: not good'; exit 1; }
";

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn what_a_check_builds_from_the_earlier_files_stays_out_of_the_project() {
    let mut project = Project::new("sh build.sh");
    project.put("build.sh", BUILDS_FIRST);
    project.put("node_modules/.client/index.js", "good\n");
    project.put("node_modules/big/data", &"x".repeat(21 << 20));
    project.put("dist/app.js", "good\n");
    let test = project.after("a.txt", "good\n", "broken\n").await;
    assert_eq!(test.status, Status::Failed, "{}", test.output);
    assert_eq!(project.text("node_modules/.client/index.js"), "broken\n");
    assert_eq!(project.text("dist/app.js"), "broken\n");

    // The same with an old failure, which is still found to be one.
    let test = project.after("b.txt", "1\n", "2\n").await;
    assert_eq!(test.status, Status::FailedBefore, "{}", test.output);
}

#[tokio::test]
async fn a_check_cannot_write_into_the_project_by_any_way() {
    if !can_link() {
        return;
    }
    let mut project = Project::new("");
    let root = project.root.display().to_string();
    project.put_outside("where", &root);
    let place = project.dir.path().join("where");
    let test = format!(
        "for file in \"$(cat '{}')/kept/x\" .env out/y; do
            case $PWD in */varuna-before-*) echo written >> \"$file\";; esac
        done 2>/dev/null; echo 'error: always'; exit 1",
        place.display()
    );
    project.ladder.config.test = Some(test);
    project.put("kept/x", "mine");
    project.put(".env", "KEY=1");
    project.put_outside("elsewhere/y", "mine");
    symlink(
        project.dir.path().join("elsewhere"),
        project.root.join("out"),
    )
    .unwrap();
    project.after("a.txt", "1\n", "2\n").await;
    assert_eq!(project.text("kept/x"), "mine");
    assert_eq!(project.text(".env"), "KEY=1");
    assert_eq!(project.text("out/y"), "mine");
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn nothing_is_put_or_removed_behind_a_link_in_the_copy() {
    if !can_link() {
        return;
    }
    let mut project = Project::new("cat a.txt; echo 'error: always'; exit 1");
    project.put(".gitignore", "*.dat\nempty/\n");
    project.put("a.txt", "1\n");
    let target = project.dir.path().join("target");
    project.put_outside("target/theirs", "theirs");
    std::fs::create_dir(target.join("empty")).unwrap();
    symlink(&target, project.root.join("cfg")).unwrap();
    project.start().await;
    std::fs::remove_file(project.root.join("cfg")).unwrap();
    project.put("cfg/new.dat", "new");
    project.put("cfg/empty/x", "x");
    project.put("a.txt", "2\n");
    project.test().await;
    let mut left: Vec<_> = target
        .read_dir()
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    left.sort();
    assert_eq!(left, ["empty", "theirs"]);
}

#[tokio::test]
async fn what_the_change_removed_from_an_ignored_folder_is_not_an_old_failure() {
    let test = "for part in a b; do cat kept/$part || { echo \"error: no $part\"; exit 1; }; done";
    let mut project = Project::new(test);
    project.put("kept/a", "a");
    project.put("kept/b", "b");
    project.start().await;
    std::fs::remove_file(project.root.join("kept/b")).unwrap();
    let said = project.test().await;
    assert_ne!(said.status, Status::FailedBefore, "{}", said.output);
    assert!(said.output.contains("kept/b"), "{}", said.output);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn output_that_only_differs_in_times_places_and_order_is_the_same_failure() {
    let test = "for word in $(ls order); do echo \"error: $word\"; done; echo \"ran in $(date +%N)ms at $PWD\"; echo \"pid $$\"; exit 1";
    let mut project = Project::new(test);
    project.put("order/x", "");
    project.put("order/y", "");
    let said = project.after("a.txt", "1\n", "2\n").await;
    assert_eq!(said.status, Status::FailedBefore, "{}", said.output);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn nothing_is_left_of_the_copies() {
    let mut project = Project::new("");
    project.put_outside("log", "");
    let log = project.dir.path().join("log");
    // A folder without rights to write is one that is hard to remove.
    let test = format!(
        "mkdir -p a/b; touch a/b/c; case $PWD in *varuna-before*) chmod 500 a/b;; esac; pwd >> '{}'; echo 'error: always'; exit 1",
        log.display()
    );
    project.ladder.config.test = Some(test);
    let said = project.after("a.txt", "1\n", "2\n").await;
    assert_eq!(said.status, Status::FailedBefore, "{}", said.output);
    let places = std::fs::read_to_string(&log).unwrap();
    let copies: Vec<&Path> = places.lines().map(Path::new).skip(1).collect();
    assert_eq!(copies.len(), 2, "{places}");
    for copy in copies {
        assert!(!copy.starts_with(&project.root) && !copy.exists());
    }
}

/// Makes a file of this many megabytes that takes up nothing.
fn large(path: &Path, size: u64) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file = std::fs::File::create(path).unwrap();
    file.set_len(size << 20).unwrap();
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_copy_has_a_limit_and_what_is_beyond_it_can_still_be_read() {
    if !can_link() {
        return;
    }
    let mut project = Project::new("");
    project.put_outside("log", "");
    let log = project.dir.path().join("log");
    let test = format!(
        "du -sk . | cut -f1 >> '{}'; cat kept/*/data dist/data | wc -c; echo 'error: always'; exit 1",
        log.display()
    );
    project.ladder.config.test = Some(test);
    for number in 0..12 {
        large(&project.root.join(format!("kept/{number}/data")), 5);
    }
    large(&project.root.join("dist/data"), 5);
    let said = project.after("a.txt", "1\n", "2\n").await;
    assert_eq!(said.status, Status::FailedBefore, "{}", said.output);
    assert!(
        said.output.contains(&(65u64 << 20).to_string()),
        "{}",
        said.output
    );
    let sizes = std::fs::read_to_string(&log).unwrap();
    let sizes: Vec<u64> = sizes
        .lines()
        .skip(1)
        .map(|size| size.parse().unwrap())
        .collect();
    assert_eq!(sizes.len(), 2);
    assert!(sizes.iter().all(|size| *size < 40 << 10), "{sizes:?}");
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_project_that_is_too_large_for_a_copy_is_said_to_be() {
    let mut project = Project::new("echo 'error: always'; exit 1");
    for number in 0..45 {
        large(&project.root.join(format!("src/{number}")), 1);
    }
    let said = project.after("a.txt", "1\n", "2\n").await;
    assert_eq!(said.status, Status::Inconclusive, "{}", said.output);
    assert!(said.output.contains("too large"), "{}", said.output);
}

#[cfg(unix)]
#[tokio::test]
async fn an_environment_of_python_is_used_where_it_is() {
    let mut project =
        Project::new(".venv/bin/tool; echo x > .venv/lib; echo 'error: always'; exit 1");
    project.put(".gitignore", ".venv/\n");
    project.put(".venv/pyvenv.cfg", "home = /usr/bin\n");
    project.put(".venv/lib", "mine");
    project.put(".venv/bin/tool", "#!/bin/sh\necho error in the tool\n");
    let program = project.root.join(".venv/bin/tool");
    let rights = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(program, rights).unwrap();
    project.start().await;
    // Not the check itself: it writes there as well.
    project.put("a.txt", "2\n");
    let said = project.test().await;
    assert_eq!(said.status, Status::Inconclusive, "{}", said.output);
    assert!(said.output.contains("'.venv' changed"), "{}", said.output);

    project.put(".venv/lib", "mine");
    project.ladder.config.test = Some(".venv/bin/tool; exit 1".into());
    let said = project.after("a.txt", "3\n", "4\n").await;
    assert_eq!(said.status, Status::FailedBefore, "{}", said.output);
    assert_eq!(project.text(".venv/lib"), "mine");
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_new_failure_is_shown_with_its_reason() {
    let minitest = "n=0; for name in $(cat a.txt); do n=$((n+1)); printf '  %s) Failure:\\nTestCart#test_%s [t.rb:6]:\\nExpected: %s\\n\\n' $n $name $name-3; done; echo \"3 runs, $n failures\"; exit 1";
    let mut project = Project::new(minitest);
    let said = project.after("a.txt", "sum", "sum tax").await;
    assert_eq!(said.status, Status::Failed, "{}", said.output);
    assert!(said.output.contains("Expected: tax-3"), "{}", said.output);
    assert!(!said.output.contains("Expected: sum-3"), "{}", said.output);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn what_no_commit_holds_is_not_taken_for_old() {
    // What it reads, its earlier and its present text, and whether the failure is certainly old.
    for (test, file, old, new, is_old) in [
        (
            "cat kept/x; grep good kept/x || { echo 'error: x is bad'; exit 1; }",
            "a.txt",
            "1",
            "2",
            false,
        ),
        (
            "cat node_modules/p; echo 'error: p is bad'; exit 1",
            "a.txt",
            "1",
            "2",
            true,
        ),
        (
            "cat node_modules/p; echo 'error: p is bad'; exit 1",
            "package-lock.json",
            "1",
            "2",
            false,
        ),
    ] {
        let mut project = Project::new(test);
        project.put(file, old);
        let run = async |args: &[&str]| crate::vcs::git::run(&project.root, args).await.unwrap();
        run(&["init", "-q"]).await;
        run(&["add", "-A"]).await;
        let name = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        run(&[&name[..], &["commit", "-qm", "one"]].concat()).await;
        let commit = run(&["rev-parse", "HEAD"]).await;
        project.put(file, new);
        project.put("kept/x", "bad\n");
        project.put("node_modules/p", "1\n");
        let workspace = project.ladder.workspace().clone();
        project.before = Before::commit(workspace, LiveSink::null(), commit.trim());
        let said = project.test().await;
        let expected = if is_old {
            Status::FailedBefore
        } else {
            Status::Inconclusive
        };
        assert_eq!(said.status, expected, "{test}, {file}: {}", said.output);
    }
}

/// As `tsc` does, it names each line that is wrong.
const CHECKER: &str = "awk '/WRONG/ { printf \"%s(%d,5): error TS2322: Type \\047a\\047 is wrong.\\n\", \
    FILENAME, FNR; bad = 1 } END { exit bad }' src/*.ts";

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_checkers_complaint_about_another_line_is_new_and_a_moved_one_is_old() {
    for (old, new, status, named) in [
        // One repaired, and another caused.
        (
            "p WRONG\nb\nq\n",
            "p\nb\nq WRONG\n",
            Status::Failed,
            "(3,5)",
        ),
        ("a WRONG\nb\n", "b\na\nc WRONG\n", Status::Failed, "(3,5)"),
        // Moved by what was written above it, or put elsewhere.
        (
            "a\nx WRONG\n",
            "a\nb\nc\nx WRONG\n",
            Status::FailedBefore,
            "",
        ),
        (
            "x WRONG\na\nb\n",
            "a\nb\n  x WRONG\n",
            Status::FailedBefore,
            "",
        ),
        // The old one is there still.
        (
            "a\nx WRONG\n",
            "y WRONG\na\nx WRONG\n",
            Status::Failed,
            "(1,5)",
        ),
    ] {
        let mut project = Project::new("true");
        project.put("src/a.ts", old);
        project.start().await;
        project.put("src/a.ts", new);
        let lint = project.lint(CHECKER).await;
        assert_eq!(lint.status, status, "{old} -> {new}: {}", lint.output);
        if status == Status::Failed {
            let blamed = lint.output.split("Not new").next().unwrap();
            assert_eq!(blamed.matches(",5)").count(), 1, "{old} -> {new}: {blamed}");
            assert!(blamed.contains(named), "{old} -> {new}: {blamed}");
        }
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_complaint_goes_with_its_line_into_a_renamed_file() {
    for (new, expected) in [
        ("a\nb\nx WRONG\n", Status::FailedBefore),
        ("x\nb\ny WRONG\n", Status::Failed),
    ] {
        let mut project = Project::new("true");
        project.put("src/old.ts", "b\nx WRONG\n");
        project.start().await;
        std::fs::remove_file(project.root.join("src/old.ts")).unwrap();
        project.put("src/new.ts", new);
        let lint = project.lint(CHECKER).await;
        assert_eq!(lint.status, expected, "{new}: {}", lint.output);
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn of_two_alike_complaints_the_chats_own_is_known_by_its_line() {
    let mut project = Project::new("true");
    project.put("src/a.ts", "a\nold WRONG\n");
    project.start().await;
    project.put("src/a.ts", "a\nold WRONG\nown WRONG\n");
    project.before.finishing();
    assert_eq!(project.lint(CHECKER).await.status, Status::Failed);
    let workspace = project.ladder.workspace().clone();
    let point = checkpoint::create(&workspace, "after", "unknown").await;
    let id = point.unwrap().id;
    project.before.finished(Some(&id));
    let noted = project.before.ended(&id).await;

    // The user writes something above them, and the chat changes something else.
    let mut history = History::default();
    history.ended(&id, noted);
    project.put("src/a.ts", "x\ny\na\nold WRONG\nown WRONG\n");
    let point = checkpoint::create(&workspace, "now", "unknown").await;
    project
        .before
        .start(Some(&point.unwrap().id), history)
        .await;
    project.put("src/b.ts", "b\n");
    let lint = project.lint(CHECKER).await;
    assert_eq!(lint.status, Status::Failed);
    let (own, old) = lint.output.split_once("Not new").unwrap();
    assert!(own.contains("(5,5)") && !own.contains("(4,5)"), "{own}");
    assert!(old.contains("src/a.ts"), "{old}");
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_moved_complaint_is_unclear_when_the_earlier_files_are_lost() {
    for (now, expected) in [
        ("a\nold WRONG\n", Status::FailedBefore),
        ("x\na\nold WRONG\n", Status::Inconclusive),
    ] {
        let mut project = Project::new("true");
        project.put("src/a.ts", "a\nold WRONG\n");
        project.start().await;
        project.put("src/b.ts", "b\n");
        project.before.finishing();
        assert_eq!(project.lint(CHECKER).await.status, Status::FailedBefore);
        let workspace = project.ladder.workspace().clone();
        let point = checkpoint::create(&workspace, "after", "unknown").await;
        let id = point.unwrap().id;
        project.before.finished(Some(&id));
        let mut history = History::default();
        history.ended(&id, project.before.ended(&id).await);

        std::fs::remove_dir_all(workspace.state_dir().join("checkpoints")).unwrap();
        let point = checkpoint::create(&workspace, "now", "unknown").await;
        let id = point.unwrap().id;
        project.before.start(Some(&id), history).await;
        project.put("src/a.ts", now);
        let lint = project.lint(CHECKER).await;
        assert_eq!(lint.status, expected, "{}", lint.output);
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_line_in_a_file_that_no_snapshot_holds_is_only_known_by_its_number() {
    let test = "n=$(cat line); echo 'not ok 1 - cart'; echo \"  at dist/cart.js:$n:3\"; exit 1";
    for (now, expected) in [("7", Status::FailedBefore), ("9", Status::Inconclusive)] {
        let mut project = Project::new(test);
        project.put("dist/cart.js", "built\n");
        let test = project.after("line", "7", now).await;
        assert_eq!(test.status, expected, "{now}: {}", test.output);
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_test_that_comes_another_way_to_the_same_line_is_unclear() {
    let test = "n=$(cat from); echo 'not ok 1 - cart'; \
        echo '  at check (cart.js:1:3)'; echo \"  at cart (cart.js:$n:3)\"; exit 1";
    let mut project = Project::new(test);
    project.put("cart.js", "check\none\ntwo\n");
    let test = project.after("from", "2", "3").await;
    assert_eq!(test.status, Status::Inconclusive, "{}", test.output);
    assert!(test.output.contains("on another line"), "{}", test.output);
}

/// Ends with the first line that is wrong, in the words of a test runner. `$1` is that line.
fn runner(words: &str) -> String {
    format!(
        "set -- $(grep -n WRONG shop/cart_test.x | head -1 | cut -d: -f1); \
         [ -z \"$1\" ] || {{ printf -- \"{words}\" $1; exit 1; }}"
    )
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_test_that_fails_on_another_line_is_unclear_and_on_a_moved_one_old() {
    let node = "✖ cart (0.5ms)\\n\\n✖ failing tests:\\n\\n✖ cart (0.5ms)\\n  Error: no\\n      at Context.<anonymous> (shop/cart_test.x:%d:10)\\n";
    let cargo = "test cart ... FAILED\\n\\nfailures:\\n\\n---- cart stdout ----\\n\\nthread 'cart' (7) panicked at shop/cart_test.x:%d:9:\\nno\\n\\nfailures:\\n    cart\\n";
    let pytest = "____ cart ____\\n\\nE   assert no\\n\\nshop/cart_test.x:%d: AssertionError\\n==== short test summary info ====\\nFAILED shop/cart_test.py::cart - assert no\\n";
    let unittest = "FAIL: cart (a.T.cart)\\n----------\\nTraceback:\\n  File 'shop/cart_test.x', line %d, in cart\\nAssertionError: no\\n";
    let go = "--- FAIL: TestCart (0.00s)\\n    cart_test.x:%d: got no\\nFAIL\\n";
    let minitest = "  1) Failure:\\nTestCart#test_sum [shop/cart_test.x:%d]:\\nExpected: no\\n";
    let nameless = "shop/cart_test.x: line %d: assertion failed\\n";
    let unittest = unittest.replace('\'', "\\\"");
    for words in [node, cargo, pytest, &unittest, go, minitest, nameless] {
        for (old, new, expected) in [
            ("a WRONG\nb\n", "a\nb WRONG\n", Status::Inconclusive),
            ("a\nb WRONG\n", "x\na\nb WRONG\n", Status::FailedBefore),
            ("a\nb\n", "a\nb WRONG\n", Status::Failed),
        ] {
            let mut project = Project::new(&runner(words));
            let test = project.after("shop/cart_test.x", old, new).await;
            assert_eq!(test.status, expected, "{old} -> {new}: {}", test.output);
            let says_why = test.output.contains("on another line");
            assert_eq!(
                says_why,
                expected == Status::Inconclusive,
                "{}",
                test.output
            );
        }
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn the_second_assertion_of_a_node_test_is_not_taken_for_the_first() {
    // Only where Node is there: the test above has its words.
    if std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_err()
    {
        return;
    }
    let sums = "const { test } = require('node:test');\n\
        const assert = require('node:assert');\n\
        const { add, twice } = require('./a.js');\n\
        test('sums', () => {\n\
          assert.ok(add(1, 2) === 3, 'wrong sum');\n\
          assert.ok(twice(2) === 4, 'wrong sum');\n\
        });\n";
    let code = |add: &str, twice: &str| {
        format!("exports.add = (a, b) => a {add} b;\nexports.twice = (a) => a * {twice};\n")
    };
    let mut project = Project::new("node --test");
    project.put("a.test.js", sums);
    let test = project
        .after("a.js", &code("-", "2"), &code("+", "3"))
        .await;
    assert_eq!(test.status, Status::Inconclusive, "{}", test.output);
    assert!(test.output.contains("on another line"), "{}", test.output);

    // The same assertion, three lines further down.
    project.put("a.js", &code("-", "2"));
    let moved = format!("// 1\n// 2\n// 3\n{sums}");
    let test = project.after("a.test.js", sums, &moved).await;
    assert_eq!(test.status, Status::FailedBefore, "{}", test.output);
}
