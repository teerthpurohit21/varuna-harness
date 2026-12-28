//! What the user writes in the middle of a turn, against a scripted model and a scripted agent.

use std::collections::VecDeque;
use std::sync::Mutex as StdMutex;

use async_trait::async_trait;
use futures::StreamExt;
use tokio::sync::mpsc::unbounded_channel;

use super::tests::{Script, assert_ledger_closed, bench, call, fails, say, test_config};
use super::*;
use crate::BackendErrorKind;
use crate::pending::{Pending, When};

type Act = fn(&Pending, &CancellationToken);

/// A model with somebody beside it: before each of its answers the user does something.
struct Model {
    script: StdMutex<VecDeque<(Act, Script)>>,
    seen: Arc<StdMutex<Vec<Request>>>,
    pending: Pending,
    cancel: CancellationToken,
}

#[async_trait]
impl ModelBackend for Model {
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
    async fn stream(&self, request: Request) -> Result<EventStream> {
        self.seen.lock().unwrap().push(request);
        let next = self.script.lock().unwrap().pop_front();
        let (act, script) = next.expect("no more answers were planned");
        act(&self.pending, &self.cancel);
        Ok(futures::stream::iter(script).boxed())
    }
}

struct Turn {
    engine: Engine,
    outcome: Result<TurnOutcome>,
    seen: Vec<Request>,
    _dir: tempfile::TempDir,
}

const NOTHING: Act = |_, _| {};

fn next_step(pending: &Pending, text: &str) {
    pending.add(text, When::NextStep);
}

async fn turn(config: Config, script: Vec<(Act, Script)>, strong: Vec<Script>) -> Turn {
    let mut b = bench(config, vec![], strong).await;
    let cancel = CancellationToken::new();
    let model = Model {
        script: StdMutex::new(script.into()),
        seen: b.seen.clone(),
        pending: b.engine.pending.clone(),
        cancel: cancel.clone(),
    };
    b.engine.router.insert("fake/main", Arc::new(model));
    let outcome = b.engine.turn("look at a.txt", &cancel).await;
    assert_ledger_closed(&b.engine);
    let seen = b.seen.lock().unwrap().clone();
    Turn {
        engine: b.engine,
        outcome,
        seen,
        _dir: b.dir,
    }
}

fn read() -> Script {
    call("read", json!({"path": "a.txt"}))
}

fn waiting(engine: &Engine) -> Vec<String> {
    let all = engine.pending.all().into_iter();
    all.map(|(text, _)| text).collect()
}

fn as_json(messages: &[Message]) -> Value {
    serde_json::to_value(messages).unwrap()
}

fn users_words(engine: &Engine) -> Vec<String> {
    let events = engine.session.events().iter();
    let said = events.filter(|e| e.kind == "user_message" && e.payload["source"] == "user");
    said.filter_map(|e| text(&e.payload, "text")).collect()
}

#[tokio::test]
async fn a_message_reaches_the_model_right_after_the_results_of_the_running_calls() {
    let script: Vec<(Act, Script)> = vec![
        (|p, _| next_step(p, "no, b.txt"), read()),
        (NOTHING, say("Then b.txt.")),
    ];
    let turn = turn(test_config(), script, vec![]).await;
    assert_eq!(turn.outcome.unwrap().text, "Then b.txt.");
    let [.., Message::Tool { results }, Message::User { text }] = &turn.seen[1].messages[..] else {
        panic!("{:?}", turn.seen[1].messages)
    };
    assert_eq!((results.len(), text.as_str()), (1, "no, b.txt"));
    assert!(waiting(&turn.engine).is_empty());
    assert_eq!(users_words(&turn.engine), ["look at a.txt", "no, b.txt"]);
    // A chat that is opened again has it at the same place.
    let again = rebuild(turn.engine.session.events());
    assert_eq!(as_json(&again), as_json(&turn.engine.messages));
}

#[tokio::test]
async fn the_chat_is_told_where_the_message_was_read() {
    let mut b = bench(test_config(), vec![read(), say("Done.")], vec![]).await;
    let (live, mut events) = unbounded_channel();
    b.engine.live = LiveSink::new(live);
    next_step(&b.engine.pending, "and b.txt");
    let never = CancellationToken::new();
    b.engine.turn("look at a.txt", &never).await.unwrap();
    let mut read = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let LiveEvent::Message { text } = event {
            read.push(text);
        }
    }
    assert_eq!(read, ["and b.txt"]);
}

