//! The window of a chat.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use crate::harness::{CODEX, LIMIT, Model, Place, Terminal, call, echoes, read, says};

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

/// Reads a file, changes it, and says so. In the words of the vendor's program.
const CLAUDE: &str = r#"#!/bin/sh
case "$*" in
--version*) echo "2.0.0 (Claude Code)"; exit ;;
auth*) echo '{"loggedIn": true}'; exit ;;
esac
read -r _
while read -r line; do echo "$line"; done <<'END'
{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"I look "}}}
{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"at the tests."}}}
{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"make test"}}]}}
{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":"two tests failed"}]}}
{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t2","name":"Edit","input":{"file_path":"sea.txt"}}]}}
{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t2","content":"ok"}]},"tool_use_result":{"filePath":"sea.txt","structuredPatch":[{"oldStart":1,"oldLines":1,"newStart":1,"newLines":1,"lines":["-grey","+green"]}]}}
{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"The sea is green."}}}
{"type":"result","subtype":"success","is_error":false,"result":"The sea is green.","session_id":"s1","usage":{"input_tokens":1}}
END
"#;

/// The window as soon as it shows all of this. What was only there before does not count.
fn window_with(terminal: &Terminal, wanted: &[&str]) -> String {
    let begun = Instant::now();
    loop {
        let shown = terminal.window(0, 100, 60).screen().contents();
        if wanted.iter().all(|text| shown.contains(text)) {
            return shown;
        }
        assert!(begun.elapsed() < LIMIT, "{wanted:?} was not shown: {shown}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The conversation in a window that is high enough for all of it, once the work is done. Without the
/// times, which are never the same.
fn conversation(terminal: &Terminal, last: &str) -> String {
    let shown = window_with(terminal, &[last, "what shall we make?"]);
    let is_time = |word: &str| {
        word.strip_suffix('s')
            .is_some_and(|n| n.parse::<f64>().is_ok())
    };
    let rows = shown.lines().map(|row| {
        let words: Vec<&str> = row.split(' ').filter(|word| !is_time(word)).collect();
        words.join(" ").trim_end().to_owned()
    });
    let rows: Vec<String> = rows.collect();
    let from = rows.iter().position(|row| row.contains('❯')).unwrap();
    let to = rows.iter().rposition(|row| row.starts_with('╭')).unwrap();
    rows[from..to].join("\n").trim_end().to_owned()
}

#[test]
fn a_chat_that_is_opened_again_shows_all_that_was_done_in_it() {
    let place = Place::new();
    place.has_git();
    let place = place.trusted();
    place.program("bin/claude", CLAUDE);
    place.config("[permissions]\nallow = [\"agent\", \"bash(false)\"]\n");
    place.write("sky.txt", "red\n");
    let model = Model::saying(vec![
        call("read", json!({"path": "sky.txt"})),
        call("bash", json!({"command": "false"})),
        call("write", json!({"path": "sky.txt", "content": "blue\n"})),
        json!({"content": "The sky is blue."}),
    ]);
    let open = |args: &[&str]| {
        let mut command = place.varuna(args);
        command.env("OLLAMA_HOST", model.address());
        let terminal = Terminal::start(command, "", None);
        terminal.resize(100, 60);
        terminal
    };
    // Returns what it shows in the end, and the way back to it.
    let leave = |mut terminal: Terminal, last: &str| {
        let shown = conversation(&terminal, last);
        terminal.press("\u{4}");
        let (_, seen) = terminal.end();
        let id = seen.rsplit("--resume ").next().unwrap();
        let mut id = id.split(|c: char| !c.is_ascii_alphanumeric() && c != '-');
        (shown, id.next().unwrap().to_owned())
    };
    let mut terminal = open(&["--model", "ollama/x", "--mode", "accept-edits"]);
    terminal.wait_for("what shall we make?");
    terminal.press("paint\r");
    let (first, id) = leave(terminal, "The sky is blue.");
    let mut terminal = open(&["--model", "claude", "--resume", &id]);
    assert_eq!(conversation(&terminal, "The sky is blue."), first);
    terminal.press("and the sea\r");
    let (before, id) = leave(terminal, "The sea is green.");
    for part in [
        "❯ paint",
        "$ false",
        "│ -red",
        "│ +blue",
        "● The sky is blue.",
        "● I look at the tests.",
        "two tests failed",
        "│ -grey",
        "│ +green",
    ] {
        assert!(before.contains(part), "{part}\n{before}");
    }
    let (after, _) = leave(open(&["--resume", &id]), "The sea is green.");
    assert_eq!(after, before);
}

/// Changes two files that git ignores, one of them secret, and names both.
const CHANGES_IGNORED: &str = r#"#!/bin/sh
case "$*" in
--version*) echo "2.0.0 (Claude Code)"; exit ;;
auth*) echo '{"loggedIn": true}'; exit ;;
esac
read -r _
echo its > notes.local
echo its > .env
while read -r line; do echo "$line"; done <<'END'
{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Write","input":{"file_path":"notes.local"}}]}}
{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}
{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t2","name":"Write","input":{"file_path":".env"}}]}}
{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t2","content":"ok"}]}}
{"type":"result","subtype":"success","is_error":false,"result":"It is written.","session_id":"s1","usage":{"input_tokens":1}}
END
"#;

#[test]
fn undo_puts_back_an_ignored_file_that_an_agent_named_alone_changed() {
    let place = Place::new();
    place.has_git();
    let place = place.trusted();
    place.program("bin/claude", CHANGES_IGNORED);
    place.config("[permissions]\nallow = [\"agent\"]\n");
    place.write(".gitignore", "*.local\n.env\n");
    place.write("notes.local", "mine\n");
    place.write(".env", "mine\n");
    let model = Model::saying(vec![json!({"content": "unused"})]);
    let mut command = model.command(&place);
    command.args(["--mode", "accept-edits"]);
    let mut terminal = Terminal::start(command, "", None);
    terminal.resize(100, 60);
    terminal.wait_for("what shall we make?");
    terminal.press("@claude write my notes\r");
    let done = conversation(&terminal, "It is written.");
    assert!(done.contains("not covered by undo: .env"), "{done}");
    let file = |name: &str| read(&place.project().join(name));
    assert_eq!(
        file("notes.local"),
        "its\n",
        "it leads in the user's own folder"
    );
    terminal.press("/undo\r");
    // The message is in the box again, so the window is not as `conversation` expects it.
    let undone = window_with(&terminal, &["the message is in the box"]);
    assert_eq!(file("notes.local"), "mine\n", "{undone}");
    assert_eq!(file(".env"), "its\n");
    assert!(
        undone.contains("Not put back") && undone.contains(".env"),
        "{undone}"
    );
    // The first empties the box, the second leaves.
    for key in ["\u{3}", "\u{4}"] {
        terminal.press(key);
    }
    assert!(terminal.end().0.success());
    assert!(
        model
            .requests()
            .iter()
            .all(|asked| !asked.url.path().ends_with("completions"))
    );
}

/// Asked for a key without a terminal, the library that reads them never comes back.
#[test]
fn closing_the_window_ends_the_chat_also_while_somebody_types() {
    let place = Place::new().trusted();
    let model = Model::saying(vec![json!({"content": "Good morning."})]);
    // By chance one of them can end in time all the same.
    for _ in 0..4 {
        model.chat(&place).close();
    }
}
