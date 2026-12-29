use std::path::{Path, PathBuf};

use tokio_util::sync::CancellationToken;

use super::*;
use crate::permissions::checkpoint;
use crate::protocol::LiveSink;

/// Names every line with `bad` in it, as a checker does.
const CHECKER: &str = "grep -rn --include='*.py' --exclude-dir=.varuna bad . | sed 's/^\\([^:]*:[0-9]*\\):/\\1: error:/' > found
cat found
test ! -s found
";

struct Project {
    dir: tempfile::TempDir,
    ladder: Ladder,
    before: Before,
    /// Of the chat, as its events would tell it.
    history: History,
}

impl Project {
    fn new(config: VerifyConfig) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path()).unwrap();
        let project = Self {
            ladder: Ladder::new(workspace.clone(), config),
            before: Before::new(workspace, LiveSink::null()),
            history: History::default(),
            dir,
        };
        project.put(".gitignore", "found\ndata/\nnode_modules/\n");
        project
    }

    /// One with `CHECKER` as its linter.
    fn linted() -> Self {
        let project = Self::new(VerifyConfig {
            lint: Some("sh check.sh".into()),
            timeout_secs: Some(20),
            ..Default::default()
        });
        project.put("check.sh", CHECKER);
        project
    }

    fn tested(command: &str) -> Self {
        Self::new(VerifyConfig {
            test: Some(command.into()),
            timeout_secs: Some(20),
            ..Default::default()
        })
    }

    fn put(&self, name: &str, text: &str) {
        let path = self.dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    async fn checkpoint(&self) -> String {
        let point = checkpoint::create(self.ladder.workspace(), "now", "unknown").await;
        point.unwrap().id
    }

    /// The first change of a chat begins.
    async fn start(&mut self) {
        self.history = History::default();
        self.next().await;
    }

    /// The next turn of it does.
    async fn next(&mut self) {
        let id = self.checkpoint().await;
        let noted = self.before.start(Some(&id), self.history.clone()).await;
        self.history.began(&id, kept(noted));
    }

    /// The turn is over.
    async fn end(&mut self) {
        let id = self.checkpoint().await;
        let noted = self.before.ended(&id).await;
        self.history.ended(&id, kept(noted));
    }

    /// The same, and these were its last checks.
    async fn end_checked(&mut self) {
        let id = self.checkpoint().await;
        self.before.finished(Some(&id));
        self.end().await;
    }

    /// The program ends and starts again.
    fn reopen(&mut self) {
        self.before = Before::new(self.ladder.workspace().clone(), LiveSink::null());
    }

    async fn lint(&mut self) -> Evidence {
        let changed = [PathBuf::from("a.py")];
        let cancel = CancellationToken::new();
        let before = Some(&mut self.before);
        let evidence = self.ladder.after_edit(&changed, before, &cancel).await;
        let lint = evidence.into_iter().find(|e| e.rung == Rung::Lint);
        lint.expect("the linter ran")
    }

    async fn test(&mut self) -> Evidence {
        let cancel = CancellationToken::new();
        let before = Some(&mut self.before);
        self.ladder.tests(&[], before, &cancel).await.remove(0)
    }
}

