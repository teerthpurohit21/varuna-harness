//! What the user writes in the middle of a turn, against a scripted model and a scripted agent.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Mutex as StdMutex;

use async_trait::async_trait;
use futures::StreamExt;
use tokio::sync::mpsc::unbounded_channel;

use super::tests::{Script, assert_ledger_closed, bench, call, fails, order, say, test_config};
use super::*;
use crate::BackendErrorKind;
use crate::media::Media;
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
    dir: tempfile::TempDir,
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
        dir: b.dir,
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
    let [.., Message::Tool { results }, Message::User { text, .. }] = &turn.seen[1].messages[..]
    else {
        panic!("{:?}", turn.seen[1].messages)
    };
    assert_eq!((results.len(), text.as_str()), (1, "no, b.txt"));
    assert!(waiting(&turn.engine).is_empty());
    assert_eq!(users_words(&turn.engine), ["look at a.txt", "no, b.txt"]);
    // A chat that is opened again has it at the same place.
    let again = rebuild(&turn.engine.session.now().events);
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
        if let LiveEvent::Message { text, .. } = event {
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
    let again = rebuild(&turn.engine.session.now().events);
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
        (NOTHING, say("## Objective\nlook at a.txt")),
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
#[cfg_attr(windows, ignore = "Windows has no guard for a check on a copy")]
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
        live: LiveSink,
        _: CancellationToken,
    ) -> Result<DelegationResult> {
        next_step(&self.pending, "no, b.txt");
        next_step(&self.pending, "and c.txt");
        std::fs::write(task.workdir.join("b.txt"), "red")?;
        live.send(LiveEvent::Text {
            text: "It is red.\n".into(),
        });
        let told = match task.messages {
            Some(inbox) => {
                let told = inbox.next().await;
                inbox.taken();
                tokio::task::yield_now().await;
                std::fs::write(task.workdir.join("b.txt"), "blue")?;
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
            lost: false,
            usage: None,
            exit_code: Some(0),
            trace_path: None,
        })
    }
}

async fn agent(reads: bool) -> (Engine, String, tempfile::TempDir) {
    agent_in(|_| {}, reads).await
}

async fn agent_in(prepare: fn(&Path), reads: bool) -> (Engine, String, tempfile::TempDir) {
    let mut config = test_config();
    config.permissions.allow = vec!["agent".into()];
    let mut b = bench(config, vec![], vec![]).await;
    prepare(b.dir.path());
    let pending = b.engine.pending.clone();
    let agent = Arc::new(Agent { reads, pending });
    let never = CancellationToken::new();
    let work = b
        .engine
        .work_of(agent, order("codex", "look at a.txt"), &never);
    let text = work.await.unwrap().text;
    (b.engine, text, b.dir)
}

#[tokio::test]
async fn an_agent_that_takes_messages_is_told_and_what_it_did_not_take_waits() {
    let (engine, answer, _dir) = agent(true).await;
    assert_eq!(answer, "I was told: no, b.txt");
    assert_eq!(users_words(&engine), ["look at a.txt", "no, b.txt"]);
    assert_eq!(waiting(&engine), ["and c.txt"]);
    let said = json!([
        {"role": "user", "text": "look at a.txt"},
        {"role": "assistant", "text": "It is red.", "calls": [], "native": null},
        {"role": "user", "text": "no, b.txt"},
        {"role": "assistant", "text": "I was told: no, b.txt", "calls": [], "native": null},
    ]);
    assert_eq!(as_json(&engine.messages), said);
    let again = rebuild(&engine.session.now().events);
    assert_eq!(as_json(&again), said, "also when the chat is opened again");
}

#[tokio::test]
async fn an_agent_that_cannot_take_messages_leaves_them_waiting() {
    let (engine, answer, _dir) = agent(false).await;
    assert_eq!(answer, "I was told: nothing");
    assert_eq!(waiting(&engine), ["no, b.txt", "and c.txt"]);
}

fn write(content: &str) -> Script {
    call("write", json!({"path": "b.txt", "content": content}))
}

fn edit(old: &str, new: &str) -> Script {
    call("edit", json!({"path": "b.txt", "old": old, "new": new}))
}

/// Takes the last message back. Which one it was, what the file is now, and what the model still knows.
async fn undo(turn: &mut Turn) -> (String, String, String) {
    let undone = turn.engine.undo(None).await.unwrap();
    let file = std::fs::read_to_string(turn.dir.path().join("b.txt")).unwrap_or_default();
    let chat = context::transcript(&turn.engine.messages, 100_000);
    (undone.message.unwrap().said, file, chat)
}

