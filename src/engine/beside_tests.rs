//! Files that no snapshot has by itself, because git ignores them or because they are large or secret:
//! what the chat changes itself goes back too, and nothing is said to be back that is not.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use tokio::sync::mpsc::unbounded_channel;

use super::tests::{
    Bench, Script, bench, call, order, say, says, start, test_config, warned, write,
};
use super::undo::Undone;
use super::*;
use crate::pending::{Pending, When};
use crate::permissions::checkpoint::tests::with_secrets;
use crate::permissions::{Approval, Wish};
use crate::protocol::{AgentBackend, Delegation, DelegationResult};

const IGNORED: &str = "*.local\nout/\n.env\n";

/// A chat in a project that ignores `*.local` and `out/`, with these files.
async fn chat(config: Config, files: &[(&str, &str)]) -> Bench {
    let b = bench(config, vec![], vec![]).await;
    put(&b, ".gitignore", IGNORED);
    files.iter().for_each(|(name, text)| put(&b, name, text));
    b
}

fn commands() -> Config {
    let mut config = test_config();
    config.permissions.allow = vec!["bash".into(), "agent".into()];
    config
}

fn put(b: &Bench, name: &str, text: &str) {
    let path = b.dir.path().join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn read(b: &Bench, name: &str) -> Option<String> {
    std::fs::read_to_string(b.dir.path().join(name)).ok()
}

fn sh(command: &str) -> Script {
    call("bash", json!({"command": command}))
}

fn look(name: &str) -> Script {
    call("read", json!({"path": name}))
}

/// One message, for which the model does this.
async fn turn(b: &mut Bench, mut script: Vec<Script>) -> TurnOutcome {
    script.push(say("done"));
    says(b, script);
    let never = CancellationToken::new();
    b.engine.turn("do it", &never).await.unwrap()
}

async fn undo(b: &mut Bench) -> String {
    b.engine.undo(None).await.unwrap().told("/undo")
}

fn names(b: &Bench, outcome: &TurnOutcome) -> (Vec<String>, Vec<String>) {
    let names = |paths: &[PathBuf]| {
        let shown = paths.iter().map(|path| b.engine.workspace.relative(path));
        shown.map(|path| path.display().to_string()).collect()
    };
    (names(&outcome.changed), names(&outcome.uncovered))
}

fn only(name: &str) -> Vec<String> {
    vec![name.into()]
}

/// The same session, opened again.
async fn reopened(b: Bench, config: Config) -> Bench {
    let Bench { dir, engine, seen } = b;
    let id = Some(engine.session.id().to_owned());
    drop(engine);
    let engine = start(dir.path(), config, vec![], vec![], &seen, id, 100_000).await;
    Bench { dir, engine, seen }
}

/// Whether the text is in any object of the snapshots.
async fn is_kept(b: &Bench, text: &str) -> bool {
    let shadow = b.dir.path().join(".varuna/checkpoints");
    let shadow = format!("--git-dir={}", shadow.display());
    let git = |args: &[&str]| {
        let args: Vec<&str> = [&*shadow].into_iter().chain(args.iter().copied()).collect();
        let done = std::process::Command::new("git").args(args).output();
        String::from_utf8_lossy(&done.unwrap().stdout).into_owned()
    };
    let all = git(&["cat-file", "--batch-all-objects", "--batch-check"]);
    all.lines()
        .filter_map(|line| line.split_once(" blob "))
        .any(|(id, _)| git(&["cat-file", "blob", id]).contains(text))
}

#[tokio::test]
async fn an_ignored_file_that_the_chat_wrote_goes_back_with_the_message() {
    let mut b = chat(test_config(), &[("notes.local", "my own words\n")]).await;
    let done = turn(
        &mut b,
        vec![look("notes.local"), write("notes.local", "other\n")],
    )
    .await;
    assert_eq!(names(&b, &done), (only("notes.local"), vec![]));
    let done = turn(
        &mut b,
        vec![
            write("notes.local", "third\n"),
            write("notes.local", "fourth\n"),
            write("out/deep/new.js", "made\n"),
        ],
    )
    .await;
    assert_eq!(done.changed.len(), 2);

    let mut b = reopened(b, test_config()).await;
    let told = undo(&mut b).await;
    assert_eq!(told, "1 message taken back, 2 files put back.");
    assert_eq!(read(&b, "notes.local").unwrap(), "other\n");
    assert!(!b.dir.path().join("out").exists());
    assert_eq!(undo(&mut b).await, "1 message taken back, 1 file put back.");
    assert_eq!(read(&b, "notes.local").unwrap(), "my own words\n");
    b.engine.redo().await.unwrap();
    b.engine.redo().await.unwrap();
    assert_eq!(read(&b, "notes.local").unwrap(), "fourth\n");
    assert_eq!(read(&b, "out/deep/new.js").unwrap(), "made\n");
}

#[tokio::test]
async fn an_ignored_file_that_the_user_changed_since_keeps_that() {
    let mut b = chat(test_config(), &[("notes.local", "mine\n")]).await;
    turn(
        &mut b,
        vec![look("notes.local"), write("notes.local", "its\n")],
    )
    .await;
    put(&b, "notes.local", "mine again\n");
    let told = undo(&mut b).await;
    assert!(told.contains("so that stays: notes.local"), "{told}");
    assert_eq!(read(&b, "notes.local").unwrap(), "mine again\n");
}

#[tokio::test]
async fn an_ignored_file_that_was_there_is_never_deleted_by_undo() {
    // The second message knows it, and the first one says nothing of it.
    let mut b = chat(test_config(), &[("notes.local", "mine\n")]).await;
    turn(&mut b, vec![write("b.txt", "b")]).await;
    let first = b.engine.earlier()[0].at;
    turn(
        &mut b,
        vec![look("notes.local"), write("notes.local", "its\n")],
    )
    .await;
    let undone = b.engine.back_to(first, true).await.unwrap();
    assert_eq!(
        undone.told("/undo"),
        "2 messages taken back, 2 files put back."
    );
    assert_eq!(read(&b, "notes.local").unwrap(), "mine\n");
    assert!(read(&b, "b.txt").is_none());
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_wrong_value_in_an_ignored_file_is_a_failure_of_the_chat() {
    let mut config = test_config();
    config.verify.test = Some(
        "grep -q good set.local || { echo 'not ok 1 - set'; echo '  error: set is bad'; exit 1; }"
            .into(),
    );
    let mut b = chat(config.clone(), &[("set.local", "good\n")]).await;
    let done = turn(&mut b, vec![look("set.local"), write("set.local", "bad\n")]).await;
    assert_eq!(
        (done.stop, done.checks),
        (Stop::VerifyFailed, Status::Failed)
    );
    // It stays the chat's in the next turn, and one that was there before is still old.
    let done = turn(&mut b, vec![write("b.txt", "b")]).await;
    assert_eq!(done.checks, Status::Failed);

    let mut b = chat(config, &[("set.local", "bad\n")]).await;
    let done = turn(
        &mut b,
        vec![look("set.local"), write("set.local", "still bad\n")],
    )
    .await;
    assert_eq!(done.checks, Status::FailedBefore);
}

#[tokio::test]
async fn what_only_a_command_changed_is_named_at_the_end_and_by_undo() {
    let large = "x".repeat(3 << 20);
    let (ignored, secret) = ("because git ignores them", "because they may hold secrets");
    for (files, command, name, why) in [
        (
            vec![("set.local", "1\n")],
            "echo 22 > set.local",
            "set.local",
            ignored,
        ),
        (
            vec![("set.local", "1\n")],
            "rm set.local",
            "set.local",
            ignored,
        ),
        (vec![], "echo new > made.local", "made.local", ignored),
        // It was small before, so its size now is not the reason.
        (
            vec![("set.local", "1\n")],
            "head -c 3000000 /dev/zero > set.local",
            "set.local",
            ignored,
        ),
        (
            vec![("big.local", &*large)],
            "echo small > big.local",
            "big.local",
            "over 2 MB",
        ),
        (
            vec![(".env", "KEY=1\n")],
            "echo x >> $(echo .e)nv",
            ".env",
            secret,
        ),
        // Git ignores this one only where letters do not matter.
        (
            vec![(".ENV", "KEY=1\n")],
            "echo x >> $(echo .E)NV",
            ".ENV",
            secret,
        ),
    ] {
        let mut b = chat(commands(), &files).await;
        let (sender, mut events) = unbounded_channel();
        b.engine.live = LiveSink::new(sender);
        let done = turn(&mut b, vec![sh(command)]).await;
        assert_eq!(names(&b, &done), (vec![], only(name)), "{command}");
        assert_eq!(warned(&mut events), [""; 0], "{command}");
        let is = read(&b, name);
        let mut b = reopened(b, commands()).await;
        let told = undo(&mut b).await;
        assert_eq!(told.matches("Not put back").count(), 1, "{command}: {told}");
        assert!(told.contains(why), "{command}: {told}");
        assert!(told.ends_with(&format!(": {name}")), "{command}: {told}");
        assert_eq!(read(&b, name), is, "{command}");
        assert!(!is_kept(&b, "KEY=1").await);
    }
}

#[tokio::test]
async fn a_secret_in_an_older_checkpoint_stays_as_it_is_now_and_is_named() {
    let mut b = chat(test_config(), &[("a", "1\n"), (".ENV", "KEY=1\n")]).await;
    let old = with_secrets(&b.engine.workspace, "old", &[".ENV"]).await;
    put(&b, "a", "2\n");
    put(&b, ".ENV", "KEY=2\n");
    let told = b.engine.undo(Some(&old.id)).await.unwrap().told("/undo");
    assert!(told.contains("Not put back"), "{told}");
    assert!(told.ends_with(": .ENV"), "{told}");
    assert_eq!(read(&b, "a").unwrap(), "1\n");
    assert_eq!(read(&b, ".ENV").unwrap(), "KEY=2\n");
}

#[tokio::test]
async fn a_file_that_was_too_large_is_never_said_to_go_back() {
    let large = "x".repeat(3 << 20);
    let mut b = chat(commands(), &[("big.bin", &large)]).await;
    let (sender, mut events) = unbounded_channel();
    b.engine.live = LiveSink::new(sender);
    let done = turn(&mut b, vec![sh("echo small > big.bin")]).await;
    assert_eq!(names(&b, &done), (only("big.bin"), only("big.bin")));
    assert_eq!(warned(&mut events), [""; 0]);
    let told = undo(&mut b).await;
    assert!(told.starts_with("1 message taken back.\nNot "), "{told}");
    assert_eq!(told.matches("big.bin").count(), 1, "{told}");
    assert_eq!(read(&b, "big.bin").unwrap(), "small\n");
}

#[tokio::test]
async fn each_file_that_stays_has_its_own_reason() {
    let large = "x".repeat(3 << 20);
    let files = [
        ("big.local", &*large),
        // Git does not ignore these two, and one has been small.
        ("big.bin", &*large),
        ("grows.bin", "1\n"),
        ("set.local", "1\n"),
        (".env", "KEY=1\n"),
        ("inner/a", "1\n"),
    ];
    let mut b = chat(commands(), &files).await;
    let inner = b.dir.path().join("inner");
    let made = std::process::Command::new("git")
        .args(["init", "-q"])
        .arg(&inner)
        .status();
    assert!(made.unwrap().success());
    let first = "echo 2 > set.local; echo x >> $(echo .e)nv; echo 2 > inner/a";
    turn(&mut b, vec![look("set.local"), sh(first)]).await;
    let second =
        "echo small > big.local; echo small > big.bin; head -c 3000000 /dev/zero > grows.bin";
    turn(&mut b, vec![sh(second)]).await;
    let all = b.engine.earlier();
    let back = b.engine.back_to(all[0].at, true).await.unwrap();
    let told = back.told("/undo");
    for (reason, names) in [
        ("git ignores them", "set.local"),
        ("over 2 MB", "big.bin, big.local, grows.bin"),
        ("a repository of their own", "inner/a"),
        ("may hold secrets", ".env"),
    ] {
        let mut lines = told.lines().filter(|line| line.contains(reason));
        let line = lines.next().unwrap_or_default();
        assert!(line.ends_with(&format!(": {names}")), "{reason}: {told}");
    }
    assert_eq!(told.lines().count(), 5, "{told}");
}

#[tokio::test]
async fn an_ignored_file_that_a_command_had_changed_first_is_not_called_back() {
    let mut b = chat(commands(), &[("set.local", "1\n")]).await;
    let steps = vec![
        sh("echo 22 > set.local"),
        look("set.local"),
        write("set.local", "3\n"),
    ];
    let done = turn(&mut b, steps).await;
    assert_eq!(names(&b, &done).1, only("set.local"));
    let told = undo(&mut b).await;
    assert!(told.contains("Not put back"), "{told}");
    assert_eq!(read(&b, "set.local").unwrap(), "3\n");
}

#[tokio::test]
async fn work_that_broke_off_keeps_the_ignored_file_and_says_so() {
    let mut b = chat(test_config(), &[("notes.local", "mine\n")]).await;
    turn(
        &mut b,
        vec![look("notes.local"), write("notes.local", "its\n")],
    )
    .await;
    // As when the program is killed before the end of the turn.
    let file = b.engine.session.path().to_owned();
    let text = std::fs::read_to_string(&file).unwrap();
    let whole = text.split_inclusive('\n');
    let cut: String = whole
        .take_while(|line| !line.contains("\"turn_changed\""))
        .collect();
    std::fs::write(&file, cut).unwrap();
    let mut b = reopened(b, test_config()).await;
    let told = undo(&mut b).await;
    assert!(told.contains("They stay: notes.local"), "{told}");
    assert_eq!(read(&b, "notes.local").unwrap(), "its\n");
    // To the state that it names.
    let (_, id) = told
        .split_once("To take them back too: /undo ")
        .expect(&told);
    let id = id.lines().next().unwrap().to_owned();
    b.engine.undo(Some(&id)).await.unwrap();
    assert_eq!(read(&b, "notes.local").unwrap(), "mine\n");
}

/// Does this in the project, and says that it edited these files.
struct Agent {
    does: fn(&Path),
    says: &'static [&'static str],
}

#[async_trait]
impl AgentBackend for Agent {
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
        _: CancellationToken,
    ) -> Result<DelegationResult> {
        (self.does)(&task.workdir);
        for (at, file) in self.says.iter().enumerate() {
            let id = at.to_string();
            live.send(LiveEvent::ToolStart {
                call: ToolCall {
                    id: id.clone(),
                    name: "Edit".into(),
                    arguments: json!({"file_path": task.workdir.join(file)}),
                },
            });
            let result = synthetic(&id, Outcome::Success, "");
            live.send(LiveEvent::ToolEnd { result });
        }
        Ok(DelegationResult {
            agent: "claude".into(),
            status: DelegateStatus::Completed,
            summary: "done".into(),
            session_ref: None,
            usage: None,
            exit_code: Some(0),
            lost: false,
            trace_path: None,
        })
    }
}

