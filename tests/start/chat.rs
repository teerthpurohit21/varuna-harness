//! The window of a chat.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use crate::harness::{CODEX, LIMIT, Model, Place, call, echoes, says};

#[test]
fn a_chat_has_a_window_of_its_own_and_gives_the_terminal_back() {
    let place = Place::new().trusted();
    let model = Model::saying(vec![json!({"content": "Good morning."})]);
    let mut terminal = model.chat(&place);
    assert!(terminal.window(0, 80, 24).screen().alternate_screen());
    terminal.press("hi\r");
    terminal.wait_for("Good morning.");
    let shown = terminal.window(0, 80, 24).screen().contents();
    let last = shown.lines().last().unwrap();
    assert!(
        last.starts_with('╰') && shown.lines().count() == 24,
        "{shown}"
    );

    terminal.press("\u{4}");
    let keyboard = terminal.keyboard.try_clone().unwrap();
    let (status, seen) = terminal.end();
    assert!(status.success(), "{seen}");
    assert!(echoes(&keyboard), "the user would type blind from here on");
    let mut after = vt100::Parser::default();
    after.process(seen.as_bytes());
    let after = after.screen();
    assert!(!after.alternate_screen() && !after.hide_cursor());
    assert_eq!(after.mouse_protocol_mode(), vt100::MouseProtocolMode::None);
    let left = after.contents();
    assert!(left.contains("varuna --resume "), "{left}");
    assert!(!left.contains("Good morning."), "{left}");
}

#[test]
fn a_sign_in_gets_the_normal_terminal_and_the_window_comes_back() {
    let place = Place::new().trusted();
    place.program("bin/codex", CODEX);
    let model = Model::saying(vec![json!({"content": "Good morning."})]);
    let mut terminal = model.chat(&place);
    terminal.press("hi\r");
    terminal.press_until("", "Good morning.");
    terminal.press("/login codex\r");
    terminal.wait_for("type the code: ");
    let lent = terminal.window(0, 80, 24);
    assert!(!lent.screen().alternate_screen() && !lent.screen().hide_cursor());
    let mouse = lent.screen().mouse_protocol_mode();
    assert_eq!(mouse, vt100::MouseProtocolMode::None);
    assert!(echoes(&terminal.keyboard));

    terminal.press("1234\r");
    let shown = terminal.press_until("", "codex is signed in");
    assert!(terminal.window(0, 80, 24).screen().alternate_screen());
    assert!(!shown.contains("type the code"), "{shown}");

    terminal.press_until("", "pick a model");
    terminal.press("\u{1b}");
    terminal.press_until("", "what shall we make?");
    terminal.press("\u{4}");
    let (status, seen) = terminal.end();
    assert!(status.success(), "{seen}");
    let mut after = vt100::Parser::default();
    after.process(seen.as_bytes());
    let left = after.screen().contents();
    let mut lines = left.lines();
    assert!(lines.any(|line| line.starts_with("go on with")), "{left}");
}

#[test]
fn messages_that_failed_are_sent_again_in_the_order_they_were_written() {
    let place = Place::new().trusted();
    let tries = AtomicUsize::new(0);
    let model =
        Model::with(
            move |_: &wiremock::Request| match tries.fetch_add(1, Ordering::Relaxed) {
                0 | 1 => ResponseTemplate::new(400).set_body_string("no"),
                _ => says(&json!({"content": "Good morning."})),
            },
        );
    let mut terminal = model.chat(&place);
    terminal.press("the first\r");
    terminal.press_until("", "held: the first");
    terminal.press("the second\r");
    terminal.press_until("", "held: the second");
    terminal.press("\r");
    terminal.press_until("", "what shall we make?");
    let asked: Vec<Value> = model
        .requests()
        .iter()
        .filter(|request| request.url.path().ends_with("/completions"))
        .map(|request| serde_json::from_slice(&request.body).unwrap())
        .map(|body: Value| body["messages"].as_array().unwrap().last().unwrap()["content"].clone())
        .collect();
    let asked: Vec<&str> = asked.iter().filter_map(Value::as_str).collect();
    assert_eq!(
        asked,
        ["the first", "the second", "the first", "the second"]
    );
    terminal.press("\u{4}");
    assert!(terminal.end().0.success());
}

#[test]
fn enter_allows_a_command_that_was_seen() {
    let place = Place::new().trusted();
    let model = Model::saying(vec![
        call("bash", json!({"command": "echo hi > made.txt"})),
        json!({"content": "All done."}),
    ]);
    let mut terminal = model.chat(&place);
    terminal.press("make it\r");
    terminal.wait_for("[Allow once]");
    assert!(!place.project().join("made.txt").exists());
    terminal.press_until("\r", "╰ yes, once");
    terminal.wait_for("All done.");
    assert!(place.project().join("made.txt").exists());
    terminal.press("\u{4}");
    assert!(terminal.end().0.success());
}

#[test]
fn a_window_that_changes_its_size_is_filled_again() {
    let place = Place::new().trusted();
    let model = Model::saying(vec![json!({"content": "Good morning."})]);
    let mut terminal = model.chat(&place);
    terminal.press("hi\r");
    terminal.wait_for("Good morning.");
    for (columns, rows) in [(40, 12), (120, 40)] {
        let from = terminal.seen.lock().unwrap().len();
        terminal.resize(columns, rows);
        let begun = Instant::now();
        loop {
            let shown = terminal.window(from, columns, rows).screen().contents();
            let last = shown.lines().nth(usize::from(rows) - 1).unwrap_or_default();
            if last.starts_with('╰') && last.chars().count() == usize::from(columns) - 1 {
                assert!(shown.contains("Good morning."), "{shown}");
                break;
            }
            assert!(begun.elapsed() < LIMIT, "{columns}x{rows}: {shown}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    terminal.press("\u{4}");
    assert!(terminal.end().0.success());
}
