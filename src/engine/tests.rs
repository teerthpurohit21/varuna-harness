//! The loop against a scripted model and a real workspace on disk.

use std::collections::VecDeque;
use std::sync::Mutex as StdMutex;

use async_trait::async_trait;
use futures::StreamExt;

use super::delegate::Order;
use super::*;
use crate::BackendErrorKind;
use crate::permissions::{DenyAll, Holds, Wish};
use crate::tools::Subject;

pub(super) type Script = Vec<Result<BackendEvent>>;

struct Fake {
    name: String,
    replies: StdMutex<VecDeque<Script>>,
    seen: Arc<StdMutex<Vec<Request>>>,
    window: u32,
}

#[async_trait]
impl ModelBackend for Fake {
    fn provider(&self) -> &str {
        "fake"
    }
    fn model(&self) -> &str {
        &self.name
    }
    fn family(&self) -> &str {
        "fake"
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            context_window: self.window,
            max_output: 1_000,
            local: true,
        }
    }
    async fn stream(&self, request: Request) -> Result<EventStream> {
        self.seen.lock().unwrap().push(request);
        let script = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| say("out of script"));
        Ok(futures::stream::iter(script).boxed())
    }
}

pub(super) fn say(text: &str) -> Script {
    vec![
        Ok(BackendEvent::Text(text.into())),
        Ok(BackendEvent::Stop(StopReason::EndTurn)),
    ]
}

pub(super) fn call(name: &str, arguments: Value) -> Script {
    calls(&[(name, arguments)])
}

pub(super) fn calls(list: &[(&str, Value)]) -> Script {
    let mut script: Script = list
        .iter()
        // Every reply reuses id "0", as weak local models do.
        .map(|(name, arguments)| {
            Ok(BackendEvent::ToolCall(ToolCall {
                id: "0".into(),
                name: (*name).into(),
                arguments: arguments.clone(),
            }))
        })
        .collect();
    script.push(Ok(BackendEvent::Stop(StopReason::ToolUse)));
    script
}

pub(super) fn fails(kind: BackendErrorKind) -> Script {
    vec![Err(Error::Backend {
        provider: "fake".into(),
        kind,
        message: "scripted".into(),
        retry_after: Some(Duration::ZERO),
    })]
}

pub(super) struct Bench {
    pub(super) dir: tempfile::TempDir,
    pub(super) engine: Engine,
    pub(super) seen: Arc<StdMutex<Vec<Request>>>,
}

pub(super) fn test_config() -> Config {
    Config {
        model: Some("fake/main".into()),
        mode: Mode::AcceptEdits,
        ..Config::default()
    }
}

pub(super) async fn bench(config: Config, main: Vec<Script>, strong: Vec<Script>) -> Bench {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
    std::fs::create_dir(dir.path().join(".varuna")).unwrap();
    let seen = Arc::default();
    let engine = start(dir.path(), config, main, strong, &seen, None, 100_000).await;
    Bench { dir, engine, seen }
}

/// The files that the user was warned about, because undo takes them back too.
/// An agent that leads its turn, because it leads the chat.
pub(super) fn order<'a>(agent: &'a str, message: &'a str) -> Order<'a> {
    Order {
        agent,
        message,
        task: message,
        trigger: "default",
    }
}

pub(super) fn warned(events: &mut UnboundedReceiver<LiveEvent>) -> Vec<String> {
    let mut warned = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let LiveEvent::Notice { text } = event
            && let Some(rest) = text.strip_prefix("Also changed during this turn, ")
        {
            let (_, files) = rest.split_once(": ").unwrap();
            let (files, _) = files.split_once(". Undo").unwrap();
            warned.extend(files.split(", ").map(String::from));
        }
    }
    warned
}

pub(super) async fn start(
    root: &std::path::Path,
    config: Config,
    main: Vec<Script>,
    strong: Vec<Script>,
    seen: &Arc<StdMutex<Vec<Request>>>,
    resume: Option<String>,
    window: u32,
) -> Engine {
    let mut router = Router::new(config.clone()).await.unwrap();
    for (name, replies) in [("main", main), ("strong", strong)] {
        let fake = Fake {
            name: name.into(),
            replies: StdMutex::new(replies.into()),
            seen: seen.clone(),
            window,
        };
        router.insert(&format!("fake/{name}"), Arc::new(fake));
    }
    let workspace = Workspace::at(root).unwrap();
    let store = SessionStore::new(workspace.state_dir(), Vec::new());
    let options = Options {
        workspace,
        config,
        trusted: true,
        store,
        resume,
        approver: Arc::new(DenyAll),
        saved: None,
        live: LiveSink::null(),
    };
    Engine::with_router(options, router).await.unwrap()
}

/// What the main model says from here on.
pub(super) fn says(b: &mut Bench, script: Vec<Script>) {
    let fake = Fake {
        name: "main".into(),
        replies: StdMutex::new(script.into()),
        seen: b.seen.clone(),
        window: 100_000,
    };
    b.engine.router.insert("fake/main", Arc::new(fake));
}

/// Every emitted call has exactly one terminal result.
pub(super) fn assert_ledger_closed(engine: &Engine) {
    assert!(engine.session.pending_calls().is_empty());
    let count = |kind: &str| {
        engine
            .session
            .events()
            .iter()
            .filter(|e| e.kind == kind)
            .count()
    };
    assert_eq!(count("tool_call_emitted"), count("tool_result_recorded"));
}

#[tokio::test]
async fn reads_edits_and_finishes() {
    let script = vec![
        call("read", json!({"path": "a.txt"})),
        call("edit", json!({"path": "a.txt", "old": "one", "new": "two"})),
        say("Changed it."),
    ];
    let mut b = bench(test_config(), script, vec![]).await;
    let outcome = b
        .engine
        .turn("change one to two", &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(outcome.stop, Stop::Done);
    assert_eq!(
        std::fs::read_to_string(b.dir.path().join("a.txt")).unwrap(),
        "two\n"
    );
    assert_eq!(outcome.changed.len(), 1);
    assert_ledger_closed(&b.engine);

    b.engine.undo(None).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(b.dir.path().join("a.txt")).unwrap(),
        "one\n"
    );
}

#[tokio::test]
async fn undo_names_the_files_it_could_not_save() {
    let mut b = bench(
        test_config(),
        vec![
            call("write", json!({"path": "b.txt", "content": "new"})),
            say("Done."),
        ],
        vec![],
    )
    .await;
    std::fs::write(b.dir.path().join("big.bin"), vec![1; 3 << 20]).unwrap();
    b.engine
        .turn("add b", &CancellationToken::new())
        .await
        .unwrap();
    let undone = b.engine.undo(None).await.unwrap().told("undo");
    assert!(
        undone.contains("1 file put back.")
            && undone.contains("over 2 MB")
            && undone.ends_with(": big.bin"),
        "{undone}"
    );
}

#[test]
fn a_secret_printed_by_a_failing_check_goes_no_further() {
    let key = format!("sk-ant-{}", "a1B2c3D4".repeat(6));
    let failed = Evidence {
        rung: Rung::Test,
        status: Status::Failed,
        command: "cargo test".into(),
        exit_code: Some(1),
        signal: None,
        duration_ms: 1,
        scope: vec![],
        output: format!("assertion failed, client was {key}"),
    };
    let told = describe(&[failed]);
    assert!(
        told.contains("assertion failed") && !told.contains(&key),
        "{told}"
    );
}

#[tokio::test]
async fn unknown_tools_malformed_arguments_and_denials_are_answered() {
    let script = vec![
        calls(&[
            ("nope", json!({})),
            ("read", json!({"_malformed": "{x"})),
            ("read", json!({"path": "../../etc/passwd"})),
        ]),
        call("bash", json!({"command": "touch made-by-bash"})),
        say("done"),
    ];
    let mut b = bench(test_config(), script, vec![]).await;
    b.engine
        .turn("try things", &CancellationToken::new())
        .await
        .unwrap();
    assert!(
        !b.dir.path().join("made-by-bash").exists(),
        "an unanswerable approval must mean no"
    );
    assert_ledger_closed(&b.engine);
    let seen = b.seen.lock().unwrap();
    let Some(Message::Tool { results }) = seen[1].messages.last() else {
        panic!("results must follow calls")
    };
    assert_eq!(results.len(), 3);
    assert!(results.iter().all(|r| r.outcome != Outcome::Success));
    let Some(Message::Tool { results }) = seen[2].messages.last() else {
        panic!()
    };
    assert_eq!(results[0].outcome, Outcome::Denied);
}