/// A turn of an agent, as `turn` ends it.
async fn agent_turn(b: &mut Bench, agent: Agent) -> TurnOutcome {
    b.engine.push_user("do it", "user").unwrap();
    let never = CancellationToken::new();
    let done = b
        .engine
        .work_of(Arc::new(agent), order("claude", "do it"), &never);
    let mut done = done.await.unwrap();
    b.engine.note_changes().await.unwrap();
    done.uncovered = b.engine.unsaved.changed.iter().cloned().collect();
    b.engine.warn_of_others();
    done
}

#[tokio::test]
async fn an_ignored_file_that_an_agent_says_it_changed_goes_back_too() {
    let files = [
        ("set.local", "1\n"),
        ("out/a.js", "built\n"),
        (".env", "KEY=1\n"),
    ];
    let mut b = chat(commands(), &files).await;
    let agent = Agent {
        does: |project| {
            for (name, text) in [
                ("set.local", "2\n"),
                ("out/a.js", "patched\n"),
                ("out/new.js", "new\n"),
                (".env", "KEY=2\n"),
                ("other.local", "not told\n"),
            ] {
                std::fs::write(project.join(name), text).unwrap();
            }
        },
        says: &["set.local", "out/a.js", "out/new.js", ".env"],
    };
    let done = agent_turn(&mut b, agent).await;
    let (mut changed, uncovered) = names(&b, &done);
    changed.sort();
    assert_eq!(changed, [".env", "out/a.js", "out/new.js", "set.local"]);
    assert_eq!(uncovered, [".env", "other.local"]);
    let told = undo(&mut b).await;
    assert!(
        told.starts_with("1 message taken back, 3 files put back.\nNot put back"),
        "{told}"
    );
    assert!(told.contains("git ignores them") && told.contains(": other.local"));
    assert!(told.ends_with(": .env"), "{told}");
    assert_eq!(read(&b, "set.local").unwrap(), "1\n");
    assert_eq!(read(&b, "out/a.js").unwrap(), "built\n");
    assert!(read(&b, "out/new.js").is_none());
    assert_eq!(read(&b, ".env").unwrap(), "KEY=2\n");
    assert!(!is_kept(&b, "KEY=").await);
}

