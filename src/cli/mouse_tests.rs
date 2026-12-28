use crossterm::event::{Event, KeyModifiers};
use serde_json::json;
use tokio::sync::mpsc::UnboundedSender;

use super::*;
use crate::cli::chat::tests::{ask, catch_up, chat, from, rows, seen, team, wait, with_tasks};
use crate::permissions::Wish;

fn mouse(keys: &UnboundedSender<Event>, kind: MouseEventKind, (column, row): (usize, usize)) {
    let event = MouseEvent {
        kind,
        column: column.try_into().unwrap(),
        row: row.try_into().unwrap(),
        modifiers: KeyModifiers::NONE,
    };
    keys.send(Event::Mouse(event)).unwrap();
}

const DOWN: MouseEventKind = MouseEventKind::Down(MouseButton::Left);
const DRAG: MouseEventKind = MouseEventKind::Drag(MouseButton::Left);
const UP: MouseEventKind = MouseEventKind::Up(MouseButton::Left);

/// Where this text begins in the window.
fn find(chat: &mut Chat, wanted: &str) -> (usize, usize) {
    let rows = rows(chat);
    let place = rows.iter().enumerate().find_map(|(n, row)| {
        let before = row.text.split_once(wanted)?.0;
        Some((text::width(before), n))
    });
    place.unwrap_or_else(|| panic!("no {wanted:?} in:\n{}", seen(chat)))
}

async fn click(chat: &mut Chat, keys: &UnboundedSender<Event>, at: (usize, usize)) -> Option<Did> {
    mouse(keys, DOWN, at);
    mouse(keys, UP, at);
    catch_up(chat).await
}

fn long(chat: &mut Chat) {
    let lines: String = (1..=100).map(|n| format!("some line {n}\n")).collect();
    chat.say(&lines);
    rows(chat);
}

#[tokio::test]
async fn the_wheel_goes_back_and_a_click_leads_to_the_end() {
    let (mut chat, keys) = chat();
    long(&mut chat);
    mouse(&keys, MouseEventKind::ScrollUp, (5, 5));
    catch_up(&mut chat).await;
    let shown = seen(&mut chat);
    assert!(shown.contains("↓ 3 more lines"), "{shown}");
    let jump = find(&mut chat, "more lines");
    click(&mut chat, &keys, jump).await;
    assert!(chat.page.follows());
}

#[tokio::test]
async fn the_wheel_over_a_question_scrolls_what_it_is_about() {
    let (mut chat, keys) = chat();
    long(&mut chat);
    let script: String = (1..=60).map(|n| format!("step {n}\n")).collect();
    let call = crate::protocol::ToolCall {
        id: "1".into(),
        name: "bash".into(),
        arguments: json!({ "command": script }),
    };
    let approver = chat.approver();
    let answer =
        tokio::spawn(async move { approver.approve(Wish::new(&call, "why", "rule")).await });
    catch_up(&mut chat).await;
    let over = find(&mut chat, "step 2");
    mouse(&keys, MouseEventKind::ScrollDown, over);
    catch_up(&mut chat).await;
    assert!(!seen(&mut chat).contains("step 1\n") && chat.page.follows());
    // Above it is still the conversation.
    mouse(&keys, MouseEventKind::ScrollUp, (3, 1));
    catch_up(&mut chat).await;
    assert!(!chat.page.follows());
    answer.abort();
}

#[tokio::test]
async fn a_click_picks_a_button_once_it_was_seen() {
    let (mut chat, keys) = chat();
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    let button = find(&mut chat, "Allow once");
    click(&mut chat, &keys, button).await;
    assert!(!answer.is_finished(), "it came up under the mouse");
    wait(&mut chat);
    click(&mut chat, &keys, button).await;
    assert_eq!(answer.await.unwrap(), crate::permissions::Approval::Once);
}

#[tokio::test]
async fn a_click_opens_an_agent() {
    let (mut chat, keys) = chat();
    chat.busy = true;
    chat.live().send(team("claude + codex"));
    chat.live().send(from("codex", "I read it all.\n"));
    catch_up(&mut chat).await;
    for wanted in ["I read it all.", "╰ codex"] {
        let place = find(&mut chat, wanted);
        click(&mut chat, &keys, place).await;
        assert_eq!(chat.opened, Some(1), "{wanted}");
        chat.opened = None;
    }
}