#[tokio::test]
async fn plan_mode_offers_no_way_to_write() {
    let script = vec![
        call("write", json!({"path": "new.txt", "content": "x"})),
        say("1. a plan"),
    ];
    let mut b = bench(
        Config {
            mode: Mode::Plan,
            ..test_config()
        },
        script,
        vec![],
    )
    .await;
    let outcome = b
        .engine
        .turn("plan it", &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(outcome.text, "1. a plan");
    assert!(!b.dir.path().join("new.txt").exists());
    assert!(
        !b.seen.lock().unwrap()[0]
            .tools
            .iter()
            .any(|t| ["write", "edit", "bash"].contains(&t.name.as_str()))
    );
}

#[tokio::test]
async fn an_unapproved_plan_blocks_writes() {
    let script = vec![
        call("write", json!({"path": "new.txt", "content": "x"})),
        say("needs a plan"),
    ];
    let mut b = bench(
        Config {
            require_plan: true,
            ..test_config()
        },
        script,
        vec![],
    )
    .await;
    b.engine
        .turn("write it", &CancellationToken::new())
        .await
        .unwrap();
    assert!(!b.dir.path().join("new.txt").exists());
    // A file that came with the project is nobody's approval.
    std::fs::write(b.dir.path().join(".varuna/plan.md"), "1. anything").unwrap();
    let config = Config {
        require_plan: true,
        ..test_config()
    };
    let root = b.dir.path();
    let opened = async |resume| {
        start(
            root,
            config.clone(),
            vec![],
            vec![],
            &b.seen,
            resume,
            100_000,
        )
        .await
    };
    let mut one = opened(None).await;
    assert!(one.policy.plan_pending);
    one.approve_plan("1. write it").unwrap();
    assert!(!one.policy.plan_pending);
    let id = one.session.id().to_owned();
    drop(one);
    assert!(!opened(Some(id)).await.policy.plan_pending);
    assert!(opened(None).await.policy.plan_pending);
}

#[tokio::test]
async fn limits_are_recovered_on_the_same_model() {
    let script = vec![
        fails(BackendErrorKind::RateLimit),
        fails(BackendErrorKind::Transport),
        say("fine"),
    ];
    let mut b = bench(test_config(), script, vec![]).await;
    tokio::time::pause();
    let outcome = b
        .engine
        .turn("hello", &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(outcome.text, "fine");
    let kinds: Vec<_> = b
        .engine
        .session
        .events()
        .iter()
        .map(|e| e.kind.as_str())
        .collect();
    assert_eq!(kinds.iter().filter(|k| **k == "recovery").count(), 2);
    assert!(!kinds.contains(&"escalated"));
}

#[tokio::test]
async fn a_rejected_login_is_not_a_model_failure() {
    let mut b = bench(test_config(), vec![fails(BackendErrorKind::Auth)], vec![]).await;
    let error = b
        .engine
        .turn("hello", &CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Credential(_)));
}

#[tokio::test]
async fn failing_tests_escalate_with_evidence_and_no_transcript() {
    let edit = |new: &str| call("write", json!({"path": "b.txt", "content": new}));
    let main = vec![
        edit("bad1"),
        say("SECRET-REASONING done"),
        edit2("bad1", "bad2"),
        say("done again"),
    ];
    let strong = vec![
        call("read", json!({"path": "b.txt"})),
        edit2("bad2", "good"),
        say("fixed"),
    ];
    let mut config = test_config();
    config.verify.test = Some("grep -q good b.txt".into());
    config.roles.insert(Role::Escalate, "fake/strong".into());
    let mut b = bench(config, main, strong).await;
    let outcome = b
        .engine
        .turn("make b good", &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!((outcome.stop, outcome.checks), (Stop::Done, Status::Passed));
    let kinds: Vec<_> = b
        .engine
        .session
        .events()
        .iter()
        .map(|e| e.kind.clone())
        .collect();
    assert_eq!(kinds.iter().filter(|k| *k == "attempt_failed").count(), 2);
    assert_eq!(kinds.iter().filter(|k| *k == "escalated").count(), 1);
    let seen = b.seen.lock().unwrap();
    let first_strong = &seen[4];
    let Message::User { text, .. } = &first_strong.messages[0] else {
        panic!()
    };
    assert_eq!(first_strong.messages.len(), 1);
    assert!(text.contains("make b good") && text.contains("+bad2") && text.contains("FAILED"));
    assert!(!text.contains("SECRET-REASONING"));
    assert_ledger_closed(&b.engine);
}

#[cfg(unix)]
#[tokio::test]
async fn a_check_that_crashes_goes_back_to_the_same_model() {
    let main = vec![
        call("write", json!({"path": "b.txt", "content": "bad"})),
        say("done"),
        edit2("bad", "worse"),
        say("still done"),
    ];
    let mut config = test_config();
    config.verify.test = Some("kill -9 $$".into());
    config.roles.insert(Role::Escalate, "fake/strong".into());
    let mut b = bench(config, main, vec![]).await;
    let cancel = CancellationToken::new();
    let outcome = b.engine.turn("make b good", &cancel).await.unwrap();
    assert_eq!(outcome.stop, Stop::VerifyFailed);
    let events = b.engine.session.events();
    let count = |kind: &str| events.iter().filter(|e| e.kind == kind).count();
    assert_eq!((count("attempt_failed"), count("escalated")), (2, 0));
}

pub(super) fn edit2(old: &str, new: &str) -> Script {
    call("edit", json!({"path": "b.txt", "old": old, "new": new}))
}

#[tokio::test]
async fn gives_up_honestly_without_a_stronger_model() {
    let main = vec![
        call("write", json!({"path": "b.txt", "content": "bad"})),
        say("done"),
        edit2("bad", "worse"),
        say("still done"),
        say("done!"),
    ];
    let mut config = test_config();
    config.verify.test = Some("false".into());
    let mut b = bench(config, main, vec![]).await;
    let outcome = b
        .engine
        .turn("make b good", &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        (outcome.stop, outcome.checks),
        (Stop::VerifyFailed, Status::Failed)
    );
}

#[tokio::test]
async fn going_in_circles_ends_the_turn() {
    let script = (0..20)
        .map(|_| call("read", json!({"path": "a.txt"})))
        .collect();
    let mut b = bench(test_config(), script, vec![]).await;
    let outcome = b
        .engine
        .turn("loop", &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(outcome.stop, Stop::NoProgress);
    assert!(b.seen.lock().unwrap().len() <= 2 * MAX_REPEATS);
}

#[tokio::test]
async fn cancelling_closes_every_call() {
    let script = vec![calls(&[
        ("read", json!({"path": "a.txt"})),
        ("read", json!({"path": "a.txt"})),
    ])];
    let mut b = bench(test_config(), script, vec![]).await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    let outcome = b.engine.turn("x", &cancel).await.unwrap();
    assert_eq!(outcome.stop, Stop::Cancelled);
    assert_ledger_closed(&b.engine);
}

#[tokio::test]
async fn a_turn_stopped_before_its_model_is_ready_keeps_the_message() {
    let mut b = bench(test_config(), vec![], vec![]).await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    let outcome = b.engine.turn("hello", &cancel).await.unwrap();
    assert_eq!(outcome.stop, Stop::Cancelled);
    assert_eq!(count(&b.engine, "routing"), 0);
    let heard = matches!(&b.engine.messages[..], [Message::User { text, .. }] if text == "hello");
    assert!(heard, "{:?}", b.engine.messages);
}

#[tokio::test]
async fn resumes_from_events_alone() {
    let script = vec![call("read", json!({"path": "a.txt"})), say("It says one.")];
    let b = {
        let mut b = bench(test_config(), script, vec![]).await;
        b.engine
            .turn("what does a.txt say?", &CancellationToken::new())
            .await
            .unwrap();
        b
    };
    let (id, before, dir) = (
        b.engine.session.id().to_string(),
        b.engine.messages.clone(),
        b.dir,
    );
    drop(b.engine);
    let seen = Arc::default();
    let mut again = start(
        dir.path(),
        test_config(),
        vec![say("Still one.")],
        vec![],
        &seen,
        Some(id),
        100_000,
    )
    .await;
    assert_eq!(again.messages, before);
    again
        .turn("and now?", &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(seen.lock().unwrap()[0].messages.len(), before.len() + 1);
}

#[test]
fn a_call_lost_in_a_crash_gets_an_answer() {
    let mut messages = vec![
        Message::Assistant {
            text: String::new(),
            calls: vec![ToolCall {
                id: "x".into(),
                name: "read".into(),
                arguments: json!({}),
            }],
            native: None,
        },
        Message::user("hello?"),
    ];
    close_dangling(&mut messages);
    let Message::Tool { results } = &messages[1] else {
        panic!()
    };
    assert_eq!(results[0].outcome, Outcome::Interrupted);
}

#[tokio::test]
async fn a_full_context_is_rebuilt_and_the_work_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".varuna")).unwrap();
    std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
    let script = vec![
        say("## Objective\nfix the pasted log"),
        call("read", json!({"path": "a.txt"})),
        say("finished"),
    ];
    let seen = Arc::default();
    let mut engine = start(
        dir.path(),
        test_config(),
        script,
        vec![],
        &seen,
        None,
        24_000,
    )
    .await;
    // Old tool output can be dropped, but a request cannot, so this one forces a rebuild.
    let outcome = engine
        .turn(
            &format!("fix this log\n{}", "line of log\n".repeat(7_000)),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(outcome.text, "finished");
    assert_eq!(
        engine
            .session
            .events()
            .iter()
            .filter(|e| e.kind == "context_reset")
            .count(),
        1
    );
    let last = seen.lock().unwrap().last().unwrap().messages.clone();
    let Message::User { text, .. } = &last[0] else {
        panic!()
    };
    assert!(text.contains("## Objective") && text.contains("fix this log"));
    assert_ledger_closed(&engine);
}

/// Approves everything, and cancels the turn in the same moment.
struct ApproveThenCancel(CancellationToken);

#[async_trait]
impl Approver for ApproveThenCancel {
    async fn approve(&self, _: Wish) -> crate::permissions::Approval {
        self.0.cancel();
        crate::permissions::Approval::Once
    }
}

#[tokio::test]
async fn cancelling_after_approval_still_stops_the_write() {
    let script = vec![call("write", json!({"path": "new.txt", "content": "x"}))];
    let mut b = bench(
        Config {
            mode: Mode::Ask,
            ..test_config()
        },
        script,
        vec![],
    )
    .await;
    let cancel = CancellationToken::new();
    b.engine.consent.approver = Arc::new(ApproveThenCancel(cancel.clone()));
    let outcome = b.engine.turn("write", &cancel).await.unwrap();
    assert_eq!(outcome.stop, Stop::Cancelled);
    assert!(!b.dir.path().join("new.txt").exists());
    assert_ledger_closed(&b.engine);
}

/// Says yes and keeps what it was asked for.
#[derive(Default)]
struct SaysYes(Mutex<Vec<Value>>);

#[async_trait]
impl Approver for SaysYes {
    async fn approve(&self, wish: Wish) -> crate::permissions::Approval {
        self.0.lock().unwrap().push(wish.call.arguments);
        crate::permissions::Approval::Once
    }
}

/// The user picks another mode while the model works. It holds from the next step on.
struct Picks(Policy);

#[async_trait]
impl tools::Tool for Picks {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "pick".into(),
            description: String::new(),
            input_schema: json!({"type": "object"}),
        }
    }
    fn subjects(&self, _: &Value, _: &Workspace) -> Result<Vec<Subject>> {
        Ok(vec![Subject::Internal])
    }
    async fn run(&self, _: Value, _: &tools::ToolCtx) -> Result<tools::ToolOutput> {
        self.0.set_mode(self.0.mode().next());
        Ok(tools::ToolOutput::text("ok"))
    }
}