#[tokio::test]
async fn a_deny_rule_holds_for_an_ignored_file_that_an_agent_changed() {
    let mut config = commands();
    config.permissions.deny = vec!["edit(kept.local)".into()];
    let mut b = chat(config, &[("kept.local", "mine\n"), (".env", "KEY=1\n")]).await;
    let agent = Agent {
        does: |project| {
            for name in ["kept.local", ".env"] {
                std::fs::write(project.join(name), "its\n").unwrap();
            }
        },
        says: &["kept.local", ".env"],
    };
    let done = agent_turn(&mut b, agent).await;
    assert_eq!(names(&b, &done), (only(".env"), only(".env")));
    assert_eq!(read(&b, "kept.local").unwrap(), "mine\n");
    // Nobody can put that one back, so nobody says so.
    let mut events = b.engine.session.events().iter();
    let refused = events
        .find(|event| event.kind == "changes_refused")
        .unwrap();
    assert_eq!(refused.payload["restored"], false);
    let sent = context::transcript(&b.engine.messages, 100_000);
    let left = "NOT put back, because there is no copy from before: .env\n";
    assert!(
        sent.contains(left) && sent.contains("Some were put back"),
        "{sent}"
    );
}

#[tokio::test]
async fn a_failure_after_a_change_that_has_no_copy_is_unclear() {
    let mut config = commands();
    config.verify.test = Some("grep -q KEY=1 .env || { echo 'not ok 1 - key'; exit 1; }".into());
    let mut b = chat(config, &[(".env", "KEY=1\n")]).await;
    let agent = Agent {
        does: |project| std::fs::write(project.join(".env"), "KEY=2\n").unwrap(),
        says: &[".env"],
    };
    let done = agent_turn(&mut b, agent).await;
    assert_eq!((done.checks, done.unclear), (Status::Inconclusive, true));
}

