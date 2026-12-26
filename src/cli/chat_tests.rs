use crossterm::event::KeyCode::{Char, Enter, Esc, Tab, Up};
use futures::stream;
use serde_json::json;
use tokio::sync::mpsc::UnboundedSender;

use super::*;
use crate::protocol::ToolCall;

/// A chat whose keys come from the test and whose screen nobody sees.
fn chat() -> (Chat, UnboundedSender<Event>) {
    let (keys, mut typed) = unbounded_channel();
    let stream = stream::poll_fn(move |cx| typed.poll_recv(cx).map(|e| e.map(Ok)));
    let screen = Screen::off(100, 30);
    let root = std::path::Path::new("/work");
    let chat = Chat::on(
        screen,
        stream.boxed(),
        Paint::none(),
        Input::default(),
        root,
    );
    (chat, keys)
}

fn press(keys: &UnboundedSender<Event>, code: KeyCode) {
    hold(keys, code, KeyModifiers::NONE);
}

fn hold(keys: &UnboundedSender<Event>, code: KeyCode, modifiers: KeyModifiers) {
    keys.send(Event::Key(KeyEvent::new(code, modifiers)))
        .unwrap();
}

fn write(keys: &UnboundedSender<Event>, text: &str) {
    text.chars().for_each(|c| press(keys, Char(c)));
}

/// Handle everything that is already waiting.
async fn catch_up(chat: &mut Chat) -> Option<Did> {
    tokio::time::timeout(Duration::from_millis(30), chat.next())
        .await
        .ok()
}

fn ask(chat: &Chat) -> tokio::task::JoinHandle<Approval> {
    let approver = chat.approver();
    tokio::spawn(async move {
        let call = ToolCall {
            id: "1".into(),
            name: "bash".into(),
            arguments: json!({"command": "cargo publish"}),
        };
        approver
            .approve(&call, "not on the list", "bash(cargo publish)")
            .await
    })
}

/// As if the question had been on screen for a while.
fn wait(chat: &mut Chat) {
    let long_ago = Instant::now() - Duration::from_secs(5);
    chat.last_key = long_ago;
    if let Seat::Asked(asked) = &mut chat.seat {
        asked.since = long_ago;
    }
}

fn seen(chat: &Chat) -> String {
    chat.picture().0.join("\n")
}

#[tokio::test]
async fn a_key_already_on_its_way_does_not_answer_a_question() {
    let (mut chat, keys) = chat();
    write(&keys, "fix the b");
    catch_up(&mut chat).await;
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    write(&keys, "y");
    press(&keys, Enter);
    catch_up(&mut chat).await;
    assert!(!answer.is_finished());
    assert_eq!(chat.input.text(), "fix the by");

    wait(&mut chat);
    write(&keys, "y");
    press(&keys, Enter);
    catch_up(&mut chat).await;
    assert_eq!(answer.await.unwrap(), Approval::Once);
    assert_eq!(chat.input.text(), "fix the by", "the draft is still there");
}

#[tokio::test]
async fn enter_alone_answers_nothing_and_words_are_a_reason_to_say_no() {
    let (mut chat, keys) = chat();
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    wait(&mut chat);
    press(&keys, Enter);
    catch_up(&mut chat).await;
    assert!(!answer.is_finished());

    write(&keys, "add tests first");
    press(&keys, Enter);
    catch_up(&mut chat).await;
    let expected = Approval::Deny("The user said no: add tests first".into());
    assert_eq!(answer.await.unwrap(), expected);
}

#[tokio::test]
async fn a_question_nobody_waits_for_goes_away() {
    let (mut chat, _keys) = chat();
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    assert!(seen(&chat).contains("Allow this?"));
    answer.abort();
    catch_up(&mut chat).await;
    assert!(!seen(&chat).contains("Allow this?"));
}

#[tokio::test]
async fn messages_wait_for_the_turn_and_come_back_when_it_is_stopped() {
    let (mut chat, keys) = chat();
    write(&keys, "first");
    press(&keys, Enter);
    write(&keys, "second");
    press(&keys, Enter);
    write(&keys, "dra");
    let cancel = CancellationToken::new();
    let work = tokio::time::sleep(Duration::from_millis(50));
    chat.during(&cancel, work).await;
    assert_eq!(chat.waiting().as_deref(), Some("first"));
    assert_eq!(chat.input.text(), "dra");

    press(&keys, Esc);
    chat.during(&cancel, cancel.cancelled()).await;
    assert_eq!(chat.waiting(), None);
    assert_eq!(chat.input.text(), "second\ndra");
}