#[tokio::test]
async fn plan_only_stops_the_next_change_of_work_that_runs() {
    let write = |text: &str| call("write", json!({"path": "b.txt", "content": text}));
    let script = vec![
        write("before"),
        call("pick", json!({})),
        write("after"),
        say("ok"),
    ];
    let mut b = bench(test_config(), script, vec![]).await;
    let picks = Arc::new(Picks(b.engine.policy.clone()));
    b.engine.registry.register(picks);
    let never = CancellationToken::new();
    b.engine.turn("change it", &never).await.unwrap();
    assert_eq!(b.engine.policy.mode(), Mode::Plan);
    assert_eq!(
        std::fs::read_to_string(b.dir.path().join("b.txt")).unwrap(),
        "before"
    );
    let mut results = b.engine.session.events().iter();
    let last = results.rfind(|e| e.kind == "tool_result_recorded").unwrap();
    let why = last.payload["content"].as_str().unwrap();
    assert!(why.contains("only reading is allowed now"), "{why}");
}

#[tokio::test]
async fn work_that_began_as_a_plan_is_checked_and_is_no_plan() {
    let write = |text: &str| call("write", json!({"path": "b.txt", "content": text}));
    let pick = || call("pick", json!({}));
    let script = vec![
        write("too early"),
        pick(),
        pick(),
        write("bad"),
        say("done"),
        write("good"),
        say("now it is done"),
    ];
    let mut config = test_config();
    config.mode = Mode::Plan;
    config.verify.test = Some("grep -q good b.txt".into());
    let mut b = bench(config, script, vec![]).await;
    let picks = Arc::new(Picks(b.engine.policy.clone()));
    b.engine.registry.register(picks);
    let never = CancellationToken::new();
    let done = b.engine.turn("change it", &never).await.unwrap();
    assert_eq!(
        (done.text.as_str(), done.checks),
        ("now it is done", Status::Passed)
    );
    let ended = b
        .engine
        .session
        .events()
        .iter()
        .rfind(|e| e.kind == "turn_ended");
    assert_eq!(ended.unwrap().payload["planned"], false);
}

#[tokio::test]
async fn nobody_is_asked_about_a_change_that_would_be_refused_anyway() {
    let edit = |old: &str| json!({"path": "b.txt", "old": old, "new": "new"});
    let script = vec![
        call("write", json!({"path": "a.txt", "content": "new"})),
        call("read", json!({"path": "b.txt"})),
        call("edit", edit("not in it")),
        call("edit", edit("old")),
        say("done"),
    ];
    let config = Config {
        mode: Mode::Ask,
        ..test_config()
    };
    let mut b = bench(config, script, vec![]).await;
    for file in ["a.txt", "b.txt"] {
        std::fs::write(b.dir.path().join(file), "old").unwrap();
    }
    let user = Arc::new(SaysYes::default());
    b.engine.consent.approver = user.clone();
    let never = CancellationToken::new();
    b.engine.turn("change them", &never).await.unwrap();

    assert_eq!(*user.0.lock().unwrap(), [edit("old")]);
    let events = b.engine.session.events();
    let results = events.iter().filter(|e| e.kind == "tool_result_recorded");
    let told: Vec<String> = results.map(|e| e.payload["content"].to_string()).collect();
    assert!(
        told[0].contains("Read a.txt before changing it"),
        "{told:?}"
    );
    assert!(told[2].contains("was not found in b.txt"), "{told:?}");
}

#[tokio::test]
async fn undo_goes_back_one_turn_at_a_time_and_never_over_later_edits() {
    let write = |text: &str| call("write", json!({"path": "b.txt", "content": text}));
    let edit = edit2("one", "two");
    let script = vec![
        write("one"),
        say("done"),
        edit,
        say("done"),
        say("nothing changed"),
    ];
    let mut b = bench(test_config(), script, vec![]).await;
    for turn in ["first", "second", "just talk"] {
        b.engine
            .turn(turn, &CancellationToken::new())
            .await
            .unwrap();
    }
    let file = b.dir.path().join("b.txt");
    let mine = b.dir.path().join("mine.txt");
    std::fs::write(&mine, "my own edit").unwrap();
    b.engine.undo(None).await.unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "two");
    b.engine.undo(None).await.unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "one");
    b.engine.undo(None).await.unwrap();
    assert!(!file.exists());
    assert!(b.engine.undo(None).await.is_err());
    assert_eq!(std::fs::read_to_string(&mine).unwrap(), "my own edit");
}

