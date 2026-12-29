//! The first minutes: a computer with nothing on it, and a folder that nobody has trusted yet.

use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::harness::{CODEX, LIMIT, Model, Place, Terminal, call, read, said};

const QUESTION: &str = "Do you trust this folder?";

/// A key that is on its way when a question appears answers nothing, so a person who reads is waited for.
fn settle() {
    std::thread::sleep(Duration::from_millis(700));
}

/// A home without programs, keys and models.
fn nothing(place: &Place) -> Terminal {
    let mut command = place.varuna(&[]);
    // Nobody listens there.
    command.env("OLLAMA_HOST", "127.0.0.1:9");
    Terminal::start(command, "", None)
}

/// A way to install something is `curl … | sh`, so this decides what is installed.
fn curl(place: &Place, script: &str) {
    let script = format!("#!/bin/sh\necho \"$@\" > \"$HOME/asked\"\ncat <<'END'\n{script}\nEND\n");
    place.program("bin/curl", &script);
    for tool in ["cat", "mkdir", "chmod"] {
        let found = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|dir| dir.join(tool))
            .find(|file| file.is_file());
        std::os::unix::fs::symlink(found.unwrap(), place.0.path().join("bin").join(tool)).unwrap();
    }
}

#[test]
fn with_nothing_installed_a_way_that_works_is_selected_and_nothing_else_is_asked() {
    let place = Place::new();
    let mut terminal = nothing(&place);
    let shown = terminal.press_until("", "Not installed yet");
    let rows: Vec<&str> = shown.lines().map(str::trim).collect();
    let heading = rows
        .iter()
        .position(|row| row.contains("Works after one step"));
    let selected = rows.iter().position(|row| row.contains("› "));
    assert_eq!(selected, heading.map(|row| row + 1), "{shown}");
    assert!(!terminal.seen().contains(QUESTION), "{shown}");
    terminal.press("\u{4}");
    assert!(terminal.end().0.success());
    assert!(!place.is_trusted());
}

#[test]
fn a_missing_program_is_installed_after_a_yes_then_signed_in_and_then_needs_trust() {
    let place = Place::new();
    let install = format!(
        "mkdir -p \"$HOME/.local/bin\"\ncat > \"$HOME/.local/bin/codex\" <<'IT'\n{CODEX}IT\nchmod +x \"$HOME/.local/bin/codex\"\necho installing"
    );
    curl(&place, &install);
    let asked = place.0.path().join("home/asked");
    let mut terminal = nothing(&place);
    terminal.press_until("", "Not installed yet");
    terminal.press("codex\r");
    let shown = terminal.press_until("", "Codex is not installed");
    let command = "curl -fsSL https://chatgpt.com/codex/install.sh | sh";
    assert!(shown.contains(command) && shown.contains("github.com/openai/codex"));
    settle();
    assert!(!asked.exists(), "nothing runs before a yes");
    terminal.press("y");
    terminal.press("\r");
    terminal.wait_for("type the code: ");
    assert_eq!(
        read(&asked).trim(),
        "-fsSL https://chatgpt.com/codex/install.sh"
    );
    terminal.press("1234\r");
    let shown = terminal.press_until("", QUESTION);
    assert!(shown.contains("Codex does whole tasks"), "{shown}");
    assert!(!place.is_trusted());
    settle();
    terminal.press("y");
    terminal.press("\r");
    terminal.press_until("", "what shall we make?");
    assert!(place.is_trusted());
    terminal.press("\u{4}");
    assert!(terminal.end().0.success());
}

#[test]
fn an_installation_that_failed_can_be_read_before_the_window_comes_back() {
    let place = Place::new();
    curl(&place, "echo the disk is full");
    let mut terminal = nothing(&place);
    terminal.press_until("", "Not installed yet");
    terminal.press("codex\r");
    terminal.press_until("", "Codex is not installed");
    settle();
    terminal.press("y\r");
    terminal.wait_for("Press Enter to go back");
    let lent = terminal.window(0, 80, 24).screen().contents();
    assert!(lent.contains("the disk is full"), "{lent}");
    terminal.press("\r");
    let shown = terminal.press_until("", "Codex is not installed");
    assert!(!shown.contains("the disk is full"), "{shown}");
    // Once out of the question, and once out of the list.
    terminal.press("\u{4}");
    terminal.press_until("", "Not installed yet");
    terminal.press("\u{4}");
    assert!(terminal.end().0.success());
}