#[tokio::test]
async fn what_is_for_later_for_the_chat_or_for_an_agent_is_not_read_by_the_model() {
    let script: Vec<(Act, Script)> = vec![
        (
            |p, _| {
                p.add("then the tests", When::Afterwards);
                next_step(p, "/verify");
                next_step(p, "@claude look too");
            },
            read(),
        ),
        (NOTHING, say("Done.")),
    ];
    let turn = turn(test_config(), script, vec![]).await;
    let left = ["then the tests", "/verify", "@claude look too"];
    assert_eq!(waiting(&turn.engine), left);
    assert_eq!(users_words(&turn.engine), ["look at a.txt"]);
}

#[tokio::test]
async fn a_message_after_the_last_step_is_left_for_the_next_turn() {
    let script: Vec<(Act, Script)> = vec![(|p, _| next_step(p, "and b.txt"), say("Done."))];
    let turn = turn(test_config(), script, vec![]).await;
    assert_eq!(turn.outcome.unwrap().stop, Stop::Done);
    assert_eq!(waiting(&turn.engine), ["and b.txt"]);
    assert_eq!(users_words(&turn.engine), ["look at a.txt"]);
}

#[tokio::test]
async fn a_message_does_not_make_the_turn_longer() {
    let more: (Act, Script) = (|p, _| next_step(p, "go on"), read());
    let config = Config {
        max_steps: 2,
        ..test_config()
    };
    let script = vec![more, (NOTHING, read())];
    let turn = turn(config, script, vec![]).await;
    assert_eq!(turn.outcome.unwrap().stop, Stop::StepLimit);
    assert_eq!(turn.seen.len(), 2);
}

#[tokio::test]
async fn a_stopped_turn_reads_nothing_more() {
    let stop: Act = |p, cancel| {
        next_step(p, "and b.txt");
        cancel.cancel();
    };
    let turn = turn(test_config(), vec![(stop, read())], vec![]).await;
    assert_eq!(turn.outcome.unwrap().stop, Stop::Cancelled);
    assert_eq!(waiting(&turn.engine), ["and b.txt"]);
}

#[tokio::test]
async fn words_that_no_model_has_answered_go_back_to_the_user() {
    let script: Vec<(Act, Script)> = vec![
        (
            |p, _| {
                next_step(p, "no, b.txt");
                next_step(p, "and c.txt");
            },
            read(),
        ),
        (
            |p, _| next_step(p, "quick"),
            fails(BackendErrorKind::InvalidRequest),
        ),
    ];
    let turn = turn(test_config(), script, vec![]).await;
    assert!(turn.outcome.is_err());
    assert_eq!(waiting(&turn.engine), ["no, b.txt", "and c.txt", "quick"]);
    let last = turn.engine.messages.last();
    assert!(matches!(last, Some(Message::Tool { .. })), "{last:?}");
    let again = rebuild(turn.engine.session.events());
    assert_eq!(as_json(&again), as_json(&turn.engine.messages));
}

#[tokio::test]
async fn a_stronger_model_gets_it_as_part_of_what_was_asked_for() {
    let mut config = test_config();
    config.verify.test = Some("grep -q good b.txt".into());
    config.roles.insert(Role::Escalate, "fake/strong".into());
    let write = |text: &str| call("write", json!({"path": "b.txt", "content": text}));
    let script: Vec<(Act, Script)> = vec![
        (|p, _| next_step(p, "it must say good"), write("bad")),
        (NOTHING, say("Done.")),
        (NOTHING, write("worse")),
        (NOTHING, say("Done again.")),
    ];
    let look = call("read", json!({"path": "b.txt"}));
    let strong = vec![look, write("good"), say("Now it does.")];
    let turn = turn(config, script, strong).await;
    assert_eq!(turn.outcome.unwrap().stop, Stop::Done);
    let packet = as_json(&turn.seen[4].messages).to_string();
    assert!(packet.contains("Earlier attempts"), "{packet}");
    assert!(packet.contains("it must say good"), "{packet}");
}