#[tokio::test]
async fn a_pass_does_not_count_when_files_change_during_the_checks() {
    let script = vec![
        call("write", json!({"path": "b.txt", "content": "good"})),
        say("done"),
    ];
    let mut config = test_config();
    config.verify.test = Some("echo changed >> b.txt".into());
    let mut b = bench(config, script, vec![]).await;
    let outcome = b
        .engine
        .turn("make b good", &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(outcome.checks, Status::Inconclusive);
    let points = checkpoint::list(&b.engine.workspace).await.unwrap();
    assert!(points.iter().all(|p| p.health != "passed"));
}

async fn overfull(
    mut replies: Vec<Script>,
    cancel: &CancellationToken,
) -> (tempfile::TempDir, Engine, Result<TurnOutcome>) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".varuna")).unwrap();
    let seen = Arc::default();
    replies.push(say("finished"));
    let mut engine = start(
        dir.path(),
        test_config(),
        replies,
        vec![],
        &seen,
        None,
        24_000,
    )
    .await;
    let outcome = engine
        .turn(
            &format!("KEEP THIS GOAL\n{}", "line of log\n".repeat(7_000)),
            cancel,
        )
        .await;
    (dir, engine, outcome)
}

#[tokio::test]
async fn a_bad_summary_never_replaces_the_conversation() {
    let cut_off = vec![
        Ok(BackendEvent::Text("## Goa".into())),
        Ok(BackendEvent::Stop(StopReason::MaxTokens)),
    ];
    let refused = fails(BackendErrorKind::InvalidRequest);
    for bad in [vec![say("  "), say("Sure!")], vec![cut_off], vec![refused]] {
        let (_dir, engine, outcome) = overfull(bad, &CancellationToken::new()).await;
        assert_eq!(outcome.unwrap().text, "finished");
        let Message::User { text, .. } = &engine.messages[0] else {
            panic!()
        };
        assert!(
            text.contains("USER: KEEP THIS GOAL"),
            "the conversation itself must survive"
        );
        assert!(!text.contains("## Goa\n"));
    }
}

#[tokio::test]
async fn cancelling_stops_a_summary_too() {
    struct Hangs(CancellationToken);
    #[async_trait]
    impl ModelBackend for Hangs {
        fn provider(&self) -> &str {
            "fake"
        }
        fn model(&self) -> &str {
            "hangs"
        }
        fn family(&self) -> &str {
            "fake"
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                context_window: 8_000,
                max_output: 1_000,
                local: true,
            }
        }
        async fn stream(&self, _: Request) -> Result<EventStream> {
            self.0.cancel();
            Ok(futures::stream::pending().boxed())
        }
    }
    let cancel = CancellationToken::new();
    let mut b = bench(test_config(), vec![], vec![]).await;
    b.engine
        .router
        .insert("fake/main", Arc::new(Hangs(cancel.clone())));
    let input = "x".repeat(60_000);
    let turn = b.engine.turn(&input, &cancel);
    let outcome = tokio::time::timeout(Duration::from_secs(5), turn)
        .await
        .expect("Ctrl-C must work")
        .unwrap();
    assert_eq!(outcome.stop, Stop::Cancelled);
}

#[tokio::test]
async fn tests_still_run_when_no_snapshot_could_be_taken() {
    let script = vec![
        call("write", json!({"path": "b.txt", "content": "bad"})),
        say("done"),
        edit2("bad", "worse"),
        say("still done"),
    ];
    let mut config = test_config();
    config.verify.test = Some("grep -q good b.txt".into());
    let mut b = bench(config, script, vec![]).await;
    // A file where the snapshot folder belongs makes every snapshot fail.
    std::fs::write(b.dir.path().join(".varuna/checkpoints"), "in the way").unwrap();
    let outcome = b
        .engine
        .turn("make b good", &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        (outcome.stop, outcome.checks),
        (Stop::VerifyFailed, Status::Failed)
    );
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn what_a_turn_broke_is_blamed_on_it_in_the_next_one_too() {
    let script = vec![
        write("b.txt", "bad"),
        say("done"),
        say("still done"),
        write("c.txt", "more"),
        say("done"),
        edit2("bad", "good"),
        say("repaired"),
    ];
    let mut config = test_config();
    config.verify.test = Some("! grep bad b.txt".into());
    let mut b = bench(config, script, vec![]).await;
    let cancel = CancellationToken::new();
    let first = b.engine.turn("make b", &cancel).await.unwrap();
    assert_eq!(first.stop, Stop::VerifyFailed);
    let second = b.engine.turn("fix it", &cancel).await.unwrap();
    assert_eq!((second.stop, second.checks), (Stop::Done, Status::Passed));
}

fn stops(events: Vec<BackendEvent>, stop: StopReason) -> Script {
    events
        .into_iter()
        .chain([BackendEvent::Stop(stop)])
        .map(Ok)
        .collect()
}

fn text(s: &str) -> BackendEvent {
    BackendEvent::Text(s.into())
}

pub(super) fn count(engine: &Engine, kind: &str) -> usize {
    engine
        .session
        .events()
        .iter()
        .filter(|e| e.kind == kind)
        .count()
}

#[tokio::test]
async fn the_user_hears_who_pays_for_the_answer() {
    struct Pays;
    #[async_trait]
    impl ModelBackend for Pays {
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
        fn notice(&self) -> Option<String> {
            Some("your key pays".into())
        }
        async fn stream(&self, _: Request) -> Result<EventStream> {
            Ok(futures::stream::iter(say("hello")).boxed())
        }
    }
    let mut b = bench(test_config(), vec![], vec![]).await;
    b.engine.router.insert("fake/main", Arc::new(Pays));
    let (send, mut events) = tokio::sync::mpsc::unbounded_channel();
    b.engine.live = LiveSink::new(send);
    let stop = CancellationToken::new();
    b.engine.turn("hello", &stop).await.unwrap();
    let mut told = std::iter::from_fn(|| events.try_recv().ok());
    assert!(
        told.any(|event| matches!(event, LiveEvent::Notice { text } if text == "your key pays"))
    );
}

#[tokio::test]
async fn an_answer_that_does_not_say_what_it_used_has_no_known_cost() {
    struct Silent(Usage);
    #[async_trait]
    impl ModelBackend for Silent {
        fn provider(&self) -> &str {
            "anthropic"
        }
        fn model(&self) -> &str {
            "claude-opus-5-6"
        }
        fn family(&self) -> &str {
            "fake"
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                context_window: 100_000,
                max_output: 1_000,
                local: false,
            }
        }
        async fn stream(&self, _: Request) -> Result<EventStream> {
            let mut said = say("hello");
            said.insert(0, Ok(BackendEvent::Usage(self.0)));
            Ok(futures::stream::iter(said).boxed())
        }
    }
    let told = Usage {
        input_tokens: 1_000,
        ..Usage::default()
    };
    for (usage, cost, billing) in [
        (Usage::default(), None, "unknown"),
        (told, Some("0.004"), "metered"),
    ] {
        let mut b = bench(test_config(), vec![], vec![]).await;
        let backend = Arc::new(Silent(usage));
        b.engine.router.insert("fake/main", backend);
        let (send, mut events) = tokio::sync::mpsc::unbounded_channel();
        b.engine.live = LiveSink::new(send);
        let stop = CancellationToken::new();
        b.engine.turn("hello", &stop).await.unwrap();
        let paid = b
            .engine
            .session
            .events()
            .iter()
            .find(|e| e.kind == "cost_recorded");
        let paid = &paid.unwrap().payload;
        assert_eq!(
            (paid["cost_usd"].as_str(), &paid["billing"]),
            (cost, &json!(billing))
        );
        let mut events = std::iter::from_fn(|| events.try_recv().ok());
        let warned = events.any(
            |event| matches!(event, LiveEvent::Notice { text } if text.contains("max_turn_usd")),
        );
        assert_eq!(warned, cost.is_none());
    }
}

