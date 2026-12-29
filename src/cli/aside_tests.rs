//! A side question on the screen, with answers that are ready.

use crossterm::event::KeyCode::{Char, Enter, Esc};
use crossterm::event::KeyModifiers;

use super::*;
use crate::cli::chat::tests::{catch_up, chat, engine_in, hold, press, seen, wait, write};
use crate::engine::Aside;
use crate::workspace::Workspace;

async fn aside() -> Aside {
    let project = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(project.path()).unwrap();
    engine_in(&workspace, None).await.aside()
}

fn waits(answer: Result<&str>) -> Beside {
    let answer = answer.map(String::from);
    Beside {
        question: "why **so**?".into(),
        work: tokio::spawn(async move { answer }),
        cancel: CancellationToken::new(),
    }
}

#[test]
fn only_the_whole_word_asks() {
    assert_eq!(asked("/btw why so?"), Some("why so?"));
    assert_eq!(asked("/side\nwhy so?"), Some("why so?"));
    assert_eq!(asked("/btw"), Some(""));
    assert_eq!((asked("/btws"), asked("say /btw")), (None, None));
}

#[tokio::test]
async fn the_answer_is_read_in_the_place_of_the_box_and_leaves_nothing_behind() {
    let (mut chat, keys) = chat();
    chat.beside = Some(waits(Ok("Because of `x`.")));
    write(&keys, "next");
    assert!(seen(&mut chat).contains("/btw, no answer yet: why **so**?"));
    catch_up(&mut chat).await;
    let screen = seen(&mut chat);
    assert!(screen.contains("Because of x."), "{screen}");
    assert!(!screen.contains("no answer yet"), "{screen}");
    wait(&mut chat);
    press(&keys, Esc);
    assert_eq!(catch_up(&mut chat).await, None);
    let screen = seen(&mut chat);
    assert!(
        screen.contains("next") && !screen.contains("Because"),
        "{screen}"
    );

    // The last one can be read again.
    chat.input.set("");
    chat.aside = Some(aside().await);
    assert!(chat.ask_beside("/btw"));
    assert!(seen(&mut chat).contains("Because of x."));
    wait(&mut chat);
    hold(&keys, Char('c'), KeyModifiers::CONTROL);
    assert_eq!(catch_up(&mut chat).await, None, "the chat stays");
    assert!(!seen(&mut chat).contains("Because of x."));
}

#[tokio::test]
async fn it_can_be_copied_and_stays_when_the_work_ends() {
    let (mut chat, keys) = chat();
    chat.answered_beside(Ok(Answered {
        question: "why?".into(),
        answer: "Because.".into(),
    }));
    let cancel = CancellationToken::new();
    chat.during(&cancel, std::future::ready(())).await;
    assert!(seen(&mut chat).contains("Because."));
    wait(&mut chat);
    write(&keys, "copy");
    press(&keys, Enter);
    catch_up(&mut chat).await;
    assert!(chat.copying.is_some() || chat.hint.is_some());
    assert!(!seen(&mut chat).contains("Because."));
}

#[tokio::test]
async fn a_second_one_waits_in_the_box_and_a_failure_is_said() {
    let (mut chat, _keys) = chat();
    chat.aside = Some(aside().await);
    chat.beside = Some(waits(Err(Error::Other("no network".into()))));
    assert!(chat.ask_beside("/btw and why this?"));
    assert_eq!(chat.input.text(), "/btw and why this?");
    let _ = catch_up(&mut chat).await;
    assert!(seen(&mut chat).contains("no network"));
    assert!(!chat.ask_beside("a message"));
}

#[tokio::test]
async fn a_question_that_nobody_waits_for_any_more_is_stopped() {
    let stopped = CancellationToken::new();
    let beside = Beside {
        question: String::new(),
        work: tokio::spawn(std::future::pending()),
        cancel: stopped.clone(),
    };
    drop(beside);
    assert!(stopped.is_cancelled());
}
