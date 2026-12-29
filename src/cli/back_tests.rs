use std::sync::Arc;

use crossterm::event::KeyCode::{Char, Down, Enter};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::super::chat::Did;
use super::super::chat::tests::{catch_up, chat, press, seen, wait, write};
use super::*;
use crate::config::Config;
use crate::engine::Options;
use crate::permissions::DenyAll;
use crate::protocol::{LiveEvent, LiveSink, Outcome, ToolCall, ToolResult};
use crate::session::SessionStore;
use crate::workspace::Workspace;

async fn engine(dir: &std::path::Path, resume: Option<String>) -> Engine {
    let workspace = Workspace::at(dir).unwrap();
    std::fs::create_dir_all(workspace.state_dir()).unwrap();
    let options = Options {
        store: SessionStore::new(workspace.state_dir(), Vec::new()),
        workspace,
        config: Config {
            model: Some("ollama/none".into()),
            ..Config::default()
        },
        trusted: false,
        resume,
        approver: Arc::new(DenyAll),
        saved: None,
        live: LiveSink::null(),
    };
    Engine::new(options).await.unwrap()
}

/// As the chat does it: the message, some work that only the window shows, a list of tasks, an answer.
fn turn(chat: &mut Chat, engine: &mut Engine, message: &str) {
    chat.echo(message);
    chat.begin_turn(engine.session.events().len());
    let said = json!({"text": message, "source": "user"});
    engine.session.append("user_message", said).unwrap();
    chat.say(&format!("  work for {message}"));
    let todos = json!([{"text": format!("task of {message}"), "status": "pending"}]);
    let call = ToolCall {
        id: format!("call of {message}"),
        name: "todo".into(),
        arguments: json!({"todos": todos}),
    };
    let asked = json!({"text": "", "calls": [call], "native": null});
    engine.session.append("assistant_message", asked).unwrap();
    engine.session.emit_call(&call).unwrap();
    let result = ToolResult {
        call_id: call.id,
        outcome: Outcome::Success,
        content: String::new(),
        diff: None,
        data: json!({"todos": todos}),
        attachments: Vec::new(),
    };
    engine.session.record_result(&result).unwrap();
    chat.view.todos = Todos::of(&engine.session.now().events);
    let used = engine.session.events().len();
    let size = json!({"used": used, "window": 100});
    engine.session.append("context", size).unwrap();
    let answer = format!("answer to {message}");
    chat.answer(&answer);
    let said = json!({"text": answer, "calls": [], "native": null});
    engine.session.append("assistant_message", said).unwrap();
}

#[tokio::test]
async fn a_message_that_comes_back_is_never_a_command() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = engine(dir.path(), None).await;
    let (mut chat, keys) = chat();
    // As `varuna run` or an older Varuna has saved it.
    turn(&mut chat, &mut engine, "!touch made.txt");
    undo(&mut chat, &mut engine, "").await.unwrap();
    assert!(!chat.input.is_for_shell());
    assert_eq!(chat.input.text(), "!touch made.txt");
    press(&keys, Enter);
    let sent = catch_up(&mut chat).await;
    assert_eq!(sent, Some(Did::Sent(" !touch made.txt".into())));
}