#[tokio::test]
async fn up_takes_back_what_is_waiting() {
    let (mut chat, keys) = chat();
    chat.queue.push_back("later".into());
    press(&keys, Up);
    catch_up(&mut chat).await;
    assert_eq!((chat.input.text(), chat.queue.len()), ("later", 0));
}

#[tokio::test]
async fn exit_works_in_the_middle_of_a_turn() {
    let (mut chat, keys) = chat();
    write(&keys, "/exit");
    press(&keys, Enter);
    let cancel = CancellationToken::new();
    chat.during(&cancel, cancel.cancelled()).await;
    assert!(chat.leaving);
}

#[tokio::test]
async fn several_agents_take_two_escapes_to_stop() {
    let (mut chat, keys) = chat();
    chat.live().send(LiveEvent::Routing {
        role: crate::protocol::Role::Edit,
        backend: "claude + codex".into(),
        trigger: "named_by_user".into(),
    });
    chat.busy = true;
    catch_up(&mut chat).await;
    press(&keys, Esc);
    assert_eq!(catch_up(&mut chat).await, None);
    press(&keys, Esc);
    assert_eq!(catch_up(&mut chat).await, Some(Did::Stop));
}

#[tokio::test]
async fn a_key_being_typed_is_never_shown() {
    let (mut chat, keys) = chat();
    write(&keys, "sk-secret");
    let looked = {
        let asked = chat.ask("paste your key", "", true);
        tokio::time::timeout(Duration::from_millis(30), asked).await
    };
    assert!(looked.is_err());
    assert!(!seen(&chat).contains("sk-secret"));
    assert!(seen(&chat).contains("••••"));
}

#[tokio::test]
async fn names_complete_and_escape_keeps_the_list_away() {
    let (mut chat, keys) = chat();
    chat.names = ["/model", "/mode-x", "@claude"]
        .map(|n| Item::new(n, ""))
        .into();
    write(&keys, "/mod");
    press(&keys, Tab);
    catch_up(&mut chat).await;
    assert_eq!(chat.input.text(), "/model ");

    chat.input.set("");
    write(&keys, "@cl");
    press(&keys, Esc);
    press(&keys, Enter);
    assert_eq!(catch_up(&mut chat).await, Some(Did::Sent("@cl".into())));
}

#[tokio::test]
async fn a_bare_slash_lists_only_the_built_in_commands() {
    let (mut chat, keys) = chat();
    let names = (0..200).map(|n| Item::new(format!("/name-{n}"), ""));
    chat.names = names.collect();
    write(&keys, "/");
    catch_up(&mut chat).await;
    assert_eq!(chat.popup.as_ref().unwrap().items.len(), MAX_COMMANDS);
    write(&keys, "name-19");
    catch_up(&mut chat).await;
    assert_eq!(chat.popup.as_ref().unwrap().items.len(), 11);
}

#[tokio::test]
async fn a_list_closes_when_something_was_picked() {
    let (mut chat, keys) = chat();
    press(&keys, KeyCode::Down);
    press(&keys, Enter);
    let menu = Menu::new(vec![Item::new("one", ""), Item::new("two", "")], 0);
    assert_eq!(chat.pick("which?", menu).await, Some(1));
    assert!(!seen(&chat).contains("which?"));
}

#[tokio::test]
async fn ctrl_c_leaves_only_the_second_time() {
    let (mut chat, keys) = chat();
    write(&keys, "draft");
    hold(&keys, Char('c'), KeyModifiers::CONTROL);
    assert_eq!(catch_up(&mut chat).await, None);
    assert_eq!(chat.input.text(), "");
    hold(&keys, Char('c'), KeyModifiers::CONTROL);
    assert_eq!(catch_up(&mut chat).await, None);
    hold(&keys, Char('c'), KeyModifiers::CONTROL);
    assert_eq!(catch_up(&mut chat).await, Some(Did::Leave));
}