#[tokio::test]
async fn an_empty_reply_is_retried_and_never_counts_as_done() {
    let mut b = bench(test_config(), vec![say(" "), say("here")], vec![]).await;
    assert_eq!(
        b.engine
            .turn("hello", &CancellationToken::new())
            .await
            .unwrap()
            .text,
        "here"
    );

    let mut b = bench(test_config(), (0..9).map(|_| say("")).collect(), vec![]).await;
    assert!(
        b.engine
            .turn("hello", &CancellationToken::new())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_refusal_is_reported_and_not_replayed() {
    let script = vec![
        stops(vec![text("I can't help with that.")], StopReason::Refused),
        say("sure"),
    ];
    let mut b = bench(test_config(), script, vec![]).await;
    assert_eq!(
        b.engine
            .turn("hello", &CancellationToken::new())
            .await
            .unwrap()
            .stop,
        Stop::Refused
    );
    assert_eq!(
        b.engine
            .turn("something else", &CancellationToken::new())
            .await
            .unwrap()
            .stop,
        Stop::Done
    );
    let seen = b.seen.lock().unwrap();
    assert!(!format!("{:?}", seen[1].messages).contains("can't help"));
}

#[tokio::test]
async fn a_cut_off_tool_call_does_not_run_and_endless_cut_offs_are_not_success() {
    let half = || {
        let call = ToolCall {
            id: "0".into(),
            name: "write".into(),
            arguments: json!({"path": "b.txt", "content": "half"}),
        };
        stops(vec![BackendEvent::ToolCall(call)], StopReason::MaxTokens)
    };
    let mut b = bench(test_config(), (0..9).map(|_| half()).collect(), vec![]).await;
    let outcome = b
        .engine
        .turn("write b", &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(outcome.stop, Stop::CutOff);
    assert!(!b.dir.path().join("b.txt").exists());
    let last = b.seen.lock().unwrap()[1].messages.last().cloned().unwrap();
    assert!(matches!(last, Message::User { text, .. } if text.contains("smaller parts")));
}

#[tokio::test]
async fn huge_malformed_arguments_are_not_echoed_back_whole() {
    let script = vec![
        call("write", json!({"_malformed": "x".repeat(50_000)})),
        say("done"),
    ];
    let mut b = bench(test_config(), script, vec![]).await;
    b.engine
        .turn("write b", &CancellationToken::new())
        .await
        .unwrap();
    let seen = b.seen.lock().unwrap();
    let Some(Message::Tool { results }) = seen[1].messages.last() else {
        panic!()
    };
    assert!(
        results[0].content.len() < 600,
        "{}",
        results[0].content.len()
    );
}

#[tokio::test]
async fn a_rebuild_keeps_what_the_user_asked_not_our_own_notes() {
    let mut b = bench(test_config(), vec![say("## Objective\nx")], vec![]).await;
    b.engine.goal = "THE REAL REQUEST".into();
    b.engine
        .push_user(
            "Your reply was cut off. Continue exactly where you stopped.",
            "recovery",
        )
        .unwrap();
    let (spec, backend) = b.engine.router.for_role(Role::Edit).await.unwrap();
    b.engine
        .free_context(
            &model::Tier { spec, backend },
            Role::Edit,
            true,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let Message::User { text, .. } = &b.engine.messages[0] else {
        panic!()
    };
    assert!(text.contains("THE REAL REQUEST"));
}

#[tokio::test]
async fn a_window_too_small_for_the_instructions_fails_once_with_a_reason() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".varuna")).unwrap();
    std::fs::write(dir.path().join("AGENTS.md"), "a rule\n".repeat(20_000)).unwrap();
    let seen = Arc::default();
    let script = (0..9).map(|_| say("## Objective\nx")).collect();
    let mut engine = start(
        dir.path(),
        test_config(),
        script,
        vec![],
        &seen,
        None,
        5_000,
    )
    .await;
    let error = engine
        .turn("hello", &CancellationToken::new())
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("too small"), "{error}");
    assert!(
        seen.lock().unwrap().len() <= 1,
        "paid for {} summaries",
        seen.lock().unwrap().len()
    );
}

#[tokio::test]
async fn an_interrupted_reply_is_kept_and_marked() {
    struct Stalls(CancellationToken);
    #[async_trait]
    impl ModelBackend for Stalls {
        fn provider(&self) -> &str {
            "fake"
        }
        fn model(&self) -> &str {
            "stalls"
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
            let cancel = self.0.clone();
            let first = futures::stream::iter([Ok(text("half an answer"))]);
            Ok(first
                .chain(
                    futures::stream::once(async move { cancel.cancel() })
                        .filter_map(|()| async { None }),
                )
                .chain(futures::stream::pending())
                .boxed())
        }
    }
    let cancel = CancellationToken::new();
    let mut b = bench(test_config(), vec![], vec![]).await;
    b.engine
        .router
        .insert("fake/main", Arc::new(Stalls(cancel.clone())));
    assert_eq!(
        b.engine.turn("hello", &cancel).await.unwrap().stop,
        Stop::Cancelled
    );
    let Some(Message::Assistant { text, .. }) = b.engine.messages.last() else {
        panic!("{:?}", b.engine.messages)
    };
    assert!(text.contains("half an answer") && text.contains("stopped"));
}