#[tokio::test]
async fn the_window_shows_the_conversation_as_it_is_after_going_back() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = engine(dir.path(), None).await;
    let (mut chat, _keys) = chat();
    turn(&mut chat, &mut engine, "first");
    let size = context(&engine.session.now().events);
    turn(&mut chat, &mut engine, "second");
    let whole = seen(&mut chat);

    chat.echo("/undo");
    undo(&mut chat, &mut engine, "").await.unwrap();
    let now = seen(&mut chat);
    assert!(
        now.contains("work for first") && now.contains("task of first"),
        "{now}"
    );
    assert!(
        !now.contains("work for second") && !now.contains("task of second"),
        "{now}"
    );
    assert!(
        !now.contains("› /undo") && now.contains("1 message taken back"),
        "{now}"
    );
    assert_eq!(chat.input.text(), "second");
    assert!(size.is_some() && chat.view.context == size);

    chat.input.set("");
    chat.echo("/undo");
    undo(&mut chat, &mut engine, "").await.unwrap();
    let now = seen(&mut chat);
    assert!(!now.contains("work for"), "{now}");
    assert_eq!(now.matches("taken back").count(), 1, "{now}");

    chat.input.set("");
    chat.echo("/redo");
    redo(&mut chat, &mut engine).await.unwrap();
    let now = seen(&mut chat);
    assert!(
        now.contains("work for first") && !now.contains("work for second"),
        "{now}"
    );
    assert!(
        now.contains("/redo again brings back the next message"),
        "{now}"
    );
    chat.echo("/redo");
    redo(&mut chat, &mut engine).await.unwrap();
    let now = seen(&mut chat);
    for line in whole
        .lines()
        .filter(|line| line.contains(" for ") || line.contains("answer"))
    {
        assert!(now.contains(line.trim_end()), "{line}\n{now}");
    }
    assert!(
        !now.contains("taken back") && !now.contains("› /redo"),
        "{now}"
    );
    assert!(redo(&mut chat, &mut engine).await.is_err());
}

#[tokio::test]
async fn what_the_user_said_in_the_middle_is_taken_back_without_what_came_before() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = engine(dir.path(), None).await;
    let (mut chat, _keys) = chat();
    turn(&mut chat, &mut engine, "first");
    chat.take(&LiveEvent::Message {
        text: "no, the other one".into(),
        events: engine.session.events().len() as u64,
        files: Vec::new(),
    });
    let said = json!({"text": "no, the other one", "source": "user"});
    engine.session.append("user_message", said).unwrap();
    chat.say("  the other one, then");

    chat.echo("/undo");
    undo(&mut chat, &mut engine, "").await.unwrap();
    let now = seen(&mut chat);
    assert!(now.contains("answer to first"), "{now}");
    assert!(!now.contains("the other one, then"), "{now}");
    assert_eq!(chat.input.text(), "no, the other one");
    chat.input.set("");
    undo(&mut chat, &mut engine, "").await.unwrap();
    assert!(!seen(&mut chat).contains("answer to first"));

    redo(&mut chat, &mut engine).await.unwrap();
    assert!(!seen(&mut chat).contains("no, the other one\n\n  the other"));
    redo(&mut chat, &mut engine).await.unwrap();
    let whole = "● answer to first\n\n❯ no, the other one\n\n  the other one, then\n";
    let now = seen(&mut chat);
    assert!(now.contains(whole), "{now}");
}

#[tokio::test]
async fn a_window_that_was_opened_since_shows_it_too() {
    let dir = tempfile::tempdir().unwrap();
    let mut old = engine(dir.path(), None).await;
    let (mut window, _keys) = chat();
    turn(&mut window, &mut old, "first");
    turn(&mut window, &mut old, "second");
    undo(&mut window, &mut old, "").await.unwrap();
    let id = old.session.id().to_owned();
    drop(old);

    let mut engine = engine(dir.path(), Some(id)).await;
    let (mut window, _keys) = chat();
    recall(&mut window, &engine);
    let now = seen(&mut window);
    assert!(
        now.contains("answer to first") && !now.contains("second"),
        "{now}"
    );
    assert!(now.contains("/redo"), "how to get the rest: {now}");
    redo(&mut window, &mut engine).await.unwrap();
    let now = seen(&mut window);
    assert!(
        now.contains("answer to first") && now.contains("answer to second"),
        "{now}"
    );
    assert_eq!(now.matches("answer to first").count(), 1, "{now}");
    undo(&mut window, &mut engine, "").await.unwrap();
    let now = seen(&mut window);
    assert!(
        now.contains("answer to first") && !now.contains("answer to second"),
        "{now}"
    );
}

