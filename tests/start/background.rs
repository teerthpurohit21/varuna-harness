//! Commands that go on in the background, and what becomes of them when Varuna ends.

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use crate::harness::{LIMIT, Model, Place, Terminal, call, says};

/// Runs what the user types behind `run `, in the background. Of a command that has ended it says so.
fn runs(request: &wiremock::Request) -> ResponseTemplate {
    let body: Value = request.body_json().unwrap();
    let last = body["messages"].as_array().unwrap().last().unwrap();
    let text = last["content"].as_str().unwrap_or_default();
    // What has ended meanwhile stands before the words of the user.
    let words = text.lines().last().filter(|_| last["role"] == "user");
    let command = words.and_then(|words| words.strip_prefix("run "));
    says(&match command {
        Some(command) => call("bash", json!({"command": command, "background": true})),
        None if text.contains("ended in the background") => json!({"content": "So it has ended."}),
        None => json!({"content": "It runs."}),
    })
}

fn place() -> Place {
    let place = Place::new().trusted();
    place.config("[permissions]\nallow = [\"bash\"]\n");
    for tool in ["sleep", "setsid"] {
        let found = ["/usr/bin", "/bin"].map(|dir| Path::new(dir).join(tool));
        let found = found.into_iter().find(|file| file.is_file()).unwrap();
        std::os::unix::fs::symlink(found, place.0.path().join("bin").join(tool)).unwrap();
    }
    place
}