/// As it is in a file.
fn kept(noted: Noted) -> Noted {
    serde_json::from_str(&serde_json::to_string(&noted).unwrap()).unwrap()
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn an_old_failure_is_not_the_changes_and_hides_no_later_check() {
    let mut project = Project::linted();
    project.ladder.config.check = Some("echo types; exit 0".into());
    project.put("old.py", "# bad\n# bad too\n");
    project.start().await;
    project.put("a.py", "fine\n");
    let changed = [PathBuf::from("a.py")];
    let before = Some(&mut project.before);
    let cancel = CancellationToken::new();
    let evidence = project.ladder.after_edit(&changed, before, &cancel).await;
    let seen: Vec<_> = evidence.iter().map(|e| (e.rung, e.status)).collect();
    assert_eq!(
        seen[2..],
        [
            (Rung::Lint, Status::FailedBefore),
            (Rung::Diagnostics, Status::Passed)
        ]
    );
    assert!(evidence[2].output.starts_with("2 problems, all there"));
    assert_eq!(verdict(&evidence), Status::FailedBefore);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_new_problem_in_a_file_with_old_ones_is_the_changes() {
    let mut project = Project::linted();
    project.put("a.py", "# bad old\n");
    project.start().await;
    project.put("a.py", "\n\n# bad old\n# bad new\n");
    let lint = project.lint().await;
    assert_eq!(lint.status, Status::Failed);
    let output = &lint.output;
    assert!(output.contains("a.py:4: error:# bad new"), "{output}");
    let (new, old) = output.split_once("Not new, 1:").expect("both are named");
    assert!(!new.contains("bad old"), "{output}");
    assert!(old.contains("a.py: error:# bad old"), "{output}");
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_problem_that_only_moved_is_not_new() {
    let mut project = Project::linted();
    project.put("a.py", "# bad\n");
    project.start().await;
    project.put("a.py", "\n\n# bad\n");
    assert_eq!(project.lint().await.status, Status::FailedBefore);
    // To a file with another name.
    std::fs::rename(
        project.dir.path().join("a.py"),
        project.dir.path().join("b.py"),
    )
    .unwrap();
    assert_eq!(project.lint().await.status, Status::FailedBefore);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn what_the_user_had_not_committed_is_not_the_changes() {
    let mut project = Project::linted();
    let root = project.dir.path().to_path_buf();
    for args in [&["init", "-q"][..], &["add", "-A"]] {
        crate::vcs::git::run(&root, args).await.unwrap();
    }
    project.put("a.py", "# bad and not committed\n");
    project.start().await;
    project.put("b.py", "fine\n");
    assert_eq!(project.lint().await.status, Status::FailedBefore);
}

#[tokio::test]
async fn a_check_that_could_not_run_before_is_unknown_except_for_new_files() {
    // Without its script a shell ends with the one or the other, and Python with the second.
    for exit in [127, 2] {
        let mut project = Project::new(VerifyConfig {
            lint: Some(format!(
                "test -e check.sh || {{ echo cannot open check.sh; exit {exit}; }}; sh check.sh"
            )),
            timeout_secs: Some(20),
            ..Default::default()
        });
        project.put("old.py", "# bad\n");
        project.start().await;
        project.put("check.sh", CHECKER);
        let lint = project.lint().await;
        assert_eq!(lint.status, Status::Inconclusive, "{exit}");
        assert!(lint.output.contains("nobody knows"), "{}", lint.output);
        assert_eq!(verdict(&[lint]), Status::Inconclusive);

        project.put("a.py", "# bad\n");
        let lint = project.lint().await;
        assert_eq!(lint.status, Status::Failed, "{exit}: {}", lint.output);
        let (new, others) = lint.output.split_once("1 more, and nobody knows").unwrap();
        assert!(new.contains("a.py:1") && !new.contains("old.py"), "{new}");
        assert!(others.contains("old.py"), "{others}");
    }
}

#[tokio::test]
async fn without_a_snapshot_a_failure_is_unknown() {
    let mut project = Project::linted();
    project.put("a.py", "# bad\n");
    project.before.start(None, History::default()).await;
    let lint = project.lint().await;
    assert_eq!(lint.status, Status::Inconclusive);
    assert!(lint.output.contains("no snapshot"), "{}", lint.output);
}

#[tokio::test]
async fn everything_in_a_new_project_is_the_changes() {
    let mut project = Project::tested("exit 1");
    std::fs::remove_file(project.dir.path().join(".gitignore")).unwrap();
    project.start().await;
    project.put("a.py", "fine\n");
    assert_eq!(project.test().await.status, Status::Failed);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_check_that_starts_to_hang_is_the_changes() {
    let mut project = Project::tested("cat *.txt; if grep -q hang a.txt; then sleep 60; fi");
    project.ladder.config.timeout_secs = Some(1);
    project.put("a.txt", "fine");
    project.start().await;
    project.put("a.txt", "hang");
    assert_eq!(project.test().await.status, Status::TimedOut);

    project.start().await;
    project.put("b.txt", "other");
    let both = project.test().await;
    assert_eq!(both.status, Status::Inconclusive);
    assert!(both.output.contains("too long then"), "{}", both.output);
}

#[tokio::test]
async fn an_old_syntax_error_does_not_stop_the_other_checks() {
    let mut project = Project::linted();
    project.put("a.py", "def a(:\n");
    project.start().await;
    project.put("a.py", "x = 1\ndef a(:\n");
    let changed = [PathBuf::from("a.py")];
    let cancel = CancellationToken::new();
    let before = Some(&mut project.before);
    let evidence = project.ladder.after_edit(&changed, before, &cancel).await;
    assert_eq!(evidence[0].status, Status::FailedBefore);
    assert!(evidence.len() > 1);
    project.put("a.py", "x = 1\ndef a(:\n\n\ny = )\n");
    let before = Some(&mut project.before);
    let evidence = project.ladder.after_edit(&changed, before, &cancel).await;
    assert_eq!(evidence[0].status, Status::Failed, "{evidence:?}");
}

#[tokio::test]
async fn an_old_syntax_error_in_the_next_file_is_old_too() {
    let mut project = Project::linted();
    project.put("a.py", "def a(:\n");
    project.put("b.py", "def b(:\n");
    project.start().await;
    for name in ["a.py", "b.py"] {
        let cancel = CancellationToken::new();
        let before = Some(&mut project.before);
        let changed = [PathBuf::from(name)];
        let syntax = project.ladder.syntax_after(&changed, before, &cancel).await;
        assert_eq!(syntax.status, Status::FailedBefore, "{name}: {syntax:?}");
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn failures_that_are_taken_on_are_the_changes_until_it_is_over() {
    let mut project = Project::linted();
    project.put("a.py", "# bad one\n# bad two\n");
    project.start().await;
    project.put("a.py", "# bad one\n# bad two\nx = 1\n");
    project.before.finishing();
    assert_eq!(project.lint().await.status, Status::FailedBefore);
    let taken = project.before.take();
    let [lint] = &taken[..] else {
        panic!("{taken:?}")
    };
    assert_eq!((lint.rung, lint.status), (Rung::Lint, Status::Failed));

    // One is repaired. What nobody asked about stays old.
    project.put("a.py", "# fine\n# bad two\nx = 1\n");
    let lint = project.lint().await;
    assert_eq!(lint.status, Status::Failed);
    let output = &lint.output;
    assert!(output.contains("a.py:2: error:# bad two"), "{output}");
    assert!(
        output.contains("No longer there: a.py: error:# bad one"),
        "{output}"
    );

    project.before.release();
    assert_eq!(project.lint().await.status, Status::FailedBefore);
}

#[tokio::test]
async fn an_old_failure_that_nobody_was_asked_about_is_not_taken_on() {
    let mut project = Project::linted();
    project.put("a.py", "def a(:\n");
    project.put("b.py", "def b(:\n");
    project.start().await;
    let cancel = CancellationToken::new();
    let parse = async |project: &mut Project, names: &[&str]| {
        let changed: Vec<_> = names.iter().map(PathBuf::from).collect();
        let before = Some(&mut project.before);
        project.ladder.syntax_after(&changed, before, &cancel).await
    };
    project.before.finishing();
    parse(&mut project, &["a.py"]).await;
    assert_eq!(project.before.take().len(), 1);

    let both = parse(&mut project, &["a.py", "b.py"]).await;
    assert_eq!(both.status, Status::Failed);
    let (own, old) = both.output.split_once("Not new, ").expect("both are named");
    assert!(own.contains("a.py:1") && !own.contains("b.py"), "{own}");
    assert!(old.contains("b.py"), "{old}");

    project.put("a.py", "def a(): pass\n");
    let rest = parse(&mut project, &["a.py", "b.py"]).await;
    assert_eq!(rest.status, Status::FailedBefore, "{rest:?}");
}

/// Counts the runs in a file outside the project.
fn counted(log: &Path, check: &str) -> String {
    format!("echo run >> '{}'; {check}", log.display())
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn nothing_runs_twice_while_checks_pass_and_a_result_is_used_again() {
    let outside = tempfile::tempdir().unwrap();
    let log = outside.path().join("log");
    let runs = || std::fs::read_to_string(&log).map_or(0, |text| text.lines().count());
    let mut project = Project::tested(&counted(
        &log,
        "if [ -e broken ]; then echo 'error: broken'; exit 1; fi",
    ));
    project.start().await;
    assert_eq!((project.test().await.status, runs()), (Status::Passed, 1));

    project.put("broken", "");
    // It passed in this turn, so it is known without a second run that this is new.
    assert_eq!((project.test().await.status, runs()), (Status::Failed, 2));

    // Another chat, for which it is old.
    project.start().await;
    project.put("c", "");
    assert_eq!(
        (project.test().await.status, runs()),
        (Status::FailedBefore, 5)
    );
    project.before.finishing();
    assert_eq!(
        (project.test().await.status, runs()),
        (Status::FailedBefore, 6)
    );
    project.end_checked().await;

    // The next turn begins with what this one ended with, also after the program was started again.
    project.next().await;
    project.put("d", "");
    project.before.finishing();
    assert_eq!(
        (project.test().await.status, runs()),
        (Status::FailedBefore, 7)
    );
    project.end_checked().await;
    project.reopen();
    project.next().await;
    project.put("e", "");
    assert_eq!(
        (project.test().await.status, runs()),
        (Status::FailedBefore, 8)
    );
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn what_a_turn_broke_stays_its_own_until_it_is_repaired() {
    let mut project = Project::linted();
    project.put("old.py", "# bad old\n");
    project.start().await;
    project.put("a.py", "# bad new\n");
    project.before.finishing();
    assert_eq!(project.lint().await.status, Status::Failed);
    project.end_checked().await;

    // Whoever changes something in between, and whether the program was started again.
    for (name, text) in [("b.py", "fine\n"), ("c.py", "# bad mine\n")] {
        project.next().await;
        project.put(name, "fine\n");
        project.before.finishing();
        let lint = project.lint().await;
        assert_eq!(lint.status, Status::Failed);
        let (new, old) = lint.output.split_once("Not new").unwrap();
        assert!(new.starts_with("From an earlier change"), "{new}");
        assert!(new.contains("bad new") && !new.contains("bad old"), "{new}");
        assert!(old.contains("bad old"), "{old}");
        project.end_checked().await;
        project.put(name, text);
        project.reopen();
    }
    project.next().await;
    project.put("d.py", "fine\n");
    let lint = project.lint().await;
    let (new, old) = lint.output.split_once("Not new").unwrap();
    assert!(
        new.contains("bad new") && !new.contains("bad mine"),
        "{new}"
    );
    assert!(old.contains("bad old") && old.contains("bad mine"), "{old}");

    for (text, expected) in [
        // As with `git stash pop`, or by the user's own hand.
        ("# bad new\n", Status::Failed),
        ("# mine\n# bad new\n", Status::Inconclusive),
        ("# bad mine\n", Status::FailedBefore),
    ] {
        // It is repaired once, and the next time that is from others.
        project.put("a.py", "fine\n");
        project.before.finishing();
        assert_eq!(project.lint().await.status, Status::FailedBefore, "{text}");
        project.end_checked().await;
        project.put("a.py", text);
        project.next().await;
        project.put("e.py", &format!("fine {}\n", text.len()));
        project.before.finishing();
        let lint = project.lint().await;
        assert_eq!(lint.status, expected, "{text}{}", lint.output);
        if expected == Status::Inconclusive {
            // What is known about the others stays known.
            assert!(lint.output.contains("\nNot new, 2:\n"), "{}", lint.output);
        }
        project.end_checked().await;
        project.next().await;
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn one_look_is_enough_when_only_the_chat_changed_files() {
    let outside = tempfile::tempdir().unwrap();
    let log = outside.path().join("log");
    let runs = || std::fs::read_to_string(&log).map_or(0, |text| text.lines().count());
    let mut project = Project::tested(&counted(
        &log,
        "if [ -e broken ]; then echo 'error: broken'; exit 1; fi",
    ));
    // Three turns that end without a check.
    project.start().await;
    for name in ["broken", "a", "b"] {
        project.put(name, "");
        project.end().await;
        project.next().await;
    }
    project.put("c", "");
    let test = project.test().await;
    assert_eq!((test.status, runs()), (Status::Failed, 2));
    let which = "From a change in this chat, this one or an earlier one:\n";
    assert_eq!(test.output, format!("{which}error: broken\n"));
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn looking_back_ends_when_it_takes_longer_than_the_check_may() {
    let outside = tempfile::tempdir().unwrap();
    let log = outside.path().join("log");
    let runs = || std::fs::read_to_string(&log).map_or(0, |text| text.lines().count());
    let mut project = Project::tested(&counted(
        &log,
        "if grep -q hang a.txt; then sleep 60; fi; echo 'error: broken'; exit 1",
    ));
    project.ladder.config.timeout_secs = Some(1);
    project.put("a.txt", "hang");
    project.start().await;
    for turn in 0..3 {
        project.put("a.txt", &format!("hang {turn}"));
        project.end().await;
        project.put("a.txt", &format!("hang mine {turn}"));
        project.next().await;
    }
    project.put("a.txt", "goes on");
    let test = project.test().await;
    assert_eq!(test.status, Status::Inconclusive, "{}", test.output);
    // Now, and on the files of one state before.
    assert_eq!(runs(), 2);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn looking_back_ends_where_nothing_earlier_can_say_more() {
    let outside = tempfile::tempdir().unwrap();
    let log = outside.path().join("log");
    let runs = || std::fs::read_to_string(&log).map_or(0, |text| text.lines().count());
    let mut project = Project::tested(&counted(
        &log,
        "if grep -q crash a.txt; then kill -9 $$; fi; echo 'error: broken'; exit 1",
    ));
    project.put("a.txt", "wrong");
    project.start().await;
    project.put("b.txt", "");
    project.end().await;
    project.next().await;
    project.put("a.txt", "crash");
    project.end().await;
    project.put("a.txt", "crash mine");
    project.next().await;
    project.put("a.txt", "goes on");
    let test = project.test().await;
    assert_eq!(test.status, Status::Inconclusive, "{}", test.output);
    // Now, on the two that crash, and on the one before them with a copy to compare. Whoever brought
    // it since then, the first state of all has no part in that.
    assert_eq!(runs(), 5);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_check_that_passed_during_a_turn_was_right_then() {
    let mut project = Project::tested("! grep bad a.txt");
    project.put("a.txt", "bad\n");
    project.start().await;
    project.put("a.txt", "good\n");
    assert_eq!(project.test().await.status, Status::Passed);
    project.put("a.txt", "bad\n");
    project.end().await;

    project.put("mine", "");
    project.next().await;
    project.put("b", "");
    assert_eq!(project.test().await.status, Status::Failed);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_check_that_the_chat_made_hang_is_its_own_until_it_ends() {
    let mut project = Project::tested("cat *.txt; if grep -q hang a.txt; then sleep 60; fi");
    project.ladder.config.timeout_secs = Some(1);
    project.put("a.txt", "fine");
    project.start().await;
    project.put("a.txt", "hang");
    project.before.finishing();
    assert_eq!(project.test().await.status, Status::TimedOut);
    project.end_checked().await;

    project.put("mine.txt", "mine");
    project.next().await;
    project.put("b.txt", "other");
    assert_eq!(project.test().await.status, Status::TimedOut);
}

#[tokio::test]
async fn what_is_unclear_stays_so_in_the_next_turns() {
    let mut project = Project::linted();
    std::fs::remove_file(project.dir.path().join("check.sh")).unwrap();
    project.put("old.py", "# bad\n");
    project.start().await;
    project.put("check.sh", CHECKER);
    for name in ["b.py", "c.py"] {
        project.before.finishing();
        let lint = project.lint().await;
        assert_eq!(lint.status, Status::Inconclusive, "{}", lint.output);
        project.end_checked().await;
        project.put(&format!("my_{name}"), "fine\n");
        project.next().await;
        project.put(name, "fine\n");
    }
    assert_eq!(project.lint().await.status, Status::Inconclusive);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn what_a_check_said_of_files_that_were_changed_afterwards_is_not_kept() {
    let mut project = Project::tested("if grep bad a.txt; then echo 'error: broken'; exit 1; fi");
    project.put("a.txt", "good\n");
    project.start().await;
    project.put("a.txt", "bad\n");
    project.before.finishing();
    assert_eq!(project.test().await.status, Status::Failed);
    let checked = project.checkpoint().await;
    project.before.finished(Some(&checked));
    project.put("a.txt", "good\n");
    project.end().await;

    // It was repaired once, so now it is the user's.
    project.put("a.txt", "bad\n");
    project.next().await;
    project.put("c.txt", "\n");
    let test = project.test().await;
    assert_eq!(test.status, Status::FailedBefore, "{}", test.output);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_failure_that_the_chat_or_the_user_may_have_brought_is_unclear() {
    let test = "if grep -q hang a.txt; then sleep 60; fi; \
        if grep -q bad a.txt; then echo 'error: broken'; exit 1; fi";
    let mut project = Project::tested(test);
    project.ladder.config.timeout_secs = Some(1);
    project.put("a.txt", "fine");
    project.start().await;
    project.put("a.txt", "bad hang");
    project.end().await;
    // What the check would have said without the hanging is not known.
    project.put("a.txt", "bad");
    project.next().await;
    project.put("b.txt", "other");
    let test = project.test().await;
    assert_eq!(test.status, Status::Inconclusive, "{}", test.output);
    assert!(test.output.contains("too long"), "{}", test.output);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn what_an_earlier_turn_did_to_files_that_no_snapshot_holds_is_never_called_old() {
    for reopens in [false, true] {
        let mut project = Project::tested("cat data/x; grep -q good data/x");
        project.put("data/x", "good");
        project.start().await;
        project.put("data/x", "bad");
        project.put("a", "");
        project.end().await;
        project.put("mine", "");
        if reopens {
            project.reopen();
        }
        project.next().await;
        project.put("b", "");
        let test = project.test().await;
        assert_eq!(test.status, Status::Inconclusive, "{}", test.output);
        assert!(test.output.contains("'data/x' changed"), "{}", test.output);
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn files_that_no_snapshot_holds_do_not_matter_when_the_check_does_not_need_them() {
    let mut project = Project::tested("! grep bad a.txt");
    project.put("data/x", "1");
    project.put("a.txt", "bad\n");
    project.start().await;
    project.put("data/x", "22");
    project.put("b", "");
    project.end().await;
    project.put("mine", "");
    project.reopen();
    project.next().await;
    project.put("c", "");
    let test = project.test().await;
    assert_eq!(test.status, Status::FailedBefore, "{}", test.output);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn the_earlier_files_are_gone_after_the_check_and_the_present_ones_untouched() {
    let outside = tempfile::tempdir().unwrap();
    let place = outside.path().join("place");
    let check = "echo written > data/out; grep -c . data/out; ! grep -q bad a.py";
    let command = format!("pwd >> '{}'; {check}", place.display());
    let mut project = Project::tested(&command);
    project.put("a.py", "bad\n");
    project.put("data/out", "mine");
    project.put(".env", "KEY=1\n");
    project.start().await;
    project.put("a.py", "bad\nx\n");
    let test = project.test().await;
    let places = std::fs::read_to_string(&place).unwrap();
    let [present, earlier, again] = places.lines().collect::<Vec<_>>()[..] else {
        panic!("{places}")
    };
    assert_eq!(Path::new(present), project.ladder.workspace().root());
    for copy in [earlier, again] {
        assert!(!Path::new(copy).starts_with(present), "{copy}");
        assert!(!Path::new(copy).exists());
    }
    assert_eq!(test.status, Status::Inconclusive, "{}", test.output);
    let text = |name| std::fs::read_to_string(project.dir.path().join(name)).unwrap();
    assert_eq!(
        (text("a.py"), text(".env")),
        ("bad\nx\n".into(), "KEY=1\n".into())
    );
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_check_on_the_earlier_files_writes_to_its_own() {
    let command = "case $PWD in */varuna-before-*) echo old > data/out;; esac; ! grep bad a.py";
    let mut project = Project::tested(command);
    project.put("a.py", "bad\n");
    project.put("data/out", "mine");
    project.start().await;
    project.put("a.py", "bad\nx\n");
    assert_eq!(project.test().await.status, Status::FailedBefore);
    let out = project.dir.path().join("data/out");
    assert_eq!(std::fs::read_to_string(out).unwrap(), "mine");
}

/// Looks for its rules in the folders above, as most tools do.
const SEARCHES_UPWARDS: &str = "d=$PWD
while [ \"$d\" != / ] && [ ! -e \"$d/rules\" ]; do d=$(dirname \"$d\"); done
if [ -e \"$d/rules\" ]; then echo 'a.py:1:1: error: against the rules'; exit 1; fi
";

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn rules_that_came_with_the_change_are_not_the_earlier_ones() {
    let mut project = Project::linted();
    project.put("check.sh", SEARCHES_UPWARDS);
    project.put("a.py", "x = 1\n");
    project.start().await;
    project.put("rules", "strict\n");
    assert_eq!(project.lint().await.status, Status::Failed);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_project_that_is_a_folder_of_a_repository_finds_what_is_around_it() {
    let repo = crate::vcs::git::tests::repo().await;
    let root = repo.path().join("apps/web");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.py"), "# bad\n").unwrap();
    std::fs::write(root.join("b.py"), "").unwrap();
    std::fs::write(repo.path().join("base.sh"), CHECKER).unwrap();
    for args in [&["add", "-A"][..], &["commit", "-qm", "all"]] {
        crate::vcs::git::run(repo.path(), args).await.unwrap();
    }
    let config = VerifyConfig {
        lint: Some("sh ../../base.sh; rm found; ! grep -q bad a.py".into()),
        timeout_secs: Some(20),
        ..Default::default()
    };
    let workspace = Workspace::at(&root).unwrap();
    let mut project = Project {
        ladder: Ladder::new(workspace.clone(), config),
        before: Before::new(workspace, LiveSink::null()),
        history: History::default(),
        dir: repo,
    };
    project.start().await;
    std::fs::write(root.join("b.py"), "fine\n").unwrap();
    let lint = project.lint().await;
    assert_eq!(lint.status, Status::FailedBefore, "{}", lint.output);
    std::fs::write(root.join("b.py"), "# bad\n").unwrap();
    let lint = project.lint().await;
    assert_eq!(lint.status, Status::Failed);
    let (new, _) = lint.output.split_once("Not new").unwrap();
    assert!(new.contains("b.py:1") && !new.contains("a.py"), "{new}");
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_build_of_the_earlier_files_is_not_taken_for_the_present_one() {
    let mut project = Project::new(VerifyConfig {
        timeout_secs: Some(120),
        ..Default::default()
    });
    let lib = |value: u8, more: &str| {
        format!(
            "pub fn value() -> u8 {{ {value} }}\n#[test]\nfn is_two() {{ assert_eq!(value(), 2) }}\n{more}"
        )
    };
    project.put(
        "Cargo.toml",
        "[package]\nname = \"t\"\nedition = \"2021\"\n[workspace]\n",
    );
    project.put("src/lib.rs", &lib(1, ""));
    project.start().await;
    project.put("src/lib.rs", &lib(3, "#[test]\nfn new() { panic!() }\n"));
    let test = project.test().await;
    assert_eq!(test.status, Status::Failed, "{}", test.output);
    // It fails with another number now, so it may be the change that broke it.
    let (new, old) = test.output.split_once("1 more, and nobody knows").unwrap();
    assert!(new.contains("new") && !new.contains("is_two"), "{new}");
    assert!(old.contains("is_two"), "{old}");

    project.put("src/lib.rs", &lib(2, ""));
    assert_eq!(project.test().await.status, Status::Passed);
    project.start().await;
    // Older than the build of the earlier files, which would be taken for this one.
    project.put("src/lib.rs", &lib(2, "#[test]\nfn other() { panic!() }\n"));
    assert_eq!(project.test().await.status, Status::Failed);
    let ladder = &project.ladder;
    let none = CancellationToken::new();
    let again = ladder.tests(&[], None, &none).await.remove(0);
    assert!(again.output.contains("other"), "{}", again.output);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_package_that_is_a_folder_of_the_project_is_the_earlier_one() {
    if !crate::workspace::can_link() {
        return;
    }
    let mut project = Project::tested(
        "cat node_modules/@us/b/b.js node_modules/other/o.js; ! grep -q bad node_modules/@us/b/b.js",
    );
    project.put("packages/b/b.js", "fine\n");
    project.put("node_modules/other/o.js", "installed\n");
    project.put("node_modules/@us/c/c.js", "installed\n");
    let link = project.dir.path().join("node_modules/@us/b");
    crate::workspace::symlink("../../packages/b", link).unwrap();
    project.start().await;
    project.put("packages/b/b.js", "bad\n");
    assert_eq!(project.test().await.status, Status::Failed);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_failure_is_unknown_when_something_changed_that_no_snapshot_holds() {
    if !crate::workspace::can_link() {
        return;
    }
    let mut project = Project::tested("cat data/x; grep -q good data/x");
    project.put("data/x", "bad");
    project.start().await;
    project.put("a.py", "x\n");
    assert_eq!(project.test().await.status, Status::FailedBefore);

    project.put("data/x", "good");
    project.start().await;
    project.put("data/x", "broken by the change");
    let test = project.test().await;
    assert_eq!(test.status, Status::Inconclusive);
    assert!(test.output.contains("'data/x' changed"), "{}", test.output);
}

#[cfg(unix)]
#[tokio::test]
async fn python_tests_of_the_earlier_files_do_not_import_the_present_ones() {
    let mut project = Project::tested("python3 check.py");
    let root = project.ladder.workspace().root().display().to_string();
    // As an installed package of the project does.
    let check = format!(
        "import sys\nsys.path.append('{root}/src')\nimport app\nif app.VALUE != 1:\n    print('FAILED check.py::test_value')\n    sys.exit(1)\n"
    );
    project.put("check.py", &check);
    project.put("src/app/__init__.py", "VALUE = 1\n");
    project.start().await;
    project.put("src/app/__init__.py", "VALUE = 2\n");
    let test = project.test().await;
    assert_eq!(test.status, Status::Failed, "{}", test.output);
}