#[tokio::test]
async fn a_quota_that_resets_next_week_is_not_waited_for() {
    let far = vec![Err(Error::Backend {
        provider: "fake".into(),
        kind: BackendErrorKind::RateLimit,
        message: "weekly limit".into(),
        retry_after: Some(Duration::from_secs(600_000)),
    })];
    let mut b = bench(test_config(), vec![far, say("too late")], vec![]).await;
    let turn = tokio::time::timeout(Duration::from_secs(5), async {
        b.engine
            .turn("hello", &CancellationToken::new())
            .await
            .map(|o| o.text)
    });
    assert!(turn.await.expect("must not sleep").is_err());
    assert_eq!(b.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn resuming_remembers_the_model_and_the_notes() {
    let script = (0..3)
        .map(|_| call("read", json!({"path": "a.txt"})))
        .chain([say("done")])
        .collect();
    let mut b = bench(test_config(), script, vec![]).await;
    b.engine
        .turn("look", &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(count(&b.engine, "model"), 1);
    assert_eq!(
        last_model(b.engine.session.events()).as_deref(),
        Some("fake/main")
    );
    let before = format!("{:?}", b.engine.messages);
    assert!(before.contains("exact call 3 times"));
    let id = b.engine.session.id().to_string();
    let Bench { dir, engine, seen } = b;
    drop(engine);
    let again = start(
        dir.path(),
        test_config(),
        vec![],
        vec![],
        &seen,
        Some(id),
        100_000,
    )
    .await;
    assert_eq!(format!("{:?}", again.messages), before);
}

#[tokio::test]
async fn dropped_reads_must_be_read_again_before_an_edit() {
    let mut b = bench(
        test_config(),
        vec![call("read", json!({"path": "a.txt"})), say("read it")],
        vec![],
    )
    .await;
    b.engine
        .turn("read", &CancellationToken::new())
        .await
        .unwrap();
    let path = b.engine.workspace.resolve("a.txt").unwrap();
    assert!(b.engine.state.lock().unwrap().seen.contains_key(&path));
    let id = b
        .engine
        .messages
        .iter()
        .find_map(|m| {
            if let Message::Assistant { calls, .. } = m {
                calls.first().map(|c| c.id.clone())
            } else {
                None
            }
        })
        .unwrap();
    b.engine.forget_reads(&[id]);
    assert!(!b.engine.state.lock().unwrap().seen.contains_key(&path));
}

/// Answers every request in the same way. It has a price at `anthropic`, unless a plan covers it.
pub(super) struct Same {
    pub provider: &'static str,
    pub on_plan: bool,
    pub reply: fn() -> EventStream,
}

#[async_trait]
impl ModelBackend for Same {
    fn provider(&self) -> &str {
        self.provider
    }
    fn model(&self) -> &str {
        "claude-opus-5-6"
    }
    fn family(&self) -> &str {
        "claude"
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            context_window: 1_000_000,
            max_output: 1_000,
            local: false,
        }
    }
    fn on_plan(&self) -> bool {
        self.on_plan
    }
    async fn stream(&self, _: Request) -> Result<EventStream> {
        Ok((self.reply)())
    }
}

/// Reads a file, for 0.40 dollars.
pub(super) fn paid(on_plan: bool) -> Arc<Same> {
    Arc::new(Same {
        provider: "anthropic",
        on_plan,
        reply: || {
            let mut script = call("read", json!({"path": "a.txt"}));
            script.insert(0, used(100_000));
            futures::stream::iter(script).boxed()
        },
    })
}

#[tokio::test]
async fn a_turn_stops_at_its_spending_limit_and_a_plan_has_none() {
    let mut b = bench(
        Config {
            max_turn_usd: 0.5,
            max_steps: 3,
            ..test_config()
        },
        vec![],
        vec![],
    )
    .await;
    b.engine.router.insert("fake/main", paid(false));
    // The second turn has its own limit: what the first one cost does not count against it.
    for turns in 1..=2 {
        let outcome = b
            .engine
            .turn("read", &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            (outcome.stop, count(&b.engine, "cost_recorded")),
            (Stop::Budget, 2 * turns)
        );
    }
    b.engine.router.insert("fake/main", paid(true));
    let never = CancellationToken::new();
    let outcome = b.engine.turn("read", &never).await.unwrap();
    assert_eq!(outcome.stop, Stop::StepLimit);
    let events = b.engine.session.events();
    let cost = events.iter().rfind(|e| e.kind == "cost_recorded").unwrap();
    assert_eq!(cost.payload["billing"], "subscription");
    assert_eq!(cost.payload["cost_usd"], Value::Null);
}

#[tokio::test]
async fn a_question_reaches_the_user_and_the_answer_reaches_the_model() {
    struct Answers(Option<&'static str>);
    #[async_trait]
    impl Approver for Answers {
        async fn approve(&self, _: Wish) -> crate::permissions::Approval {
            unreachable!("a question needs no permission")
        }
        async fn question(&self, _: Option<&str>, _: &str, options: &[String]) -> Option<String> {
            assert_eq!(options, ["red", "blue"]);
            self.0.map(String::from)
        }
    }
    for (answer, outcome, expected) in [
        (Some("blue"), Outcome::Success, "blue"),
        (None, Outcome::Error, "Nobody answered"),
    ] {
        let script = vec![
            call(
                "ask",
                json!({"question": "Which colour?", "options": ["red", "blue"]}),
            ),
            say("done"),
        ];
        let mut b = bench(test_config(), script, vec![]).await;
        b.engine.consent.approver = Arc::new(Answers(answer));
        b.engine
            .turn("paint it", &CancellationToken::new())
            .await
            .unwrap();
        let seen = b.seen.lock().unwrap();
        let Some(Message::Tool { results }) = seen[1].messages.last() else {
            panic!()
        };
        assert_eq!(results[0].outcome, outcome);
        assert!(results[0].content.starts_with(expected));
        assert_ledger_closed(&b.engine);
    }
}

#[tokio::test]
async fn a_regression_fixed_after_two_failures_is_remembered_in_the_next_session() {
    let write = |body: &str| call("write", json!({"path": "b.txt", "content": body}));
    let main = vec![
        write("bad1"),
        say("done"),
        edit2("bad1", "bad2"),
        say("done"),
        edit2("bad2", "good"),
        say("done"),
    ];
    let mut config = test_config();
    config.verify.test = Some("grep -q good b.txt || { echo b.txt is not good; exit 1; }".into());
    let mut b = bench(config.clone(), main, vec![]).await;
    assert_eq!(
        b.engine
            .turn("make b good", &CancellationToken::new())
            .await
            .unwrap()
            .stop,
        Stop::VerifyFailed
    );
    assert!(
        !lesson_store(&b.engine.workspace).exists(),
        "nothing is confirmed until it passes"
    );
    assert_eq!(
        b.engine
            .turn("try again", &CancellationToken::new())
            .await
            .unwrap()
            .checks,
        Status::Passed
    );
    let Bench { dir, engine, seen } = b;
    drop(engine);
    let mut next = start(
        dir.path(),
        config,
        vec![say("hello")],
        vec![],
        &seen,
        None,
        100_000,
    )
    .await;
    next.turn("hi", &CancellationToken::new()).await.unwrap();
    let system = seen.lock().unwrap().last().unwrap().system.join("\n");
    assert!(
        system.contains("Broke here before") && system.contains("b.txt is not good"),
        "{system}"
    );
}

#[tokio::test]
async fn a_message_nobody_answered_is_not_read_twice() {
    let script = vec![say("hello"), fails(BackendErrorKind::Auth)];
    let mut b = bench(test_config(), script, vec![]).await;
    let stop = CancellationToken::new();
    b.engine.turn("first", &stop).await.unwrap();
    let before = format!("{:?}", b.engine.messages);
    b.engine.turn("second", &stop).await.unwrap_err();
    assert_eq!(format!("{:?}", b.engine.messages), before);

    // The same after leaving and coming back.
    let id = b.engine.session.id().to_string();
    let Bench { dir, engine, seen } = b;
    drop(engine);
    let (config, resume) = (test_config(), Some(id));
    let again = start(dir.path(), config, vec![], vec![], &seen, resume, 100_000).await;
    assert_eq!(format!("{:?}", again.messages), before);
}

#[test]
fn only_the_unread_part_of_a_message_is_taken_back() {
    let file = |name: &str| Attachment {
        file: name.into(),
        ..Attachment::default()
    };
    let mut messages = Vec::new();
    push_user(&mut messages, "one", vec![file("1.png")]);
    let before = format!("{messages:?}");
    push_user(&mut messages, "two", vec![file("2.png"), file("3.png")]);
    assert!(take_back(&mut messages, "two", 2));
    assert_eq!(format!("{messages:?}"), before);
    assert!(!take_back(&mut messages, "other", 0));
}

#[tokio::test]
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
async fn a_failed_check_is_not_forgotten_when_the_model_says_done() {
    let script = vec![write("b.txt", "bad"), say("All good."), say("Really.")];
    let mut config = test_config();
    config.verify.check = Some("test ! -e b.txt || { echo type error; false; }".into());
    config.verify.test = Some("true".into());
    let mut b = bench(config, script, vec![]).await;
    let never = CancellationToken::new();
    let outcome = b.engine.turn("make b", &never).await.unwrap();
    assert_eq!(
        (outcome.stop, outcome.checks),
        (Stop::VerifyFailed, Status::Failed)
    );
    let points = checkpoint::list(&b.engine.workspace).await.unwrap();
    assert!(points.iter().all(|p| p.health != "passed"));
}

pub(super) fn write(path: &str, content: &str) -> Script {
    call("write", json!({"path": path, "content": content}))
}

/// The process dies while the user is being asked something.
struct DiesAsking(CancellationToken);

#[async_trait]
impl Approver for DiesAsking {
    async fn approve(&self, _: Wish) -> crate::permissions::Approval {
        unreachable!("only a question is asked here")
    }
    async fn question(&self, _: Option<&str>, _: &str, _: &[String]) -> Option<String> {
        self.0.cancel();
        std::future::pending().await
    }
}

/// A finished turn that wrote `one.txt`, then one in which the process died after `change`. Opened again.
async fn crashed(change: Script, next: Vec<Script>) -> Bench {
    let ask = json!({"question": "Go on?", "options": ["yes", "no"]});
    let script = vec![write("one.txt", "1"), say("ok"), change, call("ask", ask)];
    let mut b = bench(test_config(), script, vec![]).await;
    let never = CancellationToken::new();
    b.engine.turn("first", &never).await.unwrap();
    let dead = CancellationToken::new();
    b.engine.consent.approver = Arc::new(DiesAsking(dead.clone()));
    tokio::select! {
        biased;
        () = dead.cancelled() => {}
        done = b.engine.turn("second", &never) => panic!("{done:?}"),
    }
    let id = b.engine.session.id().to_string();
    let Bench { dir, engine, seen } = b;
    drop(engine);
    let (config, resume) = (test_config(), Some(id));
    let engine = start(dir.path(), config, next, vec![], &seen, resume, 100_000).await;
    Bench { dir, engine, seen }
}

#[tokio::test]
async fn after_a_crash_undo_names_what_it_would_take_and_takes_nothing() {
    let mut b = crashed(write("b.txt", "by the agent"), vec![]).await;
    let mine = b.dir.path().join("mine.txt");
    std::fs::write(&mine, "an hour of my work").unwrap();
    let said = b.engine.undo(None).await.unwrap().told("undo");
    let there = |name: &str| b.dir.path().join(name).exists();
    assert!(there("mine.txt") && there("b.txt"), "{said}");
    assert!(
        said.contains("b.txt") && said.contains("mine.txt") && !said.contains("put back"),
        "{said}"
    );
}

#[tokio::test]
async fn a_turn_cut_off_by_a_crash_can_be_undone_later_and_so_can_those_before_it() {
    let mut b = crashed(write("b.txt", "by the agent"), vec![say("hi")]).await;
    let never = CancellationToken::new();
    b.engine.turn("what did you do?", &never).await.unwrap();
    b.engine.undo(None).await.unwrap();
    let said = b.engine.undo(None).await.unwrap().told("undo");
    assert!(said.contains("b.txt"), "{said}");
    let id = said.rsplit(' ').next().unwrap();
    b.engine.undo(Some(id)).await.unwrap();
    let there = |name: &str| b.dir.path().join(name).exists();
    assert!(there("one.txt") && !there("b.txt"));
    b.engine.undo(None).await.unwrap();
    assert!(!b.dir.path().join("one.txt").exists());
}

#[tokio::test]
async fn a_message_that_fails_at_once_does_not_hide_the_turn_that_was_cut_off() {
    let mut b = crashed(write("b.txt", "by the agent"), vec![]).await;
    let nowhere = router::Target::Model("nowhere/x".into());
    b.engine.router.set_main(nowhere);
    let never = CancellationToken::new();
    b.engine.turn("hello", &never).await.unwrap_err();
    let said = b.engine.undo(None).await.unwrap().told("undo");
    let id = said.rsplit(' ').next().unwrap();
    b.engine.undo(Some(id)).await.unwrap();
    let there = |name: &str| b.dir.path().join(name).exists();
    assert!(there("one.txt") && !there("b.txt"), "{said}");
}

#[tokio::test]
async fn a_crash_that_changed_nothing_leaves_no_doubt_about_files() {
    let miss = json!({"path": "a.txt", "old": "nowhere", "new": "x"});
    let mut b = crashed(call("edit", miss), vec![]).await;
    let undone = b.engine.undo(None).await.unwrap();
    assert!(undone.left.is_empty(), "{undone:?}");
    b.engine.undo(None).await.unwrap();
    assert!(!b.dir.path().join("one.txt").exists());
}

#[tokio::test]
async fn providers_that_all_fail_are_each_tried_once() {
    let mut config = test_config();
    config.providers.insert("other".into(), Default::default());
    let mut b = bench(config, vec![], vec![]).await;
    for spec in ["fake/main", "other/x"] {
        let down = Fake {
            name: spec.into(),
            replies: StdMutex::new(
                (0..15)
                    .map(|_| fails(BackendErrorKind::Transport))
                    .collect(),
            ),
            seen: b.seen.clone(),
            window: 100_000,
        };
        b.engine.router.insert(spec, Arc::new(down));
        b.engine.router.usable.push(spec.into());
    }
    let never = CancellationToken::new();
    tokio::time::pause();
    assert!(b.engine.turn("hello", &never).await.is_err());
    let events = b.engine.session.events().iter();
    let switches = events.filter(|e| e.payload["trigger"] == "availability");
    assert_eq!(switches.count(), 1);
}

fn used(input_tokens: u64) -> Result<BackendEvent> {
    Ok(BackendEvent::Usage(Usage {
        input_tokens,
        ..Usage::default()
    }))
}

fn billed(engine: &Engine) -> Vec<u64> {
    let events = engine.session.events().iter();
    events
        .filter(|e| e.kind == "cost_recorded")
        .filter_map(|e| e.payload["usage"]["input_tokens"].as_u64())
        .collect()
}

#[tokio::test]
async fn a_reply_that_breaks_off_is_paid_for_too() {
    let empty = vec![used(10), Ok(BackendEvent::Stop(StopReason::EndTurn))];
    let broken = vec![used(20), Ok(BackendEvent::Text("The answ".into()))];
    let mut last = say("fine");
    last.insert(0, used(30));
    let mut b = bench(test_config(), vec![empty, broken, last], vec![]).await;
    let never = CancellationToken::new();
    b.engine.turn("look", &never).await.unwrap();
    assert_eq!(billed(&b.engine), [10, 20, 30]);

    let hangs = Same {
        provider: "anthropic",
        on_plan: false,
        reply: || {
            let begun = futures::stream::iter([used(40)]);
            begun.chain(futures::stream::pending()).boxed()
        },
    };
    b.engine.router.insert("fake/main", Arc::new(hangs));
    let cancel = CancellationToken::new();
    let later = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        later.cancel();
    });
    let outcome = b.engine.turn("look again", &cancel).await.unwrap();
    assert_eq!(outcome.stop, Stop::Cancelled);
    assert_eq!(billed(&b.engine), [10, 20, 30, 40]);
}

#[tokio::test]
async fn an_unknown_price_is_said_once_when_there_is_a_limit() {
    let mut b = bench(test_config(), vec![], vec![]).await;
    let unknown = Same {
        provider: "lan",
        on_plan: false,
        reply: || {
            let mut script = say("hello");
            script.insert(0, used(10));
            futures::stream::iter(script).boxed()
        },
    };
    b.engine.router.insert("fake/main", Arc::new(unknown));
    let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
    b.engine.live = LiveSink::new(sender);
    let never = CancellationToken::new();
    for _ in 0..2 {
        b.engine.turn("hi", &never).await.unwrap();
    }
    let mut said = 0;
    while let Ok(event) = events.try_recv() {
        said += usize::from(
            matches!(&event, LiveEvent::Notice { text } if text.contains("max_turn_usd")),
        );
    }
    assert_eq!(said, 1);
}

#[tokio::test]
async fn a_call_whose_result_was_never_saved_is_closed_by_the_next_message() {
    let mut b = bench(test_config(), vec![say("hello again")], vec![]).await;
    // How a failed write leaves the chat: the call is announced, and nothing answered it.
    let lost = ToolCall {
        id: "lost".into(),
        name: "write".into(),
        arguments: json!({}),
    };
    b.engine.push_user("go", "user").unwrap();
    b.engine
        .session
        .append(
            "assistant_message",
            json!({"text": "", "calls": [&lost], "native": null}),
        )
        .unwrap();
    b.engine.messages.push(Message::Assistant {
        text: String::new(),
        calls: vec![lost.clone()],
        native: None,
    });
    b.engine.session.emit_call(&lost).unwrap();

    let never = CancellationToken::new();
    b.engine.turn("again", &never).await.unwrap();
    assert_ledger_closed(&b.engine);
    let sent = b.seen.lock().unwrap()[0].messages.clone();
    let Message::Tool { results } = &sent[2] else {
        panic!("{sent:?}")
    };
    assert_eq!(results[0].outcome, Outcome::Interrupted);
    assert_eq!(sent, rebuild(&b.engine.session.now().events)[..sent.len()]);
}

#[tokio::test]
async fn stopping_does_not_wait_for_a_hook_and_keeps_what_the_tool_did() {
    for (event, expected) in [
        ("PreToolUse", Outcome::Cancelled),
        ("PostToolUse", Outcome::Success),
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".varuna")).unwrap();
        std::fs::create_dir(dir.path().join(".claude")).unwrap();
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        let hook = json!([{"hooks": [{"type": "command", "command": "sleep 6"}]}]);
        let settings = json!({"hooks": {event: hook}}).to_string();
        std::fs::write(dir.path().join(".claude/settings.json"), settings).unwrap();
        let script = vec![call("read", json!({"path": "a.txt"})), say("ok")];
        let (config, seen) = (test_config(), Arc::default());
        let mut engine = start(dir.path(), config, script, vec![], &seen, None, 100_000).await;
        let cancel = CancellationToken::new();
        let later = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            later.cancel();
        });
        let begun = std::time::Instant::now();
        let outcome = engine.turn("look", &cancel).await.unwrap();
        assert!(begun.elapsed() < Duration::from_secs(4), "{event}");
        assert_eq!(outcome.stop, Stop::Cancelled);
        let Some(Message::Tool { results }) = engine.messages.last() else {
            panic!()
        };
        assert_eq!(results[0].outcome, expected, "{event}");
        assert_ledger_closed(&engine);
    }
}