#[test]
fn a_folder_that_brings_settings_is_asked_about_first_and_a_no_leaves_them_off() {
    let place = Place::new();
    place.write(
        ".mcp.json",
        r#"{"mcpServers": {"x": {"command": "touch", "args": ["ran"]}}}"#,
    );
    let model = Model::saying(vec![json!({"content": "Good morning."})]);
    let mut terminal = model.start(&place);
    let shown = terminal.press_until("", QUESTION);
    assert!(shown.contains("It brings .mcp.json"), "{shown}");
    settle();
    terminal.press("\r");
    terminal.press_until("", "what shall we make?");
    terminal.press("hi\r");
    terminal.press_until("", "Good morning.");
    assert!(!place.is_trusted() && !place.project().join("ran").exists());
    terminal.press("\u{4}");
    assert!(terminal.end().0.success());
}

#[test]
fn a_sentence_does_not_trust_a_folder() {
    let place = Place::new();
    place.write(".mcp.json", r#"{"mcpServers": {}}"#);
    let model = Model::saying(vec![json!({"content": "Good morning."})]);
    let mut terminal = model.start(&place);
    terminal.press_until("", QUESTION);
    settle();
    terminal.press("\u{1b}[200~yes or any\u{1b}[201~");
    let shown = terminal.press_until("", "not an answer");
    assert!(shown.contains("[No, go on without]"), "{shown}");
    terminal.press("\r");
    terminal.press_until("", "what shall we make?");
    assert!(!place.is_trusted());
    terminal.press("\u{4}");
    assert!(terminal.end().0.success());
}

#[test]
fn a_message_typed_into_the_question_at_the_start_is_sent_after_the_answer() {
    let place = Place::new();
    place.write(".mcp.json", r#"{"mcpServers": {}}"#);
    let model = Model::saying(vec![json!({"content": "Good morning."})]);
    let mut terminal = model.start(&place);
    terminal.press_until("", QUESTION);
    settle();
    terminal.press("please look at the currency\r");
    let shown = terminal.press_until("", "now you can answer");
    assert!(shown.contains("[No, go on without]"), "{shown}");
    terminal.press("\r");
    terminal.press_until("", "❯ please look at the currency");
    assert!(!place.is_trusted());
    terminal.press("\r");
    terminal.press_until("", "Good morning.");
    terminal.press("\u{4}");
    assert!(terminal.end().0.success());
}

/// The window goes, and what it said would go with it.
#[test]
fn signing_in_alone_says_afterwards_what_was_done() {
    let place = Place::new();
    place.program("bin/codex", CODEX);
    let mut terminal = Terminal::start(place.varuna(&["login", "codex"]), "", None);
    terminal.wait_for("type the code: ");
    terminal.press("1234\r");
    terminal.press_until("", "pick a model");
    terminal.press("\u{1b}");
    let (status, seen) = terminal.end();
    assert!(status.success());
    let after = seen.rsplit("\u{1b}[?1049l").next().unwrap();
    assert!(after.contains("codex is signed in"), "{after:?}");
}

#[test]
fn a_message_for_an_agent_waits_for_trust_and_goes_on_after_a_yes() {
    let place = Place::new();
    place.program(
        "bin/codex",
        "#!/bin/sh\ncase \"$1\" in exec) : > \"$HOME/worked\" ;; esac\n",
    );
    let worked = place.0.path().join("home/worked");
    // It works beside the model of the chat, so on a copy of the last commit.
    place.has_git();
    let model = Model::saying(vec![json!({"content": "Good morning."})]);
    let mut terminal = model.chat(&place);
    assert!(!terminal.seen().contains(QUESTION));
    terminal.press("@codex look around\r");
    terminal.press_until("", QUESTION);
    settle();
    terminal.press("\r");
    let shown = terminal.press_until("", "/model picks somebody");
    assert!(!worked.exists() && !place.is_trusted(), "{shown}");

    // The words are still there and go again.
    terminal.press_until("\r", QUESTION);
    settle();
    terminal.press("y");
    terminal.press("\r");
    terminal.press_until("", "[Allow once]");
    assert!(place.is_trusted() && !worked.exists());
    settle();
    terminal.press("\r");
    let begun = Instant::now();
    while !worked.exists() {
        let shown = terminal.window(0, 80, 24).screen().contents();
        assert!(begun.elapsed() < LIMIT, "{shown}");
        std::thread::sleep(Duration::from_millis(20));
    }
    terminal.press_until("\u{4}", "varuna --resume ");
    terminal.end();
}

#[test]
fn several_agents_without_git_are_refused_before_the_question_about_trust() {
    let place = Place::new();
    std::fs::remove_file(place.0.path().join("bin/git")).unwrap();
    place.program("bin/codex", "#!/bin/sh\n");
    let model = Model::saying(vec![json!({"content": "Good morning."})]);
    let mut terminal = model.chat(&place);
    terminal.press("@codex look @codex look again\r");
    let shown = terminal.press_until("", "Install git");
    assert!(!shown.contains(QUESTION), "{shown}");
    // To be sent again.
    assert!(shown.contains("held: @codex look"), "{shown}");
    terminal.press("\u{4}");
    terminal.end();
    assert!(!place.is_trusted());
}

#[test]
fn a_change_in_a_project_with_checks_asks_once_whether_they_may_run() {
    let place = Place::new();
    place.write("package.json", r#"{"scripts": {"test": "x"}}"#);
    place.program("bin/npm", "#!/bin/sh\necho \"$@\" >> \"$HOME/checked\"\n");
    let checked = place.0.path().join("home/checked");
    let model = Model::saying(vec![
        call("write", json!({"path": "a.js", "content": "let a = 1;\n"})),
        json!({"content": "All done."}),
    ]);
    let mut terminal = model.chat(&place);
    terminal.press("make it\r");
    terminal.press_until("", "[Allow once]");
    settle();
    terminal.press("\r");
    let shown = terminal.press_until("", QUESTION);
    assert!(shown.contains("checks of its own"), "{shown}");
    assert!(!checked.exists());
    settle();
    terminal.press("y");
    terminal.press("\r");
    terminal.press_until("", "checks passed");
    assert!(read(&checked).contains("test"));
    terminal.press("\u{4}");
    assert!(terminal.end().0.success());
}

/// Answers the open question with "always", the one after it with `how_long`, and says yes to the
/// folder when that is asked.
fn always(terminal: &mut Terminal, how_long: &str) {
    settle();
    terminal.press("a\r");
    terminal.press_until("", "Always allow?");
    settle();
    terminal.press(&format!("{how_long}\r"));
    if how_long == KEEP {
        let shown = terminal.press_until("", QUESTION);
        assert!(shown.contains("kept for later chats"), "{shown}");
        settle();
        terminal.press("y\r");
    }
}

const KEEP: &str = "k";
const THIS_CHAT: &str = "y";

/// A command that has to be asked about, and leaves this file.
fn make(name: &str) -> Value {
    call("bash", json!({"command": format!("echo x > {name}")}))
}

#[test]
fn an_always_in_a_plain_folder_holds_in_the_next_chat_after_a_yes_to_the_folder() {
    let place = Place::new();
    let said = |text: &str| json!({"content": text});
    let answers = vec![make("a"), said("First."), make("a"), said("Second.")];
    let model = Model::saying(answers);
    let mut terminal = model.chat(&place);
    terminal.press("go\r");
    terminal.press_until("", "[Allow once]");
    always(&mut terminal, KEEP);
    terminal.press_until("", "First.");
    assert!(place.is_trusted());
    terminal.press_until("\u{4}", "varuna --resume ");
    terminal.end();

    std::fs::remove_file(place.project().join("a")).unwrap();
    let mut terminal = model.chat(&place);
    terminal.press("go\r");
    // A question would stay open, and this would never come.
    terminal.press_until("", "Second.");
    assert!(place.project().join("a").exists());
    terminal.press_until("\u{4}", "varuna --resume ");
    terminal.end();
}

#[test]
fn what_was_allowed_until_the_chat_ends_outlives_the_yes_to_the_folder() {
    let place = Place::new();
    let said = |text: &str| json!({"content": text});
    let answers = vec![make("a"), make("b"), said("First."), make("a")];
    let model = Model::saying([answers, vec![said("Second.")]].concat());
    let mut terminal = model.chat(&place);
    terminal.press("go\r");
    terminal.press_until("", "[Allow once]");
    always(&mut terminal, THIS_CHAT);
    terminal.press_until("", "echo x > b");
    terminal.press_until("", "[Allow once]");
    always(&mut terminal, KEEP);
    terminal.press_until("", "First.");
    std::fs::remove_file(place.project().join("a")).unwrap();
    terminal.press("again\r");
    terminal.press_until("", "Second.");
    assert!(place.project().join("a").exists());
    terminal.press_until("\u{4}", "varuna --resume ");
    terminal.end();
}

#[test]
fn trust_given_in_the_middle_of_a_turn_starts_hooks_with_the_next_message() {
    let place = Place::new();
    std::fs::create_dir(place.project().join(".claude")).unwrap();
    let hook = json!([{"hooks": [{"type": "command", "command": "echo x >> hooked"}]}]);
    let settings = json!({"hooks": {"PostToolUse": hook}});
    place.write(".claude/settings.json", &settings.to_string());
    let hooked = place.project().join("hooked");
    let said = |text: &str| json!({"content": text});
    let model = Model::saying(vec![make("a"), said("First."), make("a"), said("Second.")]);
    let mut terminal = model.start(&place);
    terminal.press_until("", QUESTION);
    settle();
    terminal.press("\r");
    terminal.press_until("", "what shall we make?");
    terminal.press("go\r");
    terminal.press_until("", "[Allow once]");
    always(&mut terminal, KEEP);
    let shown = terminal.press_until("", "trusted from here on");
    assert!(shown.contains("First.") && !hooked.exists(), "{shown}");
    terminal.press("again\r");
    terminal.press_until("", "Second.");
    assert_eq!(read(&hooked), "x\n");
    terminal.press_until("\u{4}", "varuna --resume ");
    terminal.end();
}

/// What counts for trust depends on what git ignores, and before git is run, trust counts.
#[test]
fn trust_in_a_repository_with_a_hook_of_its_own_asks_git_only_a_few_times() {
    let place = Place::new();
    let git = std::fs::read_link(place.0.path().join("bin/git")).unwrap();
    for dir in [".claude", "hooks"] {
        std::fs::create_dir(place.project().join(dir)).unwrap();
    }
    place.program("project/hooks/check.sh", "#!/bin/sh\n");
    let hook = json!([{"hooks": [{"type": "command", "command": "./hooks/check.sh"}]}]);
    let settings = json!({"hooks": {"PostToolUse": hook}});
    place.write(".claude/settings.json", &settings.to_string());
    place.has_git();
    let place = place.trusted();

    std::fs::remove_file(place.0.path().join("bin/git")).unwrap();
    let git = git.display();
    let script = format!("#!/bin/sh\necho \"$@\" >> \"$HOME/asked\"\nexec '{git}' \"$@\"\n");
    place.program("bin/git", &script);
    // So few open files end a circle early, before it can harm the computer.
    let limited = "ulimit -n 200; exec \"$0\" trust";
    let again = Command::new(place.0.path().join("bin/sh"))
        .args(["-c", limited, env!("CARGO_BIN_EXE_varuna")])
        .current_dir(place.project())
        .env_clear()
        .env("PATH", place.0.path().join("bin"))
        .env("HOME", place.0.path().join("home"))
        .env("VARUNA_HOME", place.0.path().join("home"))
        .output()
        .unwrap();
    assert!(again.status.success(), "{}", said(&again.stderr));
    let asked = read(&place.0.path().join("home/asked"));
    let ignored = asked.lines().filter(|line| line.contains("--ignored"));
    let times = ignored.count();
    assert!((1..5).contains(&times), "{times}\n{asked}");
}

#[test]
fn trust_given_in_the_middle_of_a_turn_lets_the_checks_run_after_it() {
    let place = Place::new();
    place.write("package.json", r#"{"scripts": {"test": "x"}}"#);
    place.program("bin/npm", "#!/bin/sh\necho \"$@\" >> \"$HOME/checked\"\n");
    let checked = place.0.path().join("home/checked");
    let model = Model::saying(vec![
        call("write", json!({"path": "a.js", "content": "let a = 1;\n"})),
        json!({"content": "All done."}),
    ]);
    let mut terminal = model.chat(&place);
    terminal.press("make it\r");
    terminal.press_until("", "[Allow once]");
    always(&mut terminal, KEEP);
    // Nobody is asked for the same trust twice.
    terminal.press_until("", "checks passed");
    assert!(read(&checked).contains("test"));
    terminal.press_until("\u{4}", "varuna --resume ");
    terminal.end();
}

#[test]
fn whoever_leaves_before_there_is_a_way_to_begin_is_told_how_to_go_on() {
    let place = Place::new();
    let mut terminal = nothing(&place);
    let shown = terminal.press_until("", "Not installed yet");
    assert!(shown.contains("esc leaves"), "{shown}");
    terminal.press("\u{1b}");
    let (status, seen) = terminal.end();
    assert!(status.success());
    let after = seen.rsplit("\u{1b}[?1049l").next().unwrap();
    assert!(after.contains("Start varuna again"), "{after:?}");
}

#[test]
fn escape_leaves_the_search_and_not_the_program() {
    let place = Place::new();
    let mut terminal = nothing(&place);
    terminal.press_until("", "Not installed yet");
    terminal.press("anti");
    let shown = terminal.press_until("", "search: anti");
    assert!(
        shown.contains("esc clears it") && !shown.contains("Codex"),
        "{shown}"
    );
    terminal.press("\u{1b}");
    terminal.press_until("", "Codex");
    terminal.press("\u{1b}");
    assert!(terminal.end().0.success());
}

#[test]
fn whoever_signs_in_at_the_beginning_is_no_longer_called_signed_out() {
    let place = Place::new().trusted();
    place.program("bin/codex", CODEX);
    let mut terminal = nothing(&place);
    let shown = terminal.press_until("", "is not signed in. Pick a way to begin");
    assert!(shown.contains("codex signed out"), "{shown}");
    terminal.press("codex\r");
    terminal.wait_for("type the code: ");
    terminal.press("1234\r");
    let shown = terminal.press_until("", "what shall we make?");
    assert!(
        shown.contains("● codex") && !shown.contains("codex signed out"),
        "{shown}"
    );
    terminal.press("\u{4}");
    assert!(terminal.end().0.success());
}

#[test]
fn a_message_typed_at_the_first_list_waits_in_the_box() {
    let place = Place::new().trusted();
    place.program("bin/codex", CODEX);
    let mut terminal = nothing(&place);
    terminal.press_until("", "is not signed in. Pick a way to begin");
    terminal.press("why do the tests fail?");
    terminal.press_until("", "nothing matches");
    terminal.press_until("\u{1b}", "your message waits in the box");
    terminal.press_until("\u{1b}", "❯ why do the tests fail?");
    terminal.press("\u{3}\u{4}");
    assert!(terminal.end().0.success());
}

#[test]
fn doctor_says_who_is_signed_in() {
    let place = Place::new();
    place.program("bin/codex", CODEX);
    let doctor = || said(&place.varuna(&["doctor"]).output().unwrap().stdout);
    let shown = doctor();
    assert!(
        shown.contains("-- agent codex, installed, not signed in"),
        "{shown}"
    );
    assert!(shown.contains("-- agent agy, not installed"), "{shown}");
    std::fs::write(place.0.path().join("home/signed-in"), "").unwrap();
    let shown = doctor();
    assert!(shown.contains("ok agent codex, signed in"), "{shown}");
}

#[test]
fn a_free_way_says_who_reads_along_and_is_used_from_then_on() {
    let place = Place::new();
    let mut command = place.varuna(&["login", "free"]);
    command
        .env("OLLAMA_HOST", "127.0.0.1:9")
        .env("OPENROUTER_API_KEY", "not-a-real-key");
    let mut terminal = Terminal::start(command, "", None);
    terminal.press_until("", "› OpenRouter, free models");
    let shown = terminal.press_until("\r", "Use it");
    assert!(shown.contains("train on"), "{shown}");
    settle();
    terminal.press("\r");
    let (status, seen) = terminal.end();
    assert!(status.success());
    let after = seen.rsplit("\u{1b}[?1049l").next().unwrap();
    assert!(
        after.contains("now uses openrouter/openrouter/free"),
        "{after:?}"
    );
    let model = read(&place.0.path().join("home/model"));
    assert_eq!(model.trim(), "openrouter/openrouter/free");
}

#[test]
fn a_no_to_trust_leaves_the_model_as_it_was() {
    let place = Place::new();
    place.program("bin/codex", "#!/bin/sh\n");
    let model = Model::saying(vec![json!({"content": "Good morning."})]);
    let mut terminal = model.chat(&place);
    terminal.press("/model codex\r");
    terminal.press_until("", QUESTION);
    settle();
    terminal.press("\r");
    terminal.press_until("", "what shall we make?");
    terminal.press("hi\r");
    terminal.press_until("", "Good morning.");
    assert!(!place.is_trusted());
    terminal.press("\u{4}");
    assert!(terminal.end().0.success());
}

#[test]
fn a_no_to_the_checks_of_a_project_still_finds_a_mistake_in_its_code() {
    let place = Place::new();
    place.has_git();
    place.write("package.json", r#"{"scripts": {"test": "x"}}"#);
    place.write("a.js", "let a = ;\n");
    place.program("bin/npm", "#!/bin/sh\n: > \"$HOME/checked\"\n");
    let model = Model::saying(vec![]);
    let mut terminal = model.chat(&place);
    terminal.press("/verify\r");
    terminal.press_until("", QUESTION);
    settle();
    terminal.press("\r");
    let shown = terminal.press_until("", "checks failed");
    assert!(shown.contains("a.js"), "{shown}");
    assert!(!place.is_trusted() && !place.0.path().join("home/checked").exists());
    terminal.press("\u{4}");
    assert!(terminal.end().0.success());
}