#[tokio::test]
async fn it_is_still_known_after_the_conversation_was_shortened() {
    let script: Vec<(Act, Script)> = vec![
        (|p, _| next_step(p, "keep the old names"), read()),
        (NOTHING, fails(BackendErrorKind::ContextOverflow)),
        (NOTHING, say("## Goal\nlook at a.txt")),
        (NOTHING, say("Done.")),
    ];
    let turn = turn(test_config(), script, vec![]).await;
    assert_eq!(turn.outcome.unwrap().text, "Done.");
    let last = as_json(&turn.seen.last().unwrap().messages).to_string();
    assert!(last.contains("replaced by this handoff"), "{last}");
    assert!(last.contains("keep the old names"), "{last}");
}

/// Only the answer about them says whether they are this turn's own.
#[tokio::test]
async fn nothing_new_is_read_while_the_model_is_asked_about_old_failures() {
    let mut config = test_config();
    config.verify.test = Some("echo old trouble; exit 1".into());
    let write = call("write", json!({"path": "b.txt", "content": "x"}));
    let script: Vec<(Act, Script)> = vec![
        (NOTHING, write),
        (NOTHING, say("Done.")),
        (|p, _| next_step(p, "and c.txt"), read()),
        (NOTHING, say("Those are not mine.")),
    ];
    let turn = turn(config, script, vec![]).await;
    assert_eq!(turn.outcome.unwrap().checks, Status::FailedBefore);
    assert_eq!(waiting(&turn.engine), ["and c.txt"]);
}

/// Reads one message in its run, if it can, and says what it was told.
struct Agent {
    reads: bool,
    pending: Pending,
}

#[async_trait]
impl AgentBackend for Agent {
    fn id(&self) -> &str {
        "codex"
    }
    fn family(&self) -> &str {
        "test"
    }
    fn available(&self) -> bool {
        true
    }
    fn takes_messages(&self) -> bool {
        self.reads
    }
    async fn run(
        &self,
        task: Delegation,
        _: LiveSink,
        _: CancellationToken,
    ) -> Result<DelegationResult> {
        next_step(&self.pending, "no, b.txt");
        next_step(&self.pending, "and c.txt");
        let told = match task.messages {
            Some(inbox) => {
                let told = inbox.next().await;
                inbox.taken();
                // The program ends before it takes the second one.
                inbox.next().await;
                told
            }
            None => "nothing".into(),
        };
        Ok(DelegationResult {
            agent: "codex".into(),
            status: DelegateStatus::Completed,
            summary: format!("I was told: {told}"),
            session_ref: None,
            usage: None,
            exit_code: Some(0),
            trace_path: None,
        })
    }
}

async fn agent(reads: bool) -> (Engine, String) {
    let mut config = test_config();
    config.permissions.allow = vec!["agent".into()];
    let mut b = bench(config, vec![], vec![]).await;
    let pending = b.engine.pending.clone();
    let agent = Arc::new(Agent { reads, pending });
    let never = CancellationToken::new();
    let work = b.engine.work_of(agent, "codex", "look at a.txt", &never);
    let text = work.await.unwrap().text;
    (b.engine, text)
}

#[tokio::test]
async fn an_agent_that_takes_messages_is_told_and_what_it_did_not_take_waits() {
    let (engine, answer) = agent(true).await;
    assert_eq!(answer, "I was told: no, b.txt");
    assert_eq!(users_words(&engine), ["look at a.txt", "no, b.txt"]);
    assert_eq!(waiting(&engine), ["and c.txt"]);
    let [Message::User { text }, Message::Assistant { .. }] = &engine.messages[..] else {
        panic!("{:?}", engine.messages)
    };
    assert!(text.ends_with("no, b.txt"), "before its answer: {text}");
}

#[tokio::test]
async fn an_agent_that_cannot_take_messages_leaves_them_waiting() {
    let (engine, answer) = agent(false).await;
    assert_eq!(answer, "I was told: nothing");
    assert_eq!(waiting(&engine), ["no, b.txt", "and c.txt"]);
}