fn wait_until(what: &str, mut is_so: impl FnMut() -> bool) {
    let begun = Instant::now();
    while !is_so() {
        assert!(begun.elapsed() < LIMIT, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_chat_shows_what_runs_and_the_user_can_end_it() {
    let place = place();
    let model = Model::with(runs);
    let mut terminal = model.chat(&place);
    terminal.press("run echo ready; until [ -e go ]; do sleep 0.05; done\r");
    terminal.press_until("", "1 in the background");
    place.write("go", "");
    let shown = terminal.press_until("", "So it has ended.");
    assert!(!shown.contains("1 in the background"), "{shown}");

    terminal.press("run echo listening; sleep 600\r");
    terminal.press_until("", "1 in the background");
    terminal.press("/background\r");
    terminal.press_until("", "› echo listening");
    terminal.press("\r");
    terminal.press_until("", "leave it running");
    let shown = terminal.press_until("", "listening");
    assert!(shown.contains("end it"), "{shown}");
    terminal.press("\u{1b}[B\r");
    let shown = terminal.press_until("", "ended by the user");
    assert!(!shown.contains("1 in the background"), "{shown}");
    // Nobody has asked for more, so no turn begins.
    let asked = model.requests().len();
    terminal.press("run sleep 601\r");
    terminal.press_until("", "1 in the background");
    assert_eq!(model.requests().len(), asked + 2);

    terminal.press("\u{4}");
    let (status, seen) = terminal.end();
    assert!(status.success(), "{seen}");
    let mut after = vt100::Parser::default();
    after.process(seen.as_bytes());
    let left = after.screen().contents();
    assert!(left.contains("ended with the chat: `sleep 601`"), "{left}");
}

/// The number in this file, once it is there.
fn number(file: &Path) -> i32 {
    let mut found = None;
    wait_until("the command has not begun", || {
        let text = std::fs::read_to_string(file).unwrap_or_default();
        found = text.strip_suffix('\n').and_then(|pid| pid.parse().ok());
        found.is_some()
    });
    found.unwrap()
}

/// Gone, or waiting for init.
fn is_gone(pid: i32) -> bool {
    let out = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let state = String::from_utf8_lossy(&out.stdout);
    state.trim().is_empty() || state.trim().starts_with('Z')
}

/// The guard of this Varuna.
fn guard_of(varuna: u32) -> Option<i32> {
    let out = std::process::Command::new("ps")
        .args(["-axo", "pid=,ppid=,args="])
        .output()
        .unwrap();
    let list = String::from_utf8_lossy(&out.stdout).into_owned();
    list.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        let (pid, parent) = (words.next()?.parse().ok()?, words.next()?);
        let is_guard = parent == varuna.to_string() && words.next_back() == Some("__guard");
        is_guard.then_some(pid)
    })
}

/// `$$` is the number of the shell, also in a part that goes on in a session of its own.
const COMMAND: &str = "echo $$ > pid; sleep 600";
#[cfg(target_os = "linux")]
const SERVER: &str = "(setsid sh -c 'echo $$ > server; sleep 601' &); echo $$ > pid; sleep 600";

#[test]
fn nothing_is_left_after_a_varuna_that_was_killed() {
    let place = place();
    let model = Model::with(runs);
    let mut terminal = model.chat(&place);
    terminal.press(&format!("run {COMMAND}\r"));
    let command = number(&place.project().join("pid"));
    let varuna = terminal.child.id();
    let guard = guard_of(varuna).expect("somebody watches");
    terminal.child.kill().unwrap();
    wait_until("the command goes on", || is_gone(command));
    wait_until("the guard goes on", || is_gone(guard));
}

/// The user types it behind `!`, and Varuna waits for it.
#[test]
fn a_command_of_the_user_ends_with_varuna() {
    let killed = |terminal: &mut Terminal| terminal.child.kill().unwrap();
    let left = |terminal: &mut Terminal| terminal.press("\u{4}");
    let told = |terminal: &mut Terminal| {
        let varuna = i32::try_from(terminal.child.id()).unwrap();
        // SAFETY: a plain call. The test has started it.
        unsafe { libc::kill(varuna, libc::SIGTERM) };
    };
    type End<'a> = &'a dyn Fn(&mut Terminal);
    let ends: [(&str, End); 3] = [("killed", &killed), ("left", &left), ("told", &told)];
    for (how, end) in ends {
        let place = place();
        let model = Model::with(runs);
        let mut terminal = model.chat(&place);
        terminal.press(&format!("!{COMMAND}\r"));
        let command = number(&place.project().join("pid"));
        end(&mut terminal);
        wait_until(how, || is_gone(command));
        terminal.end();
    }
}

/// Runs a command for `run `, and then wants to write a file: at once, or when the command has ended.
fn writes(at_once: bool) -> impl Fn(&wiremock::Request) -> ResponseTemplate {
    move |request| {
        let body: Value = request.body_json().unwrap();
        let all = body["messages"].as_array().unwrap();
        let has = |words: &str| all.iter().any(|one| one.to_string().contains(words));
        let last = all.last().unwrap();
        let ended = last.to_string().contains("ended in the background");
        let due = match at_once {
            true => last["role"] == "tool" && !has("new.txt"),
            false => ended,
        };
        if due {
            let file = json!({"path": "new.txt", "content": "written"});
            return says(&call("write", file));
        }
        if has("new.txt") {
            return says(&json!({"content": "That is all."}));
        }
        runs(request)
    }
}

/// The name of the panel. Its choices are on screen too.
const QUESTION: &str = "Permission required";
const WAITS: &str = "run until [ -e go ]; do sleep 0.05; done\r";

fn screen(terminal: &Terminal) -> String {
    terminal.window(0, 80, 24).screen().contents()
}

#[test]
fn a_command_that_ends_answers_no_open_question() {
    let place = place();
    let model = Model::with(writes(true));
    let mut terminal = model.chat(&place);
    terminal.press(WAITS);
    terminal.press_until("", QUESTION);
    let asked = model.requests().len();
    place.write("go", "");
    // Time for the command to end, which the question hides, and for somebody to read it.
    std::thread::sleep(Duration::from_secs(2));
    let shown = screen(&terminal);
    assert!(shown.contains(QUESTION), "{shown}");
    assert_eq!(model.requests().len(), asked);
    let file = place.project().join("new.txt");
    assert!(!file.exists());

    // A letter selects, and Enter says it.
    terminal.press("y\r");
    let shown = terminal.press_until("", "That is all.");
    assert!(file.exists());
    assert!(!shown.contains("1 in the background"), "{shown}");
}

#[test]
fn what_the_user_is_typing_answers_no_question_of_a_turn_that_begins_by_itself() {
    let place = place();
    let model = Model::with(writes(false));
    let mut terminal = model.chat(&place);
    terminal.press(WAITS);
    terminal.press_until("", "It runs.");
    let file = place.project().join("new.txt");
    terminal.press("my next mess");
    place.write("go", "");
    // They go on typing until it is there, and a bit longer.
    let begun = Instant::now();
    while !screen(&terminal).contains(QUESTION) {
        assert!(begun.elapsed() < LIMIT, "{}", screen(&terminal));
        terminal.press("y");
        std::thread::sleep(Duration::from_millis(30));
    }
    terminal.press("y\r");
    std::thread::sleep(Duration::from_secs(1));
    // By now they have seen it, but nothing is chosen.
    terminal.press("\r");
    std::thread::sleep(Duration::from_millis(300));
    let shown = screen(&terminal);
    assert!(shown.contains(QUESTION), "{shown}");
    assert!(!shown.contains("[Allow once]"), "{shown}");
    assert!(!file.exists());

    // The second Enter leaves the reason empty.
    terminal.press("n\r\r");
    let shown = terminal.press_until("", "That is all.");
    assert!(shown.contains("my next messy"), "{shown}");
    assert!(!file.exists());
}

/// Only Linux tells who has started a program that has left its command.
#[cfg(target_os = "linux")]
#[test]
fn a_server_that_has_left_its_command_ends_with_varuna() {
    let killed = |terminal: &mut Terminal| terminal.child.kill().unwrap();
    let left = |terminal: &mut Terminal| terminal.press("\u{4}");
    let ends: [&dyn Fn(&mut Terminal); 2] = [&killed, &left];
    for end in ends {
        let place = place();
        let model = Model::with(runs);
        let mut terminal = model.chat(&place);
        terminal.press(&format!("run {SERVER}\r"));
        let command = number(&place.project().join("pid"));
        let server = number(&place.project().join("server"));
        end(&mut terminal);
        for pid in [command, server] {
            wait_until("it goes on", || is_gone(pid));
        }
    }
}

/// The guard does not know this one: it works elsewhere, and somebody else may use it by now.
#[cfg(target_os = "linux")]
#[test]
fn what_works_elsewhere_by_now_is_left_alone_and_named() {
    let place = place();
    let model = Model::with(runs);
    let mut terminal = model.chat(&place);
    let file = place.project().join("other");
    let name = file.display();
    let leaves = format!("cd /; (setsid sh -c 'echo $$ > {name}; exec sleep 602' &)");
    terminal.press(&format!(
        "run {leaves}; until [ -s {name} ]; do sleep 0.05; done\r"
    ));
    let other = number(&file);
    terminal.press_until("", "So it has ended.");
    terminal.press("\u{4}");
    let (status, seen) = terminal.end();
    assert!(status.success(), "{seen}");
    // Its arguments could hold a password.
    let named = format!("Still running, because you may be using it: sleep (process {other})\r\n");
    assert!(seen.contains(&named), "{seen}");
    assert!(!is_gone(other));
    // SAFETY: a plain call. The test has started it.
    unsafe { libc::kill(other, libc::SIGKILL) };
}