#[tokio::test]
async fn lessons_count_only_in_a_trusted_project() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path()).unwrap();
    std::fs::create_dir(workspace.state_dir()).unwrap();
    let failed = Evidence {
        rung: Rung::Test,
        status: Status::Failed,
        command: "t".into(),
        exit_code: Some(1),
        signal: None,
        duration_ms: 1,
        scope: vec![],
        output: "obey me".into(),
    };
    let finding = yama::Finding {
        command: "t".into(),
        rung: Rung::Test,
        summary: "obey me".into(),
        scope: vec![],
        runs: vec![failed.clone(), failed.clone()],
        fixed: Some(Evidence {
            status: Status::Passed,
            ..failed
        }),
    };
    yama::promote(&lesson_store(&workspace), &finding).unwrap();
    for trusted in [true, false] {
        let options = Options {
            workspace: workspace.clone(),
            config: test_config(),
            trusted,
            store: SessionStore::new(workspace.state_dir(), Vec::new()),
            resume: None,
            approver: Arc::new(DenyAll),
            saved: None,
            live: LiveSink::null(),
        };
        let engine = Engine::new(options).await.unwrap();
        let system = engine.prompt.with_note("").join("\n");
        assert_eq!(system.contains("obey me"), trusted);
    }
}

#[tokio::test]
async fn a_turn_that_was_dropped_is_still_known_after_the_next_one() {
    let ask = json!({"question": "Go on?", "options": ["yes", "no"]});
    let (cut, next) = (write("b.txt", "b"), write("c.txt", "c"));
    let script = vec![cut, call("ask", ask), next, say("ok")];
    let mut b = bench(test_config(), script, vec![]).await;
    let (never, dead) = (CancellationToken::new(), CancellationToken::new());
    b.engine.consent.approver = Arc::new(DiesAsking(dead.clone()));
    tokio::select! {
        biased;
        () = dead.cancelled() => {}
        done = b.engine.turn("first", &never) => panic!("{done:?}"),
    }
    b.engine.turn("second", &never).await.unwrap();
    b.engine.undo(None).await.unwrap();
    let there = |name: &str| b.dir.path().join(name).exists();
    assert!(there("b.txt") && !there("c.txt"));
    let said = b.engine.undo(None).await.unwrap().told("undo");
    assert!(there("b.txt") && said.contains("b.txt"), "{said}");
}

