//! Messages on the desktop, for somebody who went to another window.

use std::process::Command;

use serde_json::json;

use crate::harness::{LIMIT, Model, Place, Terminal, call};

const AWAY: &str = "\x1b[O";
const IN_FRONT: &str = "\x1b[I";
/// How kitty is asked for a message.
const MESSAGE: &str = "\x1b]99;";

fn in_kitty(model: &Model, place: &Place) -> Terminal {
    kitty(model.command(place))
}

fn kitty(mut command: Command) -> Terminal {
    command.env("TERM", "xterm-kitty");
    let mut terminal = Terminal::start(command, "", None);
    terminal.wait_for("what shall we make?");
    terminal
}

/// The last message, title and text.
fn told(terminal: &mut Terminal) -> Vec<String> {
    use base64::Engine as _;
    terminal.wait_for("p=body");
    let begun = std::time::Instant::now();
    loop {
        let seen = terminal.seen();
        let parts = seen.split(MESSAGE).skip(1);
        let parts = parts.filter_map(|part| part.split_once("\x1b\\")?.0.split_once(';'));
        let texts: Vec<_> = parts.map(|(_, text)| text.to_owned()).collect();
        if texts.len() == 2 {
            let engine = base64::engine::general_purpose::STANDARD;
            let decode = |text: &String| String::from_utf8(engine.decode(text).unwrap()).unwrap();
            return texts.iter().map(decode).collect();
        }
        assert!(begun.elapsed() < LIMIT, "{texts:?}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn whoever_went_away_hears_that_it_is_done() {
    let place = Place::new().trusted();
    let model = Model::saying(vec![json!({"content": "Good morning."})]);
    let mut terminal = in_kitty(&model, &place);
    terminal.press(AWAY);
    terminal.press("hi\r");
    assert_eq!(told(&mut terminal), ["Varuna in project", "It is done."]);
    terminal.press("\u{4}");
    let (_, seen) = terminal.end();
    let on = seen.rfind("\x1b[?1004h").unwrap();
    assert!(seen.rfind("\x1b[?1004l").unwrap() > on, "it still reports");
}

#[test]
fn whoever_went_away_hears_that_a_question_waits() {
    let place = Place::new().trusted();
    let model = Model::saying(vec![call("bash", json!({"command": "npm publish"}))]);
    let mut terminal = in_kitty(&model, &place);
    terminal.press(AWAY);
    terminal.press("hi\r");
    let told = told(&mut terminal);
    assert_eq!(told[1], "ollama/x needs your permission.");
}

#[test]
fn whoever_went_away_hears_that_it_stopped() {
    let place = Place::new().trusted();
    let model = Model::saying(vec![call("read", json!({"path": "missing"}))]);
    let mut terminal = in_kitty(&model, &place);
    terminal.press(AWAY);
    terminal.press("hi\r");
    assert_eq!(told(&mut terminal)[1], "It stopped before it was done.");
}

#[test]
fn whoever_is_there_gets_no_message() {
    let place = Place::new().trusted();
    let model = Model::saying(vec![json!({"content": "Good morning."})]);
    for before in ["", IN_FRONT] {
        let mut terminal = in_kitty(&model, &place);
        terminal.press(before);
        terminal.press("hi\r");
        terminal.press_until("", "Good morning.");
        terminal.press("\u{4}");
        let (_, seen) = terminal.end();
        assert!(!seen.contains(MESSAGE), "{seen}");
    }
}

#[test]
fn whoever_went_away_hears_that_a_sign_in_has_run_out() {
    let place = Place::new().trusted();
    let codex = r#"#!/bin/sh
case "$*" in
"login status") exit 0 ;;
login) printf 'type the code: '; read code ;;
exec*) echo '{"type":"turn.failed","error":{"message":"401 Unauthorized"}}'; exit 1 ;;
esac
"#;
    place.program("bin/codex", codex);
    let mut terminal = kitty(place.varuna(&["--model", "codex"]));
    terminal.press("hi\r");
    terminal.press_until("", "Permission required");
    terminal.press(AWAY);
    terminal.press_until("\r", "type the code");
    assert_eq!(told(&mut terminal)[1], "You have to sign in again.");
}