#[tokio::test]
async fn a_session_that_did_not_look_for_ignored_files_says_so() {
    let mut b = chat(test_config(), &[]).await;
    turn(&mut b, vec![write("b.txt", "b")]).await;
    let file = b.engine.session.path().to_owned();
    let text = std::fs::read_to_string(&file).unwrap();
    // As an older version wrote it.
    std::fs::write(&file, text.replace(r#""uncovered":[],"#, "")).unwrap();
    let mut b = reopened(b, test_config()).await;
    let told = undo(&mut b).await;
    assert!(
        told.starts_with("1 message taken back, 1 file put back."),
        "{told}"
    );
    assert!(
        told.contains("Nobody knows whether files that git ignores"),
        "{told}"
    );
}

/// Says yes, and has a message for whoever works the first time.
struct Adds(Pending, AtomicBool);

#[async_trait]
impl Approver for Adds {
    async fn approve(&self, _: Wish) -> Approval {
        if !self.1.swap(true, Ordering::Relaxed) {
            self.0.add("and b", When::NextStep);
        }
        Approval::Once
    }
}

#[tokio::test]
async fn a_message_in_the_middle_has_its_own_ignored_files() {
    let mut b = chat(test_config(), &[("a.local", "a1\n"), ("b.local", "b1\n")]).await;
    let steps = vec![
        look("a.local"),
        look("b.local"),
        write("a.local", "a2\n"),
        write("b.local", "b2\n"),
        write("a.local", "a3\n"),
    ];
    b.engine.set_mode(Mode::Ask);
    let pending = b.engine.pending.clone();
    b.engine.consent.approver = Arc::new(Adds(pending, AtomicBool::new(false)));
    turn(&mut b, steps).await;
    assert_eq!(b.engine.earlier().len(), 2);
    let both = |b: &Bench| [read(b, "a.local"), read(b, "b.local")].map(Option::unwrap);
    assert_eq!(both(&b), ["a3\n", "b2\n"]);
    assert_eq!(
        undo(&mut b).await,
        "1 message taken back, 2 files put back."
    );
    assert_eq!(both(&b), ["a2\n", "b1\n"]);
    assert_eq!(undo(&mut b).await, "1 message taken back, 1 file put back.");
    assert_eq!(both(&b), ["a1\n", "b1\n"]);
}

#[tokio::test]
async fn a_turn_that_only_talked_or_built_leaves_no_word_about_files() {
    let mut b = chat(commands(), &[("out/a.js", "built\n")]).await;
    let steps = vec![sh(
        "mkdir -p target .varuna/x && echo x > target/x && echo x > .varuna/x/y",
    )];
    let done = turn(&mut b, steps).await;
    assert_eq!(names(&b, &done), (vec![], vec![]));
    let undone: Undone = b.engine.undo(None).await.unwrap();
    assert_eq!(undone.told("/undo"), "1 message taken back.");
}