#[tokio::test]
async fn undo_takes_back_the_correction_first_and_then_the_message_before_it() {
    let script: Vec<(Act, Script)> = vec![
        (|p, _| next_step(p, "no, blue"), write("red")),
        (NOTHING, edit("red", "blue")),
        (NOTHING, say("It is BLUE.")),
    ];
    let mut turn = turn(test_config(), script, vec![]).await;
    assert_eq!(turn.outcome.as_ref().unwrap().changed.len(), 1);

    let (said, file, chat) = undo(&mut turn).await;
    assert_eq!((said.as_str(), file.as_str()), ("no, blue", "red"));
    assert!(
        chat.contains("look at a.txt") && !chat.contains("BLUE"),
        "{chat}"
    );
    let (said, file, chat) = undo(&mut turn).await;
    assert_eq!((said.as_str(), file.as_str()), ("look at a.txt", ""));
    assert!(chat.is_empty(), "{chat}");

    for expected in ["red", "blue"] {
        turn.engine.redo().await.unwrap();
        let file = std::fs::read_to_string(turn.dir.path().join("b.txt"));
        assert_eq!(file.unwrap(), expected);
    }
}

/// The correction changed nothing itself, and the change before it is not the correction's.
#[tokio::test]
async fn a_correction_without_changes_is_taken_back_alone() {
    let script: Vec<(Act, Script)> = vec![
        (|p, _| next_step(p, "is that all?"), write("red")),
        (|p, _| next_step(p, "really?"), read()),
        (NOTHING, say("Yes.")),
    ];
    let mut turn = turn(test_config(), script, vec![]).await;
    for (message, file) in [
        ("really?", "red"),
        ("is that all?", "red"),
        ("look at a.txt", ""),
    ] {
        let (said, now, _) = undo(&mut turn).await;
        assert_eq!((said.as_str(), now.as_str()), (message, file));
    }
}

/// A snapshot is taken before every command, also before one that changes nothing.
#[tokio::test]
async fn work_that_changed_nothing_before_a_correction_does_not_count_as_cut_off() {
    let mut config = test_config();
    config.permissions.allow.push("bash".into());
    let script: Vec<(Act, Script)> = vec![
        (
            |p, _| next_step(p, "is that all?"),
            call("bash", json!({"command": "true"})),
        ),
        (NOTHING, write("red")),
        (NOTHING, say("Yes.")),
    ];
    let mut turn = turn(config, script, vec![]).await;
    let changed =
        |engine: &Engine| -> Vec<bool> { engine.earlier().iter().map(|m| m.changed).collect() };
    assert_eq!(changed(&turn.engine), [false, true]);
    undo(&mut turn).await;
    assert_eq!(changed(&turn.engine), [false]);
}

/// The checks look at the whole turn, whatever undo can take back alone.
#[tokio::test]
async fn a_correction_hides_no_change_from_the_checks() {
    let mut config = test_config();
    config.verify.test = Some("grep -q good b.txt".into());
    let script: Vec<(Act, Script)> = vec![
        (|p, _| next_step(p, "is that all?"), write("good")),
        (NOTHING, say("Yes.")),
    ];
    let outcome = turn(config, script, vec![]).await.outcome.unwrap();
    assert_eq!((outcome.changed.len(), outcome.checks), (1, Status::Passed));
}

#[tokio::test]
async fn messages_that_got_no_answer_are_none_to_take_back() {
    let script: Vec<(Act, Script)> = vec![
        (
            |p, _| {
                next_step(p, "no, b.txt");
                next_step(p, "and c.txt");
            },
            write("red"),
        ),
        (NOTHING, fails(BackendErrorKind::InvalidRequest)),
    ];
    let mut turn = turn(test_config(), script, vec![]).await;
    let (said, file, _) = undo(&mut turn).await;
    assert_eq!((said.as_str(), file.as_str()), ("look at a.txt", ""));
}

#[tokio::test]
async fn what_an_agent_did_after_a_correction_is_taken_back_alone() {
    let (mut engine, _, dir) = agent(true).await;
    engine.note_changes().await.unwrap();
    let file = || std::fs::read_to_string(dir.path().join("b.txt")).unwrap_or_default();
    assert_eq!(file(), "blue");
    for (message, left, says) in [("no, b.txt", "red", true), ("look at a.txt", "", false)] {
        let undone = engine.undo(None).await.unwrap();
        assert_eq!(undone.message.unwrap().said, message);
        assert_eq!(file(), left);
        let chat = context::transcript(&engine.messages, 100_000);
        assert_eq!(chat.contains("It is red."), says, "{chat}");
    }
}

#[tokio::test]
async fn a_correction_says_too_that_an_agents_changes_could_not_be_saved() {
    // Git cannot make its repository there.
    let no_repository = |dir: &Path| std::fs::write(dir.join(".varuna/checkpoints"), "").unwrap();
    let (mut engine, _, dir) = agent_in(no_repository, true).await;
    engine.note_changes().await.unwrap();
    for message in ["no, b.txt", "look at a.txt"] {
        let undone = engine.undo(None).await.unwrap();
        let told = undone.told("/undo");
        assert!(told.contains("no undo point"), "{message}: {told}");
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join("b.txt")).unwrap(),
        "blue"
    );
}

