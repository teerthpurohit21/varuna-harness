//! Checks that failed before the turn: who has to repair them, and who hears about them.

use std::path::Path;

use async_trait::async_trait;

use super::delegate::Order;
use super::shown::{Shown, shown};
use super::tests::{Bench, bench, call, count, edit2, fails, order, say, test_config, write};
use super::*;
use crate::BackendErrorKind;

/// One problem on every line with `bad` in it, in the words of a linter.
const PROBLEMS: &str =
    "grep -n bad list.txt | sed 's/^\\([0-9]*\\):/list.txt:\\1: /'; ! grep -q bad list.txt";

fn tested(command: &str) -> Config {
    let mut config = test_config();
    config.verify.test = Some(command.into());
    config
}

async fn turn(b: &mut Bench, message: &str) -> TurnOutcome {
    let never = CancellationToken::new();
    b.engine.turn(message, &never).await.unwrap()
}

/// The last thing that a model was told in this request, counted from the first one.
fn told(b: &Bench, request: usize) -> String {
    let seen = b.seen.lock().unwrap();
    match seen[request].messages.last() {
        Some(Message::User { text, .. }) => text.clone(),
        other => panic!("{other:?}"),
    }
}

/// It says what is wrong. A check that fails without a word is unclear, and nobody is asked about it.
const OLD: &str = "echo old trouble; exit 1";

fn requests(b: &Bench) -> usize {
    b.seen.lock().unwrap().len()
}

fn put(b: &Bench, name: &str, text: &str) {
    std::fs::write(b.dir.path().join(name), text).unwrap();
}

