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
async fn another_reason_or_more_failures_are_not_the_old_ones() {
    let minitest = "n=0; for name in $(cat a.txt); do n=$((n+1)); printf '  %s) Failure:\\nTestCart#test_%s [t.rb:6]:\\nExpected: 3\\n' $n $name; done; echo \"3 runs, $n failures\"; exit 1";
    for (test, old, new) in [
        (
            "echo 'not ok 1 - cart'; echo '  ---'; echo \"  error: '$(cat a.txt)'\"; echo '  ...'; exit 1",
            "f gives 1",
            "g is gone",
        ),
        ("echo $(cat a.txt) problems found; exit 1", "1", "4"),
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
async fn output_that_only_differs_in_times_places_and_order_is_the_same_failure() {
    let test = "for word in $(ls order); do echo \"error: $word\"; done; echo \"ran in $(date +%N)ms at $PWD\"; echo \"pid $$\"; exit 1";
    let mut project = Project::new(test);
    project.put("order/x", "");
    project.put("order/y", "");
    let said = project.after("a.txt", "1\n", "2\n").await;
    assert_eq!(said.status, Status::FailedBefore, "{}", said.output);
}

#[tokio::test]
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
async fn a_new_failure_is_shown_with_its_reason() {
    let minitest = "n=0; for name in $(cat a.txt); do n=$((n+1)); printf '  %s) Failure:\\nTestCart#test_%s [t.rb:6]:\\nExpected: %s\\n\\n' $n $name $name-3; done; echo \"3 runs, $n failures\"; exit 1";
    let mut project = Project::new(minitest);
    let said = project.after("a.txt", "sum", "sum tax").await;
    assert_eq!(said.status, Status::Failed, "{}", said.output);
    assert!(said.output.contains("Expected: tax-3"), "{}", said.output);
    assert!(!said.output.contains("Expected: sum-3"), "{}", said.output);
}

#[tokio::test]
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
