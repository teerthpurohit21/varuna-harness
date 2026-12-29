use crossterm::event::KeyCode::{Char, Enter, Esc, Up};
use crossterm::event::{Event, KeyModifiers};
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

use crate::backends;
use crate::cli::chat::tests::{ask, catch_up, chat, hold, press, seen, write};
use crate::cli::chat::{Chat, Did};
use crate::cli::menu::Item;
use crate::pending::When::{Afterwards, NextStep};
use crate::protocol::{LiveEvent, Role};

fn keep(keys: &UnboundedSender<Event>) {
    hold(keys, Char('x'), KeyModifiers::CONTROL);
    press(keys, Enter);
}

/// Handles all keys that are there while something runs, and somebody reads messages if `reads`. The clock
/// is paused, so the work ends only when no key is left.
async fn during(chat: &mut Chat, reads: bool) -> Vec<String> {
    let reader = reads.then(|| chat.pending.read_by(|text| !text.starts_with(['/', '!'])));
    let work = async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        std::iter::from_fn(|| reader.as_ref()?.next()).collect()
    };
    chat.during(&CancellationToken::new(), work).await
}

fn all_that_wait(chat: &mut Chat) -> Vec<String> {
    std::iter::from_fn(|| chat.waiting()).collect()
}

/// The chat in the middle of work by `who`.
fn working(chat: &mut Chat, who: &str, trigger: &str) {
    chat.busy = true;
    chat.view.begin(std::time::Instant::now());
    let event = LiveEvent::Routing {
        role: Role::Edit,
        backend: who.into(),
        trigger: trigger.into(),
    };
    chat.view.event(&event, std::time::Instant::now());
}

#[tokio::test(start_paused = true)]
async fn enter_is_for_the_next_step_and_ctrl_x_enter_for_afterwards() {
    let (mut chat, keys) = chat();
    write(&keys, "then the tests");
    keep(&keys);
    write(&keys, "no, b.txt");
    press(&keys, Enter);
    assert_eq!(during(&mut chat, true).await, ["no, b.txt"]);
    assert_eq!(all_that_wait(&mut chat), ["then the tests"]);
}

#[tokio::test(start_paused = true)]
async fn a_command_of_the_user_waits_for_the_end_of_the_work() {
    let (mut chat, keys) = chat();
    working(&mut chat, "openai/x", "default");
    write(&keys, "!git status");
    catch_up(&mut chat).await;
    let box_ = seen(&mut chat);
    assert!(
        box_.contains("! git status") && box_.contains("your own command"),
        "{box_}"
    );
    press(&keys, Enter);
    assert!(
        during(&mut chat, true).await.is_empty(),
        "no model may take it for a message"
    );
    assert_eq!(all_that_wait(&mut chat), ["!git status"]);
}

#[tokio::test]
async fn ctrl_x_and_e_open_the_editor_with_or_without_work() {
    let (mut chat, keys) = chat();
    for busy in [false, true] {
        chat.busy = busy;
        write(&keys, "fix");
        hold(&keys, Char('x'), KeyModifiers::CONTROL);
        press(&keys, Char('e'));
        assert_eq!(catch_up(&mut chat).await, Some(Did::Edit(None)));
        assert!(
            chat.input.text().ends_with("fix"),
            "it stays until the editor is done"
        );
        write(&keys, "e");
        catch_up(&mut chat).await;
        assert!(chat.input.text().ends_with("fixe"), "alone it is a letter");
    }
}

#[tokio::test]
async fn esc_goes_back_from_a_command_to_a_message_and_stops_nothing() {
    let (mut chat, keys) = chat();
    working(&mut chat, "openai/x", "default");
    write(&keys, "!/x");
    press(&keys, Esc);
    assert!(catch_up(&mut chat).await.is_none(), "the work goes on");
    assert!(!chat.input.is_for_shell() && chat.input.text() == "/x");
}

/// Sent with Enter alone, the first stops the turn and the second takes effect in the middle of it.
#[tokio::test(start_paused = true)]
async fn a_command_that_is_kept_for_afterwards_does_nothing_now() {
    let (mut chat, keys) = chat();
    chat.begin_turn(0);
    for command in ["/undo", "/permissions"] {
        write(&keys, command);
        keep(&keys);
    }
    assert!(during(&mut chat, true).await.is_empty());
    assert_eq!(all_that_wait(&mut chat), ["/undo", "/permissions"]);
}