/// Select from one text to the end of another, and return what would be copied.
fn select(chat: &mut Chat, from: &str, to: &str) -> String {
    let (start, end) = (find(chat, from), find(chat, to));
    chat.press(start);
    chat.drag_to((end.0 + text::width(to) - 1, end.1));
    let drag = chat.drag.take().unwrap();
    let ((from, first), (to, last)) = drag.ends();
    let copy = |page: &mut Page, pane: &Pane| page.copy((from, first), (to, last + 1), pane);
    chat.on_text(drag.in_panel, copy).unwrap()
}

#[tokio::test]
async fn a_selection_is_copied_as_it_was_written() {
    let (mut chat, _keys) = chat();
    let words: Vec<String> = (0..40).map(|n| format!("word{n}")).collect();
    chat.answer(&format!("{}\n\nnext", words.join(" ")));
    let copied = select(&mut chat, "word0", "next");
    assert_eq!(
        copied,
        format!("{}\n\nnext", words.join(" ")),
        "no breaks of the window"
    );
    // The same from below to above.
    assert_eq!(select(&mut chat, "word3 ", "word5"), "word3 word4 word5");
}

#[tokio::test]
async fn what_is_selected_is_lit_and_stands_still_while_text_arrives() {
    let (mut chat, _keys) = chat();
    long(&mut chat);
    let (column, row) = find(&mut chat, "line 95");
    chat.press((column, row));
    chat.drag_to((column + 6, row));
    chat.say("something new\n");
    let lit = rows(&mut chat)[row].text.clone();
    assert!(lit.contains("\x1b[7mline 95"), "{lit:?}");
    let drag = chat.drag.take().unwrap();
    assert!(drag.followed);
}

#[tokio::test]
async fn letting_go_copies_and_follows_the_end_again() {
    let (mut chat, keys) = chat();
    long(&mut chat);
    let (column, row) = find(&mut chat, "line 95");
    mouse(&keys, DOWN, (column, row));
    mouse(&keys, DRAG, (column + 6, row));
    mouse(&keys, UP, (column + 6, row));
    catch_up(&mut chat).await;
    assert!(chat.drag.is_none() && chat.page.follows());
    assert!(chat.copying.is_some() || chat.hint.is_some());
}

#[tokio::test]
async fn dragging_to_the_edge_goes_on_in_that_direction() {
    let (mut chat, _keys) = chat();
    long(&mut chat);
    let start = find(&mut chat, "line 95");
    chat.press(start);
    chat.drag_to((start.0, 0));
    assert_eq!(find(&mut chat, "line 75").1, 0);
    for _ in 0..10 {
        chat.drag_on();
    }
    assert_eq!(find(&mut chat, "line 75").1, 10);
    // Below the page, where the box is, it goes the other way.
    chat.drag_to((start.0, 28));
    for _ in 0..4 {
        chat.drag_on();
    }
    assert_eq!(find(&mut chat, "line 75").1, 6);
}

#[tokio::test]
async fn what_a_question_is_about_can_be_copied_too() {
    let (mut chat, _keys) = chat();
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    assert_eq!(select(&mut chat, "cargo", "publish"), "cargo publish");
    answer.abort();
}

#[tokio::test]
async fn a_click_on_the_list_of_tasks_folds_and_opens_it() {
    let (mut chat, keys) = chat();
    with_tasks(&mut chat);
    for shown in [true, false, true] {
        assert_eq!(seen(&mut chat).contains("[ ] task 4"), shown);
        let row = find(&mut chat, "2 of 5 done");
        click(&mut chat, &keys, row).await;
    }
}

#[tokio::test]
async fn the_click_that_brings_the_window_to_the_front_presses_no_button() {
    let (mut chat, keys) = chat();
    let answer = ask(&chat);
    catch_up(&mut chat).await;
    let button = find(&mut chat, "Allow once");
    wait(&mut chat);
    keys.send(Event::FocusGained).unwrap();
    click(&mut chat, &keys, button).await;
    assert!(!answer.is_finished());
}