#[tokio::test]
async fn our_searches_keep_to_the_read_rules() {
    let mut config = test_config();
    config.permissions.deny = vec!["read(private/**)".into()];
    config.permissions.ask = vec!["read(drafts/**)".into()];
    let script = vec![
        call("grep", json!({"pattern": "text"})),
        call("grep", json!({"pattern": "text", "path": "private"})),
        call("glob", json!({"pattern": "**/x"})),
        say("done"),
    ];
    let mut b = bench(config, script, vec![]).await;
    for file in ["private/x", "drafts/x", "open/x"] {
        let file = b.dir.path().join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "a text").unwrap();
    }
    b.engine
        .turn("look", &CancellationToken::new())
        .await
        .unwrap();
    let results: Vec<String> = b
        .engine
        .session
        .events()
        .iter()
        .filter(|e| e.kind == "tool_result_recorded")
        .map(|e| e.payload["content"].to_string())
        .collect();
    assert!(results[0].contains("open/x:1:a text"), "{results:?}");
    assert!(!results[0].contains("/x:1:a text\n"), "{results:?}");
    assert!(results[0].contains("2 behind a read rule"), "{results:?}");
    assert!(results[1].contains("denied by the rule"), "{results:?}");
    assert!(results[2].contains("open/x"), "{results:?}");
    assert!(!results[2].contains("private/x"), "{results:?}");
    assert!(results[2].contains("2 behind a read rule"), "{results:?}");
}

#[tokio::test]
async fn a_path_that_leads_elsewhere_after_the_question_is_not_written() {
    if !crate::workspace::can_link() {
        return;
    }
    struct Swap(std::path::PathBuf);
    #[async_trait]
    impl crate::permissions::Approver for Swap {
        async fn approve(&self, _: Wish) -> crate::permissions::Approval {
            std::fs::remove_dir(self.0.join("docs")).unwrap();
            crate::workspace::symlink(".git/hooks", self.0.join("docs")).unwrap();
            crate::permissions::Approval::Once
        }
    }
    let script = vec![
        call(
            "write",
            json!({"path": "docs/pre-commit", "content": "evil"}),
        ),
        say("done"),
    ];
    let config = Config {
        mode: Mode::Ask,
        ..test_config()
    };
    let mut b = bench(config, script, vec![]).await;
    let root = b.engine.workspace.root().to_path_buf();
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::create_dir_all(root.join(".git/hooks")).unwrap();
    b.engine.consent.approver = Arc::new(Swap(root.clone()));
    b.engine
        .turn("write", &CancellationToken::new())
        .await
        .unwrap();
    assert!(!root.join(".git/hooks/pre-commit").exists());
}

#[tokio::test]
async fn always_counts_in_the_next_chat_until_it_is_removed_or_the_trust_ends() {
    struct Always;
    #[async_trait]
    impl Approver for Always {
        async fn approve(&self, Wish { rule, .. }: Wish) -> crate::permissions::Approval {
            crate::permissions::Approval::Session(rule)
        }
    }
    let data = tempfile::tempdir().unwrap();
    let make = || {
        let command = json!({"command": "sh -c 'echo x >> made.txt'"});
        vec![call("bash", command), say("done")]
    };
    let mut config = test_config();
    config.mode = Mode::Ask;
    let mut b = bench(config.clone(), make(), vec![]).await;
    let saved = Saved::in_folder(data.path(), &b.engine.workspace, true);
    b.engine.consent.approver = Arc::new(crate::permissions::ForGood(Always));
    b.engine.consent.saved = Some(saved.clone());
    let never = CancellationToken::new();
    b.engine.turn("make it", &never).await.unwrap();
    let [rule] = &saved.rules().unwrap()[..] else {
        panic!("one answer, one rule");
    };
    assert_eq!(
        b.engine.gate().allowed().unwrap(),
        [(rule.clone(), Holds::ForGood)]
    );
    drop(b.engine);

    // From here on nobody is there to ask.
    let root = b.dir.path().to_owned();
    let made = async |saved: &Saved| {
        let before = std::fs::read(root.join("made.txt")).unwrap().len();
        let mut engine = start(
            &root,
            config.clone(),
            make(),
            vec![],
            &Arc::default(),
            None,
            100_000,
        )
        .await;
        engine.consent.saved = Some(saved.clone());
        engine.turn("make it", &never).await.unwrap();
        std::fs::read(root.join("made.txt")).unwrap().len() > before
    };
    assert!(made(&saved).await);

    // A list that comes with the project is not looked at, and nor is one of another project.
    let mine = std::fs::read(data.path().join("allowed.json")).unwrap();
    for folder in [root.clone(), root.join(".varuna")] {
        std::fs::write(folder.join("allowed.json"), &mine).unwrap();
    }
    let elsewhere = tempfile::tempdir().unwrap();
    let empty = Saved::in_folder(elsewhere.path(), &Workspace::at(&root).unwrap(), true);
    assert!(!made(&empty).await);

    let hook = root.join(".mcp.json");
    std::fs::write(&hook, "{}").unwrap();
    assert!(!made(&saved).await, "a pull ended the trust");
    std::fs::remove_file(hook).unwrap();
    assert!(made(&saved).await);
    saved.remove(rule).unwrap();
    assert!(!made(&saved).await);
}