#[tokio::test(start_paused = true)]
async fn what_nobody_read_is_sent_in_the_order_it_was_written() {
    let (mut chat, keys) = chat();
    write(&keys, "one");
    press(&keys, Enter);
    write(&keys, "two");
    keep(&keys);
    for text in ["/verify", "three"] {
        write(&keys, text);
        press(&keys, Enter);
    }
    assert!(during(&mut chat, false).await.is_empty());
    // The first of them is a turn of its own, and the others are not for that one.
    assert_eq!(chat.waiting().as_deref(), Some("one"));
    assert!(during(&mut chat, true).await.is_empty());
    assert_eq!(all_that_wait(&mut chat), ["two", "/verify", "three"]);
}

#[tokio::test(start_paused = true)]
async fn enter_alone_sends_the_first_kept_one_at_the_next_step() {
    let (mut chat, keys) = chat();
    for text in ["one", "two"] {
        write(&keys, text);
        keep(&keys);
    }
    press(&keys, Enter);
    assert_eq!(during(&mut chat, true).await, ["one"]);
    assert_eq!(all_that_wait(&mut chat), ["two"]);
}

#[tokio::test(start_paused = true)]
async fn up_takes_back_the_last_one_until_it_was_read() {
    let (mut chat, keys) = chat();
    for text in ["one", "two"] {
        write(&keys, text);
        press(&keys, Enter);
    }
    press(&keys, Up);
    assert_eq!(during(&mut chat, true).await, ["one"]);
    assert_eq!(chat.input.text(), "two");
}

#[tokio::test(start_paused = true)]
async fn ctrl_x_counts_only_for_the_key_after_it() {
    let (mut chat, keys) = chat();
    write(&keys, "tw");
    hold(&keys, Char('x'), KeyModifiers::CONTROL);
    write(&keys, "o");
    press(&keys, Enter);
    assert_eq!(during(&mut chat, true).await, ["two"]);
}

#[tokio::test]
async fn ctrl_x_does_nothing_while_nothing_runs() {
    let (mut chat, keys) = chat();
    write(&keys, "one");
    keep(&keys);
    assert_eq!(catch_up(&mut chat).await, Some(Did::Sent("one".into())));
}

/// Enter would choose from the list otherwise.
#[tokio::test(start_paused = true)]
async fn a_command_can_be_kept_while_its_completions_are_open() {
    let (mut chat, keys) = chat();
    chat.names = vec![Item::new("/verify", "")];
    write(&keys, "/ver");
    keep(&keys);
    during(&mut chat, true).await;
    assert_eq!(all_that_wait(&mut chat), ["/ver"]);
}

#[tokio::test]
async fn a_message_that_waits_answers_no_question() {
    let (mut chat, _keys) = chat();
    chat.pending.add("yes", NextStep);
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    assert!(seen(&mut chat).contains("Permission required"));
    assert!(!answer.is_finished());
}

#[tokio::test]
async fn every_message_says_when_it_is_read() {
    let (mut chat, _keys) = chat();
    working(&mut chat, "ollama/small", "default");
    let reader = chat.pending.read_by(|text| !text.starts_with(['/', '!']));
    let screen = seen(&mut chat);
    let invitation = "write on, ollama/small reads it at its next step";
    assert!(screen.contains(invitation), "{screen}");
    assert!(screen.contains("enter at the next step   ctrl-x enter afterwards"));

    for (text, when) in [("one", NextStep), ("/verify", NextStep)] {
        chat.pending.add(text, when);
    }
    let screen = seen(&mut chat);
    assert!(screen.contains("next step: one"), "{screen}");
    assert!(screen.contains("afterwards: /verify"), "{screen}");
    assert!(screen.contains("up takes the last one back"), "{screen}");
    chat.pending.add("two", Afterwards);
    let screen = seen(&mut chat);
    assert!(screen.contains("enter sends the first kept one at the next step"));

    drop(reader);
    let screen = seen(&mut chat);
    assert!(screen.contains("afterwards: one"), "{screen}");
    assert!(!screen.contains("next step"), "{screen}");
}

#[tokio::test]
async fn the_box_says_who_takes_no_messages() {
    let says = |who: &str, trigger: &str, words: &str| {
        let (mut chat, _keys) = chat();
        working(&mut chat, who, trigger);
        let screen = seen(&mut chat);
        assert!(!screen.contains("ctrl-x"), "nobody reads: {screen}");
        screen.contains(words)
    };
    for agent in backends::agents() {
        let who = format!("{}:large", agent.id());
        let words = format!("{who} takes no messages while it works");
        let said = says(&who, "default", &words);
        assert_eq!(said, !agent.takes_messages(), "{who}");
    }
    assert!(says(
        "claude + codex",
        "named_by_user",
        "a team takes no messages"
    ));
    assert!(says(
        "ollama/small",
        "default",
        "it is sent when this is done"
    ));
}