/// Nothing keeps a check on the earlier files from writing into the project there, so none is run.
#[cfg(windows)]
#[tokio::test]
async fn on_windows_a_failure_goes_back_once_and_nobody_knows_whether_it_is_old() {
    let script = vec![
        write("b.txt", "fine"),
        say("I made b."),
        say("The tests are not part of it."),
    ];
    let mut b = bench(tested(OLD), script, vec![]).await;
    let outcome = turn(&mut b, "make b").await;
    let ended = (outcome.stop, outcome.checks);
    assert_eq!(ended, (Stop::Done, Status::Inconclusive), "that is no pass");
    assert_eq!(requests(&b), 3, "it was asked once");
    let asked = told(&b, 2);
    assert!(asked.contains("nobody knows whether it did"), "{asked}");
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn an_old_failure_goes_back_once_and_is_blamed_on_nobody_when_nothing_follows() {
    let script = vec![
        write("b.txt", "fine"),
        say("I made b."),
        say("The tests are not part of it."),
    ];
    let mut config = tested(OLD);
    config.roles.insert(Role::Escalate, "fake/strong".into());
    let mut b = bench(config, script, vec![]).await;
    let outcome = turn(&mut b, "make b").await;
    assert_eq!(
        (outcome.stop, outcome.checks),
        (Stop::Done, Status::FailedBefore)
    );
    assert_eq!(requests(&b), 3, "it was asked once");
    let asked = told(&b, 2);
    assert!(asked.contains("old trouble"), "{asked}");
    assert!(asked.contains("failed before this work too"), "{asked}");
    assert!(asked.contains("change nothing"), "{asked}");
    // What was asked for is the answer. The rest is a line more.
    assert_eq!(outcome.text, "I made b.\n\nThe tests are not part of it.");
    for kind in ["attempt_failed", "escalated"] {
        assert_eq!(count(&b.engine, kind), 0, "{kind}");
    }
    assert!(b.engine.failed_tests.is_empty(), "no lesson comes of it");
    let points = checkpoint::list(&b.engine.workspace).await.unwrap();
    assert!(points.iter().all(|p| p.health != "passed"));
}

#[tokio::test]
async fn a_model_that_goes_on_has_the_old_failures_for_its_own() {
    let script = vec![
        write("b.txt", "bad"),
        say("done"),
        edit2("bad", "worse"),
        say("done again"),
    ];
    let mut b = bench(tested("grep good b.txt"), script, vec![]).await;
    let outcome = turn(&mut b, "make b good").await;
    assert_eq!(
        (outcome.stop, outcome.checks),
        (Stop::VerifyFailed, Status::Failed)
    );
    assert_eq!((requests(&b), count(&b.engine, "attempt_failed")), (4, 2));
}

#[tokio::test]
async fn a_repair_with_a_command_counts_as_going_on() {
    let copy = || call("bash", json!({"command": "cp a.txt b.txt"}));
    for (text, stop, checks) in [
        ("good", Stop::Done, Status::Passed),
        ("worse", Stop::VerifyFailed, Status::Failed),
    ] {
        let script = vec![write("b.txt", "bad"), say("done"), copy(), say("ok")];
        let mut config = tested("grep good b.txt");
        config.permissions.allow = vec!["bash(cp *)".into()];
        let mut b = bench(config, script, vec![]).await;
        put(&b, "a.txt", text);
        let outcome = turn(&mut b, "make b good").await;
        assert_eq!((outcome.stop, outcome.checks), (stop, checks), "{text}");
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_command_that_changes_nothing_is_no_repair() {
    let look = call("bash", json!({"command": "ls"}));
    let script = vec![write("b.txt", "fine"), say("done"), look, say("Not mine.")];
    let mut b = bench(tested(OLD), script, vec![]).await;
    let outcome = turn(&mut b, "make b").await;
    assert_eq!(
        (outcome.stop, outcome.checks),
        (Stop::Done, Status::FailedBefore)
    );
}

#[tokio::test]
async fn a_failure_that_nobody_can_place_goes_back_with_the_reason() {
    let script = vec![write("b.txt", "fine"), say("done"), say("Not mine.")];
    let mut b = bench(tested(OLD), script, vec![]).await;
    // A file where the snapshot folder belongs makes every snapshot fail.
    put(&b, ".varuna/checkpoints", "in the way");
    let outcome = turn(&mut b, "make b").await;
    assert_eq!(
        (outcome.stop, outcome.checks),
        (Stop::Done, Status::Inconclusive)
    );
    assert_eq!(requests(&b), 3);
    let asked = told(&b, 2);
    assert!(asked.contains("nobody knows"), "{asked}");
    assert!(asked.contains("no snapshot"), "{asked}");
}

#[tokio::test]
async fn a_chat_that_is_opened_again_says_as_well_that_a_failure_was_unclear() {
    let script = vec![write("b.txt", "fine"), say("done"), say("Not mine.")];
    let mut b = bench(tested(OLD), script, vec![]).await;
    put(&b, ".varuna/checkpoints", "in the way");
    assert!(turn(&mut b, "make b").await.unclear);
    let events: Vec<_> = b.engine.session.events().iter().collect();
    let mut ends = shown(&events)
        .into_iter()
        .filter_map(|moment| match moment.what {
            Shown::Ended(end) => end,
            _ => None,
        });
    assert!(ends.next_back().unwrap().unclear);
}

#[tokio::test]
async fn a_turn_without_a_change_is_not_asked_about_old_failures() {
    let look = call("bash", json!({"command": "ls"}));
    for script in [vec![say("It is a list.")], vec![look, say("It is a list.")]] {
        let steps = script.len();
        let mut b = bench(tested(OLD), script, vec![]).await;
        let outcome = turn(&mut b, "what is a.txt?").await;
        assert_eq!(outcome.checks, Status::Skipped);
        assert_eq!(requests(&b), steps);
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn new_failures_are_the_models_and_the_old_ones_beside_them_are_named() {
    let list = |text: &str| call("write", json!({"path": "list.txt", "content": text}));
    let script = vec![
        call("read", json!({"path": "list.txt"})),
        list("bad old\nbad new\n"),
        say("done"),
        list("bad old\nfine\n"),
        say("The new one is gone."),
        say("The old one is not part of it."),
    ];
    let mut b = bench(tested(PROBLEMS), script, vec![]).await;
    put(&b, "list.txt", "bad old\n");
    let outcome = turn(&mut b, "add a line").await;
    let blamed = told(&b, 3);
    let (new, old) = blamed.split_once("Not new").expect("both are named");
    assert!(new.contains("bad new") && !new.contains("bad old"), "{new}");
    assert!(old.contains("bad old") && !old.contains("bad new"), "{old}");
    let asked = told(&b, 5);
    assert!(asked.contains("bad old") && !asked.contains("bad new"));
    assert_eq!(
        (outcome.stop, outcome.checks),
        (Stop::Done, Status::FailedBefore)
    );
    assert_eq!(count(&b.engine, "attempt_failed"), 1);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn what_a_model_repaired_of_the_old_failures_is_said_beside_what_is_left() {
    let list = |text: &str| call("write", json!({"path": "list.txt", "content": text}));
    let script = |more: Vec<super::tests::Script>| {
        let read = call("read", json!({"path": "list.txt"}));
        let first = vec![read, list("fine\nbad two\nbad three\n"), say("done")];
        first.into_iter().chain(more).collect::<Vec<_>>()
    };
    let old = "bad one\nbad two\nbad three\n";

    let mut b = bench(tested(PROBLEMS), script(vec![say("Enough.")]), vec![]).await;
    put(&b, "list.txt", old);
    let outcome = turn(&mut b, "repair the first").await;
    let asked = told(&b, 3);
    assert!(
        asked.contains("No longer there: list.txt: bad one"),
        "{asked}"
    );
    assert!(asked.contains("2 problems, all there before"), "{asked}");
    assert_eq!(outcome.checks, Status::FailedBefore);

    // It goes on, and one is left in the end.
    let more = vec![
        list("fine\nfine\nbad three\n"),
        say("done"),
        list("fine\nfine too\nbad three\n"),
        say("I cannot do the last one."),
    ];
    let mut config = tested(PROBLEMS);
    config.escalate_after = 3;
    let mut b = bench(config, script(more), vec![]).await;
    put(&b, "list.txt", old);
    let outcome = turn(&mut b, "repair them").await;
    assert_eq!(
        (outcome.stop, outcome.checks),
        (Stop::VerifyFailed, Status::Failed)
    );
    let again = told(&b, 5);
    assert!(!again.contains("not there before your change"), "{again}");
    assert!(again.contains("bad three"), "{again}");
    assert!(
        again.contains("No longer there: list.txt: bad one, list.txt: bad two"),
        "{again}"
    );
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn work_that_was_done_stays_done_when_the_question_fails() {
    for broken in [
        fails(BackendErrorKind::InvalidRequest),
        fails(BackendErrorKind::Auth),
        vec![
            Ok(BackendEvent::Text("No.".into())),
            Ok(BackendEvent::Stop(StopReason::Refused)),
        ],
    ] {
        let script = vec![write("b.txt", "fine"), say("I made b."), broken];
        let mut b = bench(tested(OLD), script, vec![]).await;
        let outcome = turn(&mut b, "make b").await;
        assert_eq!(
            (outcome.stop, outcome.checks),
            (Stop::Done, Status::FailedBefore)
        );
        assert!(outcome.text.starts_with("I made b."), "{}", outcome.text);
        assert_eq!(outcome.changed.len(), 1);
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn no_step_is_left_for_the_question_at_the_step_limit() {
    let script = vec![write("b.txt", "fine"), say("I made b.")];
    let config = Config {
        max_steps: 2,
        ..tested(OLD)
    };
    let mut b = bench(config, script, vec![]).await;
    let outcome = turn(&mut b, "make b").await;
    assert_eq!(
        (outcome.stop, outcome.checks),
        (Stop::Done, Status::FailedBefore)
    );
}

/// Another program saves a file while the model answers.
struct Meanwhile(
    std::path::PathBuf,
    std::sync::Mutex<Vec<super::tests::Script>>,
);

#[async_trait]
impl ModelBackend for Meanwhile {
    fn provider(&self) -> &str {
        "fake"
    }
    fn model(&self) -> &str {
        "main"
    }
    fn family(&self) -> &str {
        "fake"
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            context_window: 100_000,
            max_output: 1_000,
            local: true,
        }
    }
    async fn stream(&self, _: Request) -> Result<EventStream> {
        let mut replies = self.1.lock().unwrap();
        if replies.len() == 1 {
            std::fs::write(&self.0, "the user's own\n").unwrap();
        }
        Ok(futures::StreamExt::boxed(futures::stream::iter(
            replies.remove(0),
        )))
    }
}

#[tokio::test]
async fn what_the_user_saves_meanwhile_is_not_taken_for_the_models_repair() {
    let mut b = bench(tested(OLD), vec![], vec![]).await;
    let script = vec![write("b.txt", "fine"), say("done"), say("Not mine.")];
    let users = b.dir.path().join("notes.txt");
    let model = Meanwhile(users, script.into());
    b.engine.router.insert("fake/main", Arc::new(model));
    let outcome = turn(&mut b, "make b").await;
    assert_eq!(outcome.stop, Stop::Done);
    assert_eq!(count(&b.engine, "attempt_failed"), 0);
}

type Act = fn(&Path) -> DelegateStatus;

/// Does the next of these at every start, and says what it was asked.
struct Agent {
    acts: std::sync::Mutex<Vec<Act>>,
    asked: std::sync::Mutex<Vec<String>>,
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
        _: LiveSink,
        _: CancellationToken,
    ) -> Result<DelegationResult> {
        self.asked.lock().unwrap().push(task.objective);
        let act = self.acts.lock().unwrap().remove(0);
        let summary = format!("answer {}", self.asked.lock().unwrap().len());
        Ok(DelegationResult {
            agent: "claude".into(),
            status: act(&task.workdir),
            summary,
            session_ref: Some("s".into()),
            usage: None,
            exit_code: Some(0),
            lost: false,
            trace_path: None,
        })
    }
}

/// An agent that works alone in a project with this test, and what it was asked.
async fn alone(
    test: &str,
    acts: Vec<fn(&Path) -> DelegateStatus>,
) -> (Engine, TurnOutcome, Vec<String>) {
    let mut config = tested(test);
    config.permissions.allow = vec!["agent".into()];
    let Bench {
        dir, mut engine, ..
    } = bench(config, vec![], vec![]).await;
    let agent = Arc::new(Agent {
        acts: acts.into(),
        asked: Default::default(),
    });
    let never = CancellationToken::new();
    let order = Order {
        message: "@claude do it",
        ..order("claude", "do it")
    };
    let turn = engine.work_of(agent.clone(), order, &never);
    let outcome = turn.await.unwrap();
    drop(dir);
    let asked = agent.asked.lock().unwrap().clone();
    (engine, outcome, asked)
}

fn writes(dir: &Path, text: &str) -> DelegateStatus {
    std::fs::write(dir.join("b.txt"), text).unwrap();
    DelegateStatus::Completed
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn an_agent_alone_is_asked_about_old_failures_in_the_same_way() {
    let nothing: fn(&Path) -> DelegateStatus = |_| DelegateStatus::Completed;
    let (_, outcome, asked) = alone(OLD, vec![|d| writes(d, "1"), nothing]).await;
    assert_eq!(
        (outcome.stop, outcome.checks),
        (Stop::Done, Status::FailedBefore)
    );
    assert_eq!(outcome.text, "answer 1\n\nanswer 2");
    let [_, question] = &asked[..] else {
        panic!("{asked:?}")
    };
    assert!(question.contains("old trouble"), "{question}");
    assert!(question.contains("change nothing"), "{question}");

    let good = "grep good b.txt";
    let (_, outcome, _) = alone(good, vec![|d| writes(d, "bad"), |d| writes(d, "good")]).await;
    assert_eq!((outcome.stop, outcome.checks), (Stop::Done, Status::Passed));

    let (_, outcome, asked) = alone(good, vec![|d| writes(d, "bad"), |d| writes(d, "worse")]).await;
    assert_eq!(
        (outcome.stop, outcome.checks),
        (Stop::VerifyFailed, Status::Failed)
    );
    assert_eq!(asked.len(), 2, "as many tries as for a new failure");

    // It breaks off after the question, when its work was done already.
    let (_, outcome, _) = alone(OLD, vec![|d| writes(d, "1"), |_| DelegateStatus::Failed]).await;
    assert_eq!(
        (outcome.stop, outcome.checks),
        (Stop::Done, Status::FailedBefore)
    );
}
