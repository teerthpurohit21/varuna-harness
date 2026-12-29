use crossterm::event::KeyCode::{Char, Down, Enter, Esc, Right, Tab, Up};
use futures::stream;
use serde_json::json;
use tokio::sync::mpsc::UnboundedSender;

use super::*;
use crate::cli::logo::Words;
use crate::cli::panel::Choice;
use crate::cli::text::{Row, width};
use crate::cli::window::MAX_COMMANDS;
use crate::config::Config;
use crate::engine::{Engine, Options};
use crate::permissions::{Approval, Decision, DenyAll, Lasts, Saved, Wish};
use crate::protocol::ToolCall;
use crate::session::SessionStore;
use crate::tools::Subject;

/// A chat whose keys come from the test and whose screen nobody sees.
pub fn chat() -> (Chat, UnboundedSender<Event>) {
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

pub fn press(keys: &UnboundedSender<Event>, code: KeyCode) {
    hold(keys, code, KeyModifiers::NONE);
}

pub fn hold(keys: &UnboundedSender<Event>, code: KeyCode, modifiers: KeyModifiers) {
    keys.send(Event::Key(KeyEvent::new(code, modifiers)))
        .unwrap();
}

pub fn write(keys: &UnboundedSender<Event>, text: &str) {
    text.chars().for_each(|c| press(keys, Char(c)));
}

/// Handle everything that is already waiting.
pub async fn catch_up(chat: &mut Chat) -> Option<Did> {
    tokio::time::timeout(Duration::from_millis(30), chat.next())
        .await
        .ok()
}

pub fn ask(chat: &Chat) -> tokio::task::JoinHandle<Approval> {
    ask_for(chat, Lasts::ForGood)
}

fn ask_for(chat: &Chat, lasts: Lasts) -> tokio::task::JoinHandle<Approval> {
    let approver = chat.approver();
    tokio::spawn(async move {
        let call = ToolCall {
            id: "1".into(),
            name: "bash".into(),
            arguments: json!({"command": "cargo publish"}),
        };
        let wish = Wish::new(&call, "not on the list", "bash(cargo publish)");
        approver.approve(Wish { lasts, ..wish }).await
    })
}

/// As if the question had been on screen for a while.
pub fn wait(chat: &mut Chat) {
    let long_ago = Instant::now() - Duration::from_secs(5);
    chat.last_key = long_ago;
    if let Seat::Asked(asked) = &mut chat.seat {
        asked.shown_since(long_ago);
    }
}

/// The whole window, as text.
pub fn seen(chat: &mut Chat) -> String {
    let rows: Vec<String> = rows(chat).into_iter().map(|row| row.text).collect();
    rows.join("\n")
}

pub fn rows(chat: &mut Chat) -> Vec<Row> {
    chat.compose().0
}

/// A question of the chat itself.
pub fn sure() -> Panel {
    let choices = vec![
        Choice::new("Start them", "y yes"),
        Choice::new("No", "n no"),
    ];
    Panel::new("Start these agents?", choices)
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

/// The selected answer is in plain sight, so Enter gives it. Before the question had buttons, Enter alone
/// answered nothing.
#[tokio::test]
async fn enter_gives_the_selected_answer_once_the_question_was_seen() {
    let (mut chat, keys) = chat();
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    press(&keys, Enter);
    catch_up(&mut chat).await;
    assert!(!answer.is_finished(), "it was already on its way");

    wait(&mut chat);
    press(&keys, Enter);
    catch_up(&mut chat).await;
    assert_eq!(answer.await.unwrap(), Approval::Once);
    assert!(seen(&mut chat).contains("╰ yes, once"));
}

#[tokio::test]
async fn enter_answers_nothing_when_the_question_came_in_the_middle_of_a_message() {
    let (mut chat, keys) = chat();
    write(&keys, "fix the bug");
    catch_up(&mut chat).await;
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    wait(&mut chat);
    press(&keys, Enter);
    catch_up(&mut chat).await;
    assert!(!answer.is_finished());
    // Now they know of it, and are given a moment to read it.
    wait(&mut chat);
    press(&keys, Right);
    press(&keys, Enter);
    catch_up(&mut chat).await;
    assert_eq!(answer.await.unwrap(), Approval::Once);
}

/// Somebody who thinks about the rest of a sentence does not see at once that a question came.
#[tokio::test]
async fn a_message_begun_before_a_question_goes_on_after_a_pause() {
    let (mut chat, keys) = chat();
    write(&keys, "fix the tests");
    catch_up(&mut chat).await;
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    wait(&mut chat);
    write(&keys, ", no matter which, today");
    press(&keys, KeyCode::Backspace);
    write(&keys, "y");
    press(&keys, Enter);
    catch_up(&mut chat).await;
    assert_eq!(chat.input.text(), "fix the tests, no matter which, today");
    assert!(seen(&mut chat).contains("now you can answer"));
    assert!(!answer.is_finished());
    wait(&mut chat);
    write(&keys, "n");
    press(&keys, Enter);
    write(&keys, "too early");
    press(&keys, Enter);
    catch_up(&mut chat).await;
    let expected = Approval::Deny("The user said no: too early".into());
    assert_eq!(answer.await.unwrap(), expected);
}

#[tokio::test]
async fn a_message_begun_before_a_question_of_an_agent_is_no_answer_to_it() {
    for options in [Vec::new(), vec!["red".to_owned(), "blue".to_owned()]] {
        let (mut chat, keys) = chat();
        write(&keys, "fix the tests");
        catch_up(&mut chat).await;
        let approver = chat.approver();
        let answer =
            tokio::spawn(async move { approver.question(None, "Which colour?", &options).await });
        catch_up(&mut chat).await;
        wait(&mut chat);
        write(&keys, " of 2 files");
        press(&keys, Enter);
        catch_up(&mut chat).await;
        assert_eq!(chat.input.text(), "fix the tests of 2 files");
        assert!(!answer.is_finished());
        wait(&mut chat);
        write(&keys, "green");
        press(&keys, Enter);
        catch_up(&mut chat).await;
        assert_eq!(answer.await.unwrap().as_deref(), Some("green"));
    }
}

/// The user is answering, not writing.
#[tokio::test]
async fn the_next_question_right_behind_an_answer_takes_the_keys_at_once() {
    let (mut chat, keys) = chat();
    write(&keys, "fix the tests");
    catch_up(&mut chat).await;
    let answers = [ask(&chat), ask(&chat)];
    catch_up(&mut chat).await;
    wait(&mut chat);
    press(&keys, Right);
    press(&keys, Enter);
    catch_up(&mut chat).await;
    wait(&mut chat);
    write(&keys, "y");
    press(&keys, Enter);
    catch_up(&mut chat).await;
    for answer in answers {
        assert_eq!(answer.await.unwrap(), Approval::Once);
    }
    assert_eq!(chat.input.text(), "fix the tests");
}

#[tokio::test]
async fn words_are_a_reason_to_say_no() {
    let (mut chat, keys) = chat();
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    wait(&mut chat);
    write(&keys, "add tests first");
    press(&keys, Enter);
    catch_up(&mut chat).await;
    let expected = Approval::Deny("The user said no: add tests first".into());
    assert_eq!(answer.await.unwrap(), expected);
}

#[tokio::test]
async fn always_is_confirmed_in_a_second_step_that_must_be_seen_too() {
    let (mut chat, keys) = chat();
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    wait(&mut chat);
    press(&keys, Right);
    press(&keys, Enter);
    press(&keys, Enter);
    catch_up(&mut chat).await;
    assert!(!answer.is_finished(), "one Enter too many confirms nothing");
    let shown = seen(&mut chat);
    assert!(
        shown.contains("Always allow?") && shown.contains("cargo publish"),
        "{shown}"
    );

    wait(&mut chat);
    press(&keys, Enter);
    catch_up(&mut chat).await;
    let rule = Approval::Always("bash(cargo publish)".into());
    assert_eq!(answer.await.unwrap(), rule);
    assert!(!chat.trusted);
}

#[tokio::test]
async fn keeping_an_always_goes_on_to_the_folder_and_each_step_must_be_seen() {
    let files = [(); 2].map(|()| tempfile::tempdir().unwrap());
    let project = Workspace::at(files[0].path()).unwrap();
    let saved = Saved::in_folder(files[1].path(), &project, false);
    let (mut chat, keys) = chat();
    let answer = ask_for(&chat, Lasts::OnceTrusted(saved.clone()));
    for (step, keys_for_it) in [
        ("Permission required", [Char('a'), Enter]),
        ("Always allow?", [Char('k'), Enter]),
        ("Do you trust this folder?", [Char('y'), Enter]),
    ] {
        catch_up(&mut chat).await;
        // What is already on its way when a step appears is not for it.
        for key in keys_for_it {
            press(&keys, key);
        }
        catch_up(&mut chat).await;
        let shown = seen(&mut chat);
        assert!(shown.contains(step), "{step}: {shown}");
        assert!(!answer.is_finished() && !chat.trusted);
        wait(&mut chat);
        press(&keys, keys_for_it[0]);
        press(&keys, keys_for_it[1]);
    }
    catch_up(&mut chat).await;
    let rule = Approval::Always("bash(cargo publish)".into());
    assert_eq!(answer.await.unwrap(), rule);
    assert!(chat.trusted && saved.counts());
}

#[tokio::test]
async fn ctrl_c_in_a_question_is_a_no() {
    let (mut chat, keys) = chat();
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    hold(&keys, Char('c'), KeyModifiers::CONTROL);
    assert_eq!(catch_up(&mut chat).await, Some(Did::Quit));
    assert!(matches!(answer.await.unwrap(), Approval::Deny(_)));
}

#[tokio::test]
async fn a_question_nobody_waits_for_goes_away() {
    let (mut chat, _keys) = chat();
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    assert!(seen(&mut chat).contains("Permission required"));
    answer.abort();
    catch_up(&mut chat).await;
    assert!(!seen(&mut chat).contains("Permission required"));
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
    assert_eq!(chat.waiting(), None, "nothing runs by itself after a stop");
    assert_eq!(chat.input.text(), "dra");
    assert!(seen(&mut chat).contains("held: second"));

    chat.input.set("");
    press(&keys, Enter);
    assert_eq!(catch_up(&mut chat).await, Some(Did::Sent("second".into())));
}

#[tokio::test]
async fn up_takes_back_the_last_message_that_is_waiting() {
    let (mut chat, keys) = chat();
    for text in ["/verify", "later"] {
        chat.pending.add(text, When::Afterwards);
    }
    press(&keys, Up);
    catch_up(&mut chat).await;
    assert_eq!((chat.input.text(), chat.pending.all().len()), ("later", 1));
}

/// The case that approved a command nobody had read: a sentence that happens to end in "y".
#[tokio::test]
async fn someone_who_keeps_typing_answers_nothing() {
    let (mut chat, keys) = chat();
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    wait(&mut chat);
    chat.last_key = Instant::now();
    write(&keys, "y");
    press(&keys, Enter);
    catch_up(&mut chat).await;
    assert_eq!(chat.input.text(), "", "a hasty answer is not a message");
    chat.input.set("it is ");
    write(&keys, "ready");
    press(&keys, Enter);
    catch_up(&mut chat).await;
    assert!(!answer.is_finished());
    assert_eq!(chat.input.text(), "it is ready");
}

#[tokio::test]
async fn a_key_that_came_too_early_is_told_so() {
    let (mut chat, keys) = chat();
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    press(&keys, Enter);
    catch_up(&mut chat).await;
    assert!(seen(&mut chat).contains("╰─ that key came too early"));
    answer.abort();
}

/// Otherwise a key right after the last scrolling key would do nothing.
#[tokio::test]
async fn scrolling_after_a_pause_shows_that_the_question_was_seen() {
    let (mut chat, keys) = chat();
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    wait(&mut chat);
    press(&keys, KeyCode::PageDown);
    press(&keys, Enter);
    catch_up(&mut chat).await;
    assert_eq!(answer.await.unwrap(), Approval::Once);
}

/// A command that nobody can see is not allowed by a key.
#[tokio::test]
async fn a_window_too_low_to_show_the_command_takes_no_answer() {
    let (mut chat, keys) = chat();
    chat.screen = Screen::off(60, 3);
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    assert!(seen(&mut chat).contains("make the window larger"));
    chat.last_key = Instant::now() - Duration::from_secs(5);
    press(&keys, Enter);
    catch_up(&mut chat).await;
    assert!(!answer.is_finished());
    answer.abort();
}

#[tokio::test]
async fn a_question_from_the_chat_itself_also_waits_for_a_pause() {
    let (mut chat, keys) = chat();
    write(&keys, "y");
    press(&keys, Enter);
    let asked = chat.ask(sure());
    let answered = tokio::time::timeout(Duration::from_millis(30), asked).await;
    assert!(answered.is_err());
}

/// At the start somebody types at once, and the question about the folder stands in the place of the box.
#[tokio::test]
async fn a_message_typed_into_a_question_of_the_chat_waits_in_the_box() {
    for hasty in [true, false] {
        let (mut chat, keys) = chat();
        chat.seat = Seat::Asked(Box::new(Asked::by_chat(sure())));
        catch_up(&mut chat).await;
        if !hasty {
            wait(&mut chat);
        }
        write(&keys, "fix  the testz");
        press(&keys, KeyCode::Backspace);
        write(&keys, "s");
        assert_eq!(catch_up(&mut chat).await, None);
        assert!(seen(&mut chat).contains("waits in the box"));
        // It is meant to send the message, and is no answer to a question that nobody has looked at.
        wait(&mut chat);
        press(&keys, Enter);
        press(&keys, Enter);
        assert_eq!(catch_up(&mut chat).await, None);
        wait(&mut chat);
        press(&keys, Enter);
        let no = Did::Told(Some(Reply::Picked(1)));
        assert_eq!(catch_up(&mut chat).await, Some(no));
        assert_eq!(chat.input.text(), "fix  the tests");
    }
}

/// Hand over a question as an agent does, and wait until it is open.
async fn asks(chat: &mut Chat, name: &str, arguments: serde_json::Value, reason: &str) -> Waits {
    let call = ToolCall {
        id: "1".into(),
        name: name.into(),
        arguments,
    };
    let (approver, reason) = (chat.approver(), reason.to_owned());
    let answer =
        tokio::spawn(async move { approver.approve(Wish::new(&call, &reason, "rule")).await });
    let question = tokio::time::timeout(Duration::from_secs(5), chat.asked.recv()).await;
    chat.asked(question.unwrap().unwrap());
    answer
}

type Waits = tokio::task::JoinHandle<Approval>;

#[tokio::test]
async fn a_long_script_can_be_read_to_its_end_before_it_is_allowed() {
    let (mut chat, keys) = chat();
    let script: String = (1..=40).map(|n| format!("print({n})\n")).collect();
    let run = json!({ "command": &script });
    let answer = asks(&mut chat, "bash", run, &format!("bash: run `{script}`")).await;
    let first = seen(&mut chat);
    assert!(
        first.contains("$ print(1)") && !first.contains("print(40)"),
        "{first}"
    );
    assert!(
        first.contains("[Reject]") && first.contains("of 40"),
        "{first}"
    );
    for _ in 0..5 {
        press(&keys, KeyCode::PageDown);
    }
    catch_up(&mut chat).await;
    let last = seen(&mut chat);
    assert!(
        last.contains("print(40)") && last.contains("[Allow once]"),
        "{last}"
    );
    answer.abort();
}

#[tokio::test]
async fn a_flood_of_output_does_not_hold_up_the_stop() {
    let (mut chat, keys) = chat();
    let live = chat.live();
    let cancel = CancellationToken::new();
    let flood = async {
        while !cancel.is_cancelled() {
            for _ in 0..500 {
                live.send(LiveEvent::Text {
                    text: "a line of text\n".into(),
                });
            }
            tokio::task::yield_now().await;
        }
    };
    press(&keys, Esc);
    let ended = tokio::time::timeout(Duration::from_secs(5), chat.during(&cancel, flood)).await;
    assert!(ended.is_ok());
}

#[tokio::test]
async fn ctrl_c_in_a_borrowed_terminal_does_not_leave_the_chat() {
    let (mut chat, _keys) = chat();
    let guest = || tokio::time::sleep(Duration::from_millis(20));
    chat.stop = Box::pin(std::future::ready(true));
    chat.beside(guest()).await.unwrap();
    assert_eq!(catch_up(&mut chat).await, None);

    chat.stop = Box::pin(std::future::ready(false));
    chat.beside(guest()).await.unwrap();
    let left = catch_up(&mut chat).await;
    assert_eq!(left, Some(Did::Leave), "a closed terminal does");
}

/// Closing the terminal ends the other program as well, and that can be seen first.
#[tokio::test]
async fn a_terminal_that_closes_as_the_other_program_ends_is_still_noticed() {
    for _ in 0..32 {
        let (mut chat, _keys) = chat();
        chat.stop = Box::pin(std::future::ready(false));
        chat.beside(std::future::ready(())).await.unwrap();
        assert_eq!(catch_up(&mut chat).await, Some(Did::Leave));
    }
}

/// A program that waits for input nobody can type would keep Varuna alive for ever.
#[tokio::test]
async fn a_borrowed_terminal_that_closed_is_not_waited_for() {
    let (mut chat, _keys) = chat();
    chat.stop = Box::pin(std::future::ready(false));
    let guest = chat.beside(std::future::pending::<()>());
    let ended = tokio::time::timeout(GUEST_LIMIT * 3, guest).await;
    assert!(ended.unwrap().is_err());
}

/// Whoever starts Varuna for the first time may begin with what they want, and not with a way in.
#[tokio::test]
async fn a_message_typed_into_the_search_of_a_list_waits_in_the_box() {
    for end in [Enter, Esc] {
        let (mut chat, keys) = chat();
        let ways = vec![Item::new("Claude Code", ""), Item::new("Codex", "")];
        chat.show_menu("sign in", Menu::new(ways, 1).with_messages());
        write(&keys, "why do the tests fail?");
        press(&keys, end);
        catch_up(&mut chat).await;
        assert_eq!(chat.input.text(), "why do the tests fail?");
        let shown = seen(&mut chat);
        assert!(shown.contains("your message waits in the box"), "{shown}");
        assert!(shown.contains("Codex"), "the whole list is back: {shown}");
        // A word that finds nothing is only that, and so are several that find something.
        write(&keys, "codecs");
        press(&keys, Esc);
        write(&keys, "claude code");
        press(&keys, Enter);
        let picked = catch_up(&mut chat).await;
        assert_eq!(picked, Some(Did::Picked(Some(0))));
        assert_eq!(chat.input.text(), "why do the tests fail?");
    }
}

#[tokio::test]
async fn nothing_is_asked_after_the_terminal_closed() {
    let (mut chat, _keys) = chat();
    chat.stop = Box::pin(std::future::ready(false));
    let menu = || Menu::new(vec![Item::new("one", "")], 0);
    assert_eq!(chat.pick("which?", menu()).await, None);
    assert!(chat.leaving);
    // It says so once, and the next question would wait for ever.
    let rest = async {
        let picked = chat.pick("which?", menu()).await;
        (picked, chat.ask(sure()).await)
    };
    let rest = tokio::time::timeout(Duration::from_secs(5), rest).await;
    assert_eq!(rest.unwrap(), (None, None));
}

#[tokio::test]
async fn work_that_may_be_dropped_ends_with_escape() {
    let (mut chat, keys) = chat();
    press(&keys, Esc);
    let slow = std::future::pending::<Result<()>>();
    let ended = tokio::time::timeout(Duration::from_secs(5), chat.wait(slow)).await;
    assert!(matches!(ended.unwrap(), Err(Error::Cancelled)));
}

#[tokio::test]
async fn text_pasted_before_a_question_was_seen_does_not_answer_it() {
    let (mut chat, keys) = chat();
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    keys.send(Event::Paste("y".into())).unwrap();
    press(&keys, Enter);
    catch_up(&mut chat).await;
    assert!(!answer.is_finished());
    assert_eq!(chat.input.text(), "y");
}

pub fn text(text: &str) -> LiveEvent {
    LiveEvent::Text { text: text.into() }
}

pub fn route(backend: &str) -> LiveEvent {
    LiveEvent::Routing {
        role: crate::protocol::Role::Edit,
        backend: backend.into(),
        trigger: "default".into(),
    }
}

pub fn team(names: &str) -> LiveEvent {
    LiveEvent::Routing {
        role: crate::protocol::Role::Edit,
        backend: names.into(),
        trigger: "named_by_user".into(),
    }
}

/// What one agent of a team writes.
pub fn from(agent: &str, words: &str) -> LiveEvent {
    let event = Box::new(text(words));
    LiveEvent::Agent {
        agent: agent.into(),
        event,
    }
}

#[tokio::test]
async fn a_question_says_who_wants_what_below_everything_said_before_it() {
    let (mut chat, _keys) = chat();
    chat.take(&route("claude:opus"));
    chat.take(&text("I will change it."));
    let edit = json!({"path": "a.rs", "old": "x", "new": "y"});
    let answer = asks(&mut chat, "edit", edit, "edit: edit a.rs").await;
    let shown = seen(&mut chat);
    let place = |text: &str| {
        shown
            .find(text)
            .unwrap_or_else(|| panic!("{text}: {shown}"))
    };
    assert!(place("● I will change it.") < place("from claude"));
    assert!(place("from claude") < place("│ - x") && place("│ - x") < place("│ + y"));
    // Not left open when nobody waits for the answer any more.
    chat.clear_seat();
    let shown = seen(&mut chat);
    let card = "● I will change it.\n\n╭ claude:opus wants to edit a.rs\n│ - x\n│ + y\n╰ not needed any more";
    assert!(shown.contains(card), "{shown}");
    answer.abort();
}

/// The first and the last line of the box.
fn edges(chat: &mut Chat) -> [String; 2] {
    let rows = rows(chat);
    ['╭', '╰'].map(|corner| {
        let mut rows = rows.iter().rev().map(|row| &row.text);
        rows.find(|row| row.starts_with(corner)).unwrap().clone()
    })
}

#[tokio::test]
async fn the_box_says_who_works_where_and_how_full_the_conversation_is() {
    let (mut chat, _keys) = chat();
    chat.status = ["claude:opus", "shop", "main", "2 changed"]
        .map(String::from)
        .into();
    chat.cost = "subscription".into();
    let [top, bottom] = edges(&mut chat);
    assert!(
        top.starts_with("╭─ claude:opus · shop · main · 2 changed ───"),
        "{top}"
    );
    assert!(top.ends_with("─── subscription ─╮"), "{top}");
    assert!(bottom.starts_with("╰─ ● asks first ──"), "{bottom}");
    assert!(!top.contains('━'), "nobody has said how full it is");

    chat.take(&LiveEvent::Context {
        used: 250_000,
        window: 1_000_000,
    });
    let [top, _] = edges(&mut chat);
    assert!(top.ends_with("─ 25% of 1M · subscription ─╮"), "{top}");
    let [lit, rest] = ['━', '─'].map(|sign| top.matches(sign).count());
    assert!(
        (lit * 3).abs_diff(rest) <= 4,
        "a quarter of the line: {top}"
    );
}

#[tokio::test]
async fn a_narrow_box_keeps_the_most_important_facts() {
    let (mut chat, _keys) = chat();
    chat.status = ["claude:opus", "shop", "a-long-branch-name"]
        .map(String::from)
        .into();
    chat.cost = "subscription".into();
    let mut top = |columns| {
        chat.screen = Screen::off(columns, 24);
        edges(&mut chat)[0].clone()
    };
    assert!(top(45).starts_with("╭─ claude:opus · shop ──"));
    assert!(top(45).ends_with("── subscription ─╮"));
    assert_eq!(top(20), "╭─ claude:opus ───╮");
    assert_eq!(top(16), "╭─ claude… ───╮");
}

#[tokio::test]
async fn the_box_reaches_the_edge_and_never_past_it() {
    for (columns, rows) in [(20, 10), (60, 24), (200, 50)] {
        let (mut chat, _keys) = chat();
        chat.screen = Screen::off(columns, rows);
        chat.status = vec!["claude".into(), "subscription".into()];
        for typed in ["", "short", &"long ".repeat(80)] {
            chat.input.set(typed);
            let (rows, cursor) = chat.compose();
            assert!(rows.iter().all(|row| width(&row.text) < columns));
            let top = rows.iter().find(|row| row.text.starts_with('╭')).unwrap();
            assert_eq!(width(&top.text), columns - 1);
            assert!(cursor.unwrap().1 < columns - 2);
        }
    }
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

pub async fn engine_in(workspace: &Workspace, saved: Option<Saved>) -> Engine {
    let engine = Engine::new(Options {
        workspace: workspace.clone(),
        config: Config {
            model: Some("claude".into()),
            ..Config::default()
        },
        trusted: true,
        store: SessionStore::new(workspace.state_dir(), Vec::new()),
        resume: None,
        approver: Arc::new(DenyAll),
        saved,
        live: LiveSink::null(),
    });
    engine.await.unwrap()
}

#[tokio::test]
async fn an_always_is_taken_back_while_agents_still_work() {
    let [project, data] = [(); 2].map(|()| tempfile::tempdir().unwrap());
    let workspace = Workspace::at(project.path()).unwrap();
    let saved = Saved::in_folder(data.path(), &workspace, true);
    saved.add("bash(touch k.txt)").unwrap();
    let engine = engine_in(&workspace, Some(saved.clone())).await;
    engine.policy.set_saved(saved.rules().unwrap());
    // What an agent of the running turn decides by.
    let agents = engine.policy.clone();
    let touch = [Subject::Exec("touch k.txt".into())];
    let decide = || agents.decide("bash", &touch, &workspace);
    assert_eq!(decide(), Decision::Allow);

    let (mut chat, keys) = chat();
    chat.gate = Some(engine.gate());
    write(&keys, "/permissions remove 1");
    press(&keys, Enter);
    let cancel = CancellationToken::new();
    let work = async {
        while decide() == Decision::Allow {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let done = tokio::time::timeout(Duration::from_secs(5), chat.during(&cancel, work)).await;
    assert!(done.is_ok(), "it waited for the end of the turn");
    assert_eq!(chat.waiting(), None, "it is not done a second time");
    assert!(seen(&mut chat).contains("removed: bash(touch k.txt)"));
    assert!(saved.rules().unwrap().is_empty());
}

#[tokio::test]
async fn the_mode_can_be_changed_while_something_runs() {
    let project = tempfile::tempdir().unwrap();
    let engine = engine_in(&Workspace::at(project.path()).unwrap(), None).await;
    let policy = engine.policy.clone();
    let (mut chat, keys) = chat();
    chat.gate = Some(engine.gate());
    press(&keys, KeyCode::BackTab);
    let work = async {
        while policy.mode() == Mode::Ask {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let cancel = CancellationToken::new();
    let done = tokio::time::timeout(Duration::from_secs(5), chat.during(&cancel, work)).await;
    assert!(done.is_ok(), "it waited for the end of the turn");
    assert_eq!(
        (policy.mode(), chat.mode),
        (Mode::AcceptEdits, Mode::AcceptEdits)
    );

    // In an open question this key goes to the choice before, and the question stays.
    let asked = ask(&chat);
    catch_up(&mut chat).await;
    press(&keys, KeyCode::BackTab);
    catch_up(&mut chat).await;
    assert_eq!(policy.mode(), Mode::AcceptEdits);
    assert!(!asked.is_finished() && matches!(chat.seat, Seat::Asked(_)));
    chat.seat = Seat::Typing;

    // It is said as long as it is so, because nothing here can stop that agent from writing.
    let writer = policy.bind(true);
    let next = |chat: &mut Chat| {
        let did = chat.key(&KeyEvent::from(KeyCode::BackTab), Duration::ZERO);
        assert_eq!(did, Some(Did::NextMode));
        chat.next_mode();
    };
    next(&mut chat);
    let warning = "plan only, but an agent that began before still changes files";
    assert!(seen(&mut chat).contains(warning), "{}", seen(&mut chat));
    drop(writer);
    assert!(!seen(&mut chat).contains(warning));

    let _reader = policy.bind(false);
    next(&mut chat);
    assert!(seen(&mut chat).contains("keeps what it may do"));
}

#[tokio::test]
async fn several_agents_take_two_escapes_to_stop() {
    let (mut chat, keys) = chat();
    chat.live().send(team("claude + codex"));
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
        let asked = chat.ask(Panel::line("paste your key", "", true));
        tokio::time::timeout(Duration::from_millis(30), asked).await
    };
    assert!(looked.is_err());
    assert!(!seen(&mut chat).contains("sk-secret"));
    assert!(seen(&mut chat).contains("••••"));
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
async fn a_file_is_completed_from_any_part_and_a_folder_opens() {
    let (mut chat, keys) = chat();
    chat.files = ["src/", "src/main.rs", "my notes.md"]
        .map(String::from)
        .into();
    write(&keys, "see @main#3");
    press(&keys, Enter);
    write(&keys, "and @sr");
    press(&keys, Tab);
    catch_up(&mut chat).await;
    assert_eq!(chat.input.text(), "see @src/main.rs#3 and @src/");
    assert!(
        seen(&mut chat).contains("@src/main.rs"),
        "what is in it is offered"
    );
    press(&keys, Tab);
    write(&keys, "@notes");
    press(&keys, Tab);
    catch_up(&mut chat).await;
    let all = "see @src/main.rs#3 and @src/ @\"my notes.md\" ";
    assert_eq!(chat.input.text(), all);
}

#[tokio::test]
async fn a_bare_slash_shows_a_few_names_and_reaches_all_of_them() {
    let (mut chat, keys) = chat();
    let names = (0..200).map(|n| Item::new(format!("/name-{n}"), ""));
    chat.names = names.collect();
    write(&keys, "/");
    catch_up(&mut chat).await;
    assert_eq!(seen(&mut chat).matches("/name-").count(), MAX_COMMANDS);
    assert!(seen(&mut chat).contains("186 more, type to search"));
    press(&keys, Up);
    catch_up(&mut chat).await;
    assert!(seen(&mut chat).contains("/name-199"));
    write(&keys, "name-19");
    catch_up(&mut chat).await;
    assert_eq!(chat.popup.as_ref().unwrap().items.len(), 11);
}

#[tokio::test]
async fn a_list_closes_when_something_was_picked() {
    let (mut chat, keys) = chat();
    press(&keys, Down);
    press(&keys, Enter);
    let menu = Menu::new(vec![Item::new("one", ""), Item::new("two", "")], 0);
    assert_eq!(chat.pick("which?", menu).await, Some(1));
    assert!(!seen(&mut chat).contains("which?"));
}

#[tokio::test]
async fn ctrl_c_leaves_only_the_second_time() {
    let (mut chat, keys) = chat();
    write(&keys, "draft");
    hold(&keys, Char('c'), KeyModifiers::CONTROL);
    assert_eq!(catch_up(&mut chat).await, None);
    assert_eq!(chat.input.text(), "");
    chat.hint("something else");
    hold(&keys, Char('c'), KeyModifiers::CONTROL);
    assert_eq!(catch_up(&mut chat).await, None);
    hold(&keys, Char('c'), KeyModifiers::CONTROL);
    assert_eq!(catch_up(&mut chat).await, Some(Did::Leave));
}

#[tokio::test]
async fn ctrl_d_during_the_opening_leaves() {
    let (mut chat, keys) = chat();
    chat.opening = Some(Opening::new(Words {
        facts: Vec::new(),
        tip: String::new(),
    }));
    hold(&keys, Char('d'), KeyModifiers::CONTROL);
    let cancel = CancellationToken::new();
    let opening = chat.during(&cancel, cancel.cancelled());
    let ended = tokio::time::timeout(Duration::from_secs(5), opening).await;
    assert!(ended.is_ok() && chat.leaving);
}

/// The chat works, and its model has a list of five tasks.
pub fn with_tasks(chat: &mut Chat) {
    let status = ["done", "done", "in_progress", "pending", "pending"];
    let items = status.iter().enumerate();
    let items = items.map(|(n, status)| json!({"text": format!("task {n}"), "status": status}));
    let call = ToolCall {
        id: "1".into(),
        name: "todo".into(),
        arguments: json!({"todos": items.collect::<Vec<_>>()}),
    };
    let result =
        serde_json::from_value(json!({"call_id": "1", "outcome": "success", "content": ""}));
    chat.busy = true;
    chat.view.begin(Instant::now());
    for event in [
        LiveEvent::ToolStart { call },
        LiveEvent::ToolEnd {
            result: result.unwrap(),
        },
    ] {
        chat.view.event(&event, Instant::now());
    }
}

#[tokio::test]
async fn a_key_folds_the_list_of_tasks() {
    let (mut chat, keys) = chat();
    with_tasks(&mut chat);
    assert!(seen(&mut chat).contains("[ ] task 4"));
    hold(&keys, Char('t'), KeyModifiers::CONTROL);
    catch_up(&mut chat).await;
    let folded = seen(&mut chat);
    assert!(folded.contains("2 of 5 done") && folded.contains("[•] task 2"));
    assert!(!folded.contains("task 4"), "{folded}");
}

#[tokio::test]
async fn a_small_window_keeps_one_row_for_the_list_of_tasks() {
    let (mut chat, _keys) = chat();
    chat.screen = Screen::off(60, 14);
    with_tasks(&mut chat);
    let shown = seen(&mut chat);
    assert!(
        shown.contains("2 of 5 done") && !shown.contains("task 4"),
        "{shown}"
    );
    chat.busy = false;
    chat.screen = Screen::off(100, 30);
    let shown = seen(&mut chat);
    assert!(
        shown.contains("2 of 5 done") && !shown.contains("task 4"),
        "after the turn: {shown}"
    );
}

#[tokio::test]
async fn without_a_list_the_key_says_so() {
    let (mut chat, keys) = chat();
    hold(&keys, Char('t'), KeyModifiers::CONTROL);
    catch_up(&mut chat).await;
    assert!(seen(&mut chat).contains("there is no list of tasks"));
}

#[tokio::test]
async fn what_brought_the_window_to_the_front_answers_nothing() {
    let (mut chat, keys) = chat();
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    keys.send(Event::FocusLost).unwrap();
    catch_up(&mut chat).await;
    wait(&mut chat);
    keys.send(Event::FocusGained).unwrap();
    press(&keys, KeyCode::Enter);
    catch_up(&mut chat).await;
    assert!(!answer.is_finished(), "the user had not seen it yet");
    wait(&mut chat);
    press(&keys, KeyCode::Enter);
    catch_up(&mut chat).await;
    assert!(matches!(answer.await.unwrap(), Approval::Once));
}