#[tokio::test]
async fn a_message_is_picked_from_a_list_and_the_files_are_asked_about_when_there_are_any() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = engine(dir.path(), None).await;
    let (mut chat, keys) = chat();
    for message in ["first", "second", "third"] {
        turn(&mut chat, &mut engine, message);
    }
    // The newest is on top.
    press(&keys, Down);
    press(&keys, Enter);
    pick(&mut chat, &mut engine).await.unwrap();
    assert_eq!(chat.input.text(), "second");
    let now = seen(&mut chat);
    assert!(now.contains("2 messages taken back."), "{now}");
    assert!(!now.contains("The files stay"), "none had changed: {now}");

    // As if the first one had changed a file, in a way that is known no more.
    redo(&mut chat, &mut engine).await.unwrap();
    chat.input.set("");
    let gone = json!({"before": "0123456789abcdef", "after": "fedcba9876543210"});
    engine.session.append("turn_changed", gone).unwrap();
    press(&keys, Enter);
    let asked = {
        let work = pick(&mut chat, &mut engine);
        tokio::time::timeout(std::time::Duration::from_millis(100), work).await
    };
    assert!(asked.is_err(), "it waits for the answer");
    let now = seen(&mut chat);
    assert!(
        now.contains("Only the conversation") && now.contains("third"),
        "{now}"
    );
    wait(&mut chat);
    press(&keys, Char('c'));
    press(&keys, Enter);
    catch_up(&mut chat).await;
    assert_eq!(
        engine.earlier().len(),
        3,
        "the question was dropped with its work"
    );
}

#[tokio::test]
async fn undo_in_the_middle_of_a_turn_stops_it_and_comes_next() {
    let (mut chat, keys) = chat();
    write(&keys, "later");
    press(&keys, Enter);
    write(&keys, "/undo");
    press(&keys, Enter);
    let cancel = CancellationToken::new();
    chat.begin_turn(0);
    chat.during(&cancel, cancel.cancelled()).await;
    assert!(cancel.is_cancelled());
    assert_eq!(chat.waiting().as_deref(), Some("/undo"));
    assert_eq!(
        chat.waiting(),
        None,
        "what was written for after the turn waits for the user"
    );
}

#[tokio::test]
async fn undo_does_not_stop_work_that_is_no_answer_to_a_message() {
    let (mut chat, keys) = chat();
    write(&keys, "/undo");
    press(&keys, Enter);
    let cancel = CancellationToken::new();
    let review = tokio::time::sleep(std::time::Duration::from_millis(100));
    chat.during(&cancel, review).await;
    assert!(!cancel.is_cancelled());
    assert_eq!(chat.waiting().as_deref(), Some("/undo"));
}

#[tokio::test]
async fn undo_never_takes_the_message_before_the_one_that_it_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = engine(dir.path(), None).await;
    let (mut chat, keys) = chat();
    turn(&mut chat, &mut engine, "first");

    // The second one fails at once, so it is not in the conversation when its undo comes.
    chat.echo("second");
    chat.begin_turn(engine.session.events().len());
    write(&keys, "/undo");
    press(&keys, Enter);
    let cancel = CancellationToken::new();
    chat.during(&cancel, cancel.cancelled()).await;
    chat.give_back("second");
    let order = chat.waiting().unwrap();
    chat.echo(&order);
    undo(&mut chat, &mut engine, "").await.unwrap();
    assert_eq!(engine.earlier().len(), 1);
    assert_eq!(chat.input.text(), "second");
    assert!(chat.pending.is_empty());
}

#[tokio::test]
async fn a_message_that_waits_after_it_failed_is_not_given_back_twice() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = engine(dir.path(), None).await;
    let (mut chat, _keys) = chat();
    turn(&mut chat, &mut engine, "first");
    chat.give_back("first");
    chat.input.set("a draft");
    undo(&mut chat, &mut engine, "").await.unwrap();
    assert_eq!(chat.input.text(), "first\na draft");
    assert!(chat.pending.is_empty() && !chat.held);
}