/// `typed` is what the user wrote to begin the turn, for example the command of a skill.
#[tokio::test]
async fn a_correction_keeps_its_own_words_when_the_turn_began_with_a_command() {
    let mut b = bench(test_config(), vec![read(), say("Done.")], vec![]).await;
    next_step(&b.engine.pending, "and b.txt");
    b.engine.typed("/look");
    let never = CancellationToken::new();
    b.engine
        .turn("the text of the skill", &never)
        .await
        .unwrap();
    let said: Vec<String> = b.engine.earlier().into_iter().map(|m| m.said).collect();
    assert_eq!(said, ["/look", "and b.txt"]);
}

/// Put a picture into the box, as `[Image 1]`.
fn with_picture(engine: &Engine) {
    let media = Media {
        name: "a.png".into(),
        bytes: crate::picture::tests::png(40, 30),
        mime: "image/png",
        original: (40, 30),
        width: 40,
        height: 30,
        ..Media::default()
    };
    assert_eq!(engine.files.add(media, "a.png"), "Image 1");
}

#[tokio::test]
async fn a_picture_in_a_message_of_the_middle_is_seen_with_it() {
    let mut b = bench(test_config(), vec![read(), say("Done.")], vec![]).await;
    with_picture(&b.engine);
    let (live, mut events) = unbounded_channel();
    b.engine.live = LiveSink::new(live);
    next_step(&b.engine.pending, "no, like [Image 1]");
    let never = CancellationToken::new();
    b.engine.turn("look at a.txt", &never).await.unwrap();
    let mut shown = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let LiveEvent::Message { text, files, .. } = event {
            shown.push((text, files.len()));
        }
    }
    assert_eq!(shown, [("no, like [Image 1]".to_owned(), 1)]);
    {
        let seen = b.seen.lock().unwrap();
        let sent: Vec<_> = seen.iter().map(|request| request.media.len()).collect();
        assert_eq!(sent, [1, 1]);
        let Some(Message::User { text, .. }) = seen[0].messages.last() else {
            panic!("{:?}", seen[0].messages)
        };
        assert!(
            text.ends_with("\n\nno, like [Image 1]\n\n[Image 1 is a.png, 40x30]"),
            "{text}"
        );
    }
    let again = rebuild(&b.engine.session.now().events);
    assert_eq!(as_json(&again), as_json(&b.engine.messages));
}

#[tokio::test]
async fn a_file_that_the_working_model_cannot_take_waits_with_its_message() {
    let mut b = bench(test_config(), vec![read(), say("Done.")], vec![]).await;
    let long = Media {
        name: "long.pdf".into(),
        mime: crate::pdf::MIME,
        pages: 90,
        ..Media::default()
    };
    assert_eq!(b.engine.files.add(long, "long.pdf"), "PDF 1");
    let (live, mut events) = unbounded_channel();
    b.engine.live = LiveSink::new(live);
    next_step(&b.engine.pending, "no, like [PDF 1]");
    let never = CancellationToken::new();
    let outcome = b.engine.turn("look at a.txt", &never).await.unwrap();
    assert_eq!(outcome.stop, Stop::Done);
    assert_eq!(waiting(&b.engine), ["no, like [PDF 1]"]);
    let mut told = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let LiveEvent::Notice { text } = event {
            told.push(text);
        }
    }
    let told: Vec<_> = told.iter().filter(|text| text.contains("waits")).collect();
    assert_eq!(told.len(), 1, "once: {told:?}");
}

#[tokio::test]
async fn words_with_a_picture_wait_again_after_an_error() {
    let script = vec![fails(BackendErrorKind::Auth)];
    let mut b = bench(test_config(), script, vec![]).await;
    // Stopped, so it stays there without an answer, and the next words are added to it.
    let stopped = CancellationToken::new();
    stopped.cancel();
    b.engine.turn("earlier", &stopped).await.unwrap();
    with_picture(&b.engine);
    next_step(&b.engine.pending, "no, like [Image 1]");
    let never = CancellationToken::new();
    b.engine.turn("look at a.txt", &never).await.unwrap_err();
    assert_eq!(waiting(&b.engine), ["no, like [Image 1]"]);
    let again = rebuild(&b.engine.session.now().events);
    assert_eq!(as_json(&again), as_json(&b.engine.messages));
    let earlier = json!([{"role": "user", "text": "earlier"}]);
    assert_eq!(as_json(&again), earlier, "without its picture");
}

#[tokio::test]
async fn an_agent_at_work_does_not_read_a_message_with_a_picture() {
    let b = bench(test_config(), vec![], vec![]).await;
    with_picture(&b.engine);
    for (to_agent, reads) in [(true, false), (false, true)] {
        next_step(&b.engine.pending, "like [Image 1]");
        let reader = b.engine.reader(to_agent);
        assert_eq!(reader.next().is_some(), reads);
        drop(reader);
        b.engine.pending.forget("like [Image 1]");
    }
}
