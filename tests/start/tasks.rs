//! One task or one command, without a chat.

use std::fs::File;
use std::time::Duration;

use serde_json::{Value, json};

use crate::harness::{Model, Place, Terminal, call, echoes, over_mcp, read, said};

const PLAN: &str = "[[task]]\nid = \"a\"\nobjective = \"x\"\nagent = \"codex\"\n";

#[test]
fn a_question_is_seen_when_the_output_goes_to_a_file() {
    let place = Place::new();
    let model = Model::saying(vec![
        call("bash", json!({"command": "echo hi > made.txt"})),
        json!({"content": "All done."}),
    ]);
    let log = place.0.path().join("log");
    let command = model.run(&place, &[]);
    let mut terminal = Terminal::start(command, "", Some(File::create(&log).unwrap()));
    terminal.wait_for("echo hi > made.txt");
    terminal.wait_for("no, or type why");
    assert!(!place.project().join("made.txt").exists());
    terminal.press("y\n");
    let (status, seen) = terminal.end();
    assert!(status.success(), "{seen}");
    assert!(
        place.project().join("made.txt").exists(),
        "{seen}{}",
        read(&log)
    );
    assert!(
        !read(&log).contains("Permission required"),
        "{}",
        read(&log)
    );
    assert!(
        read(&log).contains("$ echo hi > made.txt"),
        "{}",
        read(&log)
    );
}

/// Only the box of the chat makes a command of the user's own.
#[test]
fn a_task_that_begins_like_a_command_is_text_for_the_model() {
    let place = Place::new();
    let model = Model::saying(vec![json!({"content": "All done."})]);
    let task = "!echo hi > made.txt";
    let mut command = place.varuna(&["run", task, "--model", "ollama/x"]);
    let done = command.env("OLLAMA_HOST", model.address()).output();
    let done = done.unwrap();
    assert!(done.status.success(), "{}", said(&done.stderr));
    let requests = model.requests();
    let asked = requests
        .iter()
        .find(|request| request.url.path().ends_with("/completions"));
    let asked: Value = serde_json::from_slice(&asked.unwrap().body).unwrap();
    let last = asked["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(last["content"], task);

    // A chat takes no first message, so this starts nothing.
    let chat = place.varuna(&[task]).output().unwrap();
    assert!(!chat.status.success());
    assert!(!place.project().join("made.txt").exists());
}

#[test]
fn a_question_is_seen_when_the_errors_go_to_a_file() {
    let place = Place::new();
    let model = Model::saying(vec![
        call("bash", json!({"command": "echo hi > made.txt"})),
        json!({"content": "All done."}),
    ]);
    let log = File::create(place.0.path().join("log")).unwrap();
    let mut terminal = Terminal::with(model.run(&place, &[]), "", [None, Some(log)]);
    terminal.wait_for("no, or type why");
    terminal.press("y\n");
    let (status, seen) = terminal.end();
    assert!(status.success(), "{seen}");
    assert!(place.project().join("made.txt").exists(), "{seen}");
}

#[test]
fn a_step_is_on_the_terminal_while_it_runs() {
    let place = Place::new();
    let command = "read line < fifo";
    let allow = format!("[permissions]\nallow = [\"bash({command})\"]\n");
    place.config(&allow);
    let fifo = place.project().join("fifo");
    let name = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    // SAFETY: a valid name that ends with a zero.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let model = Model::saying(vec![
        call("bash", json!({"command": command})),
        json!({"content": "All done."}),
    ]);
    let mut terminal = Terminal::start(model.run(&place, &[]), "", None);
    terminal.wait_for("running read line < fifo");
    terminal.wait_for("ctrl-c stops");
    std::fs::write(&fifo, "go\n").unwrap();
    let (status, seen) = terminal.end();
    assert!(status.success() && seen.contains("All done."), "{seen}");
    // What was only for the moment is gone at the end.
    let mut screen = vt100::Parser::default();
    screen.process(seen.as_bytes());
    let left = screen.screen().contents();
    assert!(
        !left.contains("stops") && !left.contains("running"),
        "{left}"
    );
    assert!(left.contains("$ read line < fifo"), "{left}");
    assert!(!screen.screen().hide_cursor());
}

#[test]
fn a_first_ctrl_c_is_answered_on_the_screen() {
    let place = Place::new();
    // It does not end when it is asked to, so the message has to stay for a while.
    let command = "trap '' TERM INT; echo started; read line < fifo";
    place.config("[permissions]\nallow = [\"bash\"]\n");
    let name = std::ffi::CString::new(place.project().join("fifo").to_str().unwrap()).unwrap();
    // SAFETY: a valid name that ends with a zero.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let model = Model::saying(vec![call("bash", json!({"command": command}))]);
    let mut terminal = Terminal::start(model.run(&place, &[]), "", None);
    terminal.wait_for("started");
    terminal.press("\u{3}");
    terminal.wait_for("Press Ctrl-C again");
    let (status, seen) = terminal.end();
    assert_eq!(status.code(), Some(130), "{seen}");
    let mut screen = vt100::Parser::default();
    screen.process(seen.as_bytes());
    let left = screen.screen().contents();
    assert!(left.contains("Press Ctrl-C again"), "{left}");
    assert!(!left.contains("ctrl-c stops"), "{left}");
}

#[test]
fn a_failed_command_says_once_which_variables_it_did_not_get() {
    let place = Place::new();
    let model = Model::saying(vec![
        call("bash", json!({"command": "exit 3"})),
        call("bash", json!({"command": "exit 4"})),
        json!({"content": "Both failed."}),
    ]);
    let allow = "[permissions]\nallow = [\"bash(exit*)\"]\n";
    place.config(allow);
    let mut command = model.run(&place, &["--output-format", "json"]);
    command
        .env("GH_TOKEN", "secret-value")
        .env("OPENAI_API_KEY", "sk-x");
    let shown = said(&command.output().unwrap().stdout);
    let ends: Vec<&str> = shown.lines().filter(|l| l.contains("tool_end")).collect();
    assert_eq!(ends.len(), 2, "{shown}");
    assert!(ends[0].contains("GH_TOKEN") && ends[0].contains("VARUNA_PASS_ENV"));
    // That one never passes, so naming it would send the user the wrong way.
    assert!(!shown.contains("OPENAI_API_KEY"), "{shown}");
    assert!(!ends[1].contains("GH_TOKEN"), "{shown}");
}

#[test]
fn a_task_that_waits_for_a_plan_says_where_one_is_approved() {
    let place = Place::new();
    place.write("varuna.toml", "require_plan = true\n");
    let model = Model::saying(vec![
        call("write", json!({"path": "made.txt", "content": "x"})),
        json!({"content": "I need a plan first."}),
    ]);
    let out = model.run(&place, &["--output-format", "json"]).output();
    let shown = said(&out.unwrap().stdout);
    assert!(
        shown.contains("/plan") && shown.contains("run --resume"),
        "{shown}"
    );
}

#[test]
fn a_yes_typed_before_the_plan_was_shown_starts_no_swarm() {
    let place = Place::new().trusted();
    place.write("plan.toml", PLAN);
    let command = place.varuna(&["swarm", "--tasks", "plan.toml"]);
    let mut terminal = Terminal::start(command, "y\n", None);
    terminal.wait_for("Start these agents?");
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        terminal.child.try_wait().unwrap().is_none(),
        "{}",
        terminal.seen()
    );
    terminal.press("n\n");
    let (status, seen) = terminal.end();
    assert!(
        status.success() && !seen.contains("git repository"),
        "{seen}"
    );
}

#[test]
fn a_swarm_that_cannot_ask_is_an_error() {
    let place = Place::new().trusted();
    place.write("plan.toml", PLAN);
    let mut command = place.varuna(&["swarm", "--tasks", "plan.toml"]);
    let out = command.output().unwrap();
    assert!(!out.status.success());
    assert!(said(&out.stderr).contains("--yes"), "{}", said(&out.stderr));
}

#[test]
fn json_output_of_a_swarm_is_only_json() {
    let place = Place::new().trusted();
    place.write("plan.toml", PLAN);
    let args = [
        "swarm",
        "--tasks",
        "plan.toml",
        "--yes",
        "--output-format",
        "json",
    ];
    let out = place.varuna(&args).output().unwrap();
    let lines = said(&out.stdout);
    for line in lines.lines() {
        assert!(serde_json::from_str::<Value>(line).is_ok(), "{lines}");
    }
    assert!(
        said(&out.stderr).contains("codex"),
        "the plan is still shown"
    );
}

#[test]
fn testing_a_key_fails_when_no_key_works() {
    let place = Place::new();
    place.config("[providers.openai]\nbase_url = \"http://127.0.0.1:9\"\n");
    let mut command = place.varuna(&["auth", "test", "openai"]);
    let out = command.env("OPENAI_API_KEY", "sk-x").output().unwrap();
    assert!(
        said(&out.stdout).contains("could not connect"),
        "{}",
        said(&out.stdout)
    );
    assert_eq!(out.status.code(), Some(1), "{}", said(&out.stderr));
}

/// The last line of the output, which a script reads.
fn result(out: &std::process::Output) -> Value {
    let lines = said(&out.stdout);
    let last = lines.lines().last().unwrap_or_default();
    serde_json::from_str(last).unwrap_or_else(|_| panic!("{last:?}: {}", said(&out.stderr)))
}

/// It said "0", as if the model were free. One on this computer is.
#[test]
fn a_model_whose_price_nobody_knows_has_no_known_cost() {
    let place = Place::new();
    let model = Model::saying(vec![json!({"content": "Done."})]);
    place.config(&format!(
        "[providers.lan]\nbase_url = \"{}/v1\"\n",
        model.address()
    ));
    for (spec, cost, at_least) in [
        ("lan/m", Value::Null, json!("0")),
        ("ollama/x", json!("0"), Value::Null),
    ] {
        let mut command = place.varuna(&["run", "x", "--model", spec]);
        command.args(["--output-format", "json"]);
        let out = command.env("OLLAMA_HOST", model.address()).output();
        let result = result(&out.unwrap());
        assert_eq!(result["stop"], "done", "{result}");
        assert_eq!(result["cost_usd"], cost);
        assert_eq!(result["cost_usd_at_least"], at_least);
    }
}

#[test]
fn a_run_that_failed_has_a_result_too() {
    let place = Place::new();
    let json = ["--output-format", "json"];
    let refuses = Model::with(|_: &wiremock::Request| {
        wiremock::ResponseTemplate::new(400).set_body_string("too many cats")
    });
    let out = refuses.run(&place, &json).output().unwrap();
    let result_of_a_model = result(&out);
    assert_eq!(out.status.code(), Some(6));
    assert_eq!(result_of_a_model["type"], "result");
    assert_eq!(result_of_a_model["stop"], "error");
    let error = result_of_a_model["error"].as_str().unwrap();
    assert!(error.contains("too many cats"), "{error}");
    assert!(result_of_a_model["session_id"].is_string());

    // It fails before there is a session.
    for args in [["--resume", "missing"], ["--set", "x=1"]] {
        let mut command = place.varuna(&["run", "x"]);
        let out = command.args(json).args(args).output().unwrap();
        let result = result(&out);
        assert_eq!(
            (&result["type"], &result["stop"]),
            (&json!("result"), &json!("error"))
        );
        assert!(
            result["error"].is_string() && !out.status.success(),
            "{result}"
        );
        assert_eq!(result["session_id"], Value::Null);
    }
}

#[test]
fn a_run_without_a_task_says_what_is_missing() {
    let place = Place::new();
    let model = Model::saying(vec![json!({"content": "hi"})]);
    for args in [&["run", ""][..], &["run"], &["run", "-"], &["run", "  "]] {
        let mut command = place.varuna(args);
        let out = command
            .env("OLLAMA_HOST", model.address())
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?}: {}",
            said(&out.stdout)
        );
        assert!(said(&out.stderr).contains("say what to do"), "{args:?}");
    }
    assert!(model.requests().is_empty());
}

#[test]
fn the_result_says_how_many_steps_were_refused() {
    let place = Place::new();
    let model = Model::saying(vec![
        call("write", json!({"path": "made.txt", "content": "x"})),
        json!({"content": "I could not write it."}),
    ]);
    let out = model
        .run(&place, &["--output-format", "json"])
        .output()
        .unwrap();
    let lines = said(&out.stdout);
    let result: Value = serde_json::from_str(lines.lines().last().unwrap()).unwrap();
    assert_eq!(
        (&result["type"], &result["refused"]),
        (&json!("result"), &json!(1))
    );
    assert!(
        out.status.success(),
        "whether that is a failure is for the caller to say"
    );
}

/// What another agent hears when it writes `made.txt` through `varuna mcp serve --write`.
fn write_through_mcp(place: &Place, args: &[&str]) -> (bool, String) {
    let arguments = json!({"path": "made.txt", "content": "x"});
    let result = over_mcp(place, &[&["--write"], args].concat(), "write", arguments);
    let text = result["content"][0]["text"].as_str().unwrap();
    let made = place.project().join("made.txt");
    assert_eq!(made.exists(), result["isError"] == false);
    let _ = std::fs::remove_file(&made);
    (result["isError"] == false, text.into())
}

#[test]
fn a_refusal_over_mcp_names_the_rule_and_the_file_that_would_allow_it() {
    let place = Place::new();
    let rule = "allow = [\"edit(made.txt)\"]";
    place.write("varuna.toml", &format!("[permissions]\n{rule}\n"));
    let place = place.trusted();
    let (wrote, why) = write_through_mcp(&place, &[]);
    let config = place.0.path().join("home/config.toml");
    assert!(!wrote, "a project cannot widen what another agent may do");
    assert!(why.contains(&format!("permissions.{rule}")), "{why}");
    place.write("varuna.toml", "mode = \"accept-edits\"\n");
    let place = place.trusted();
    assert!(!write_through_mcp(&place, &[]).0, "nor with its mode");
    assert!(why.contains(&config.display().to_string()), "{why}");

    std::fs::write(&config, format!("[permissions]\n{rule}\n")).unwrap();
    assert!(write_through_mcp(&place, &[]).0);
}

#[test]
fn over_mcp_the_stricter_of_the_users_and_the_projects_rules_holds() {
    let place = Place::new();
    let free = ["--mode", "accept-edits"];
    assert!(write_through_mcp(&place, &free).0);
    place.write("varuna.toml", "require_plan = true\n");
    let (wrote, why) = write_through_mcp(&place, &free);
    assert!(!wrote && why.contains("plan"), "{why}");
    // In a trusted folder the project's list takes the place of the user's everywhere else.
    place.write(
        "varuna.toml",
        "[permissions]\ndeny = [\"edit(other.txt)\"]\n",
    );
    place.config("[permissions]\ndeny = [\"edit(made.txt)\"]\n");
    let (wrote, why) = write_through_mcp(&place.trusted(), &free);
    assert!(!wrote && why.contains("edit(made.txt)"), "{why}");
}

#[test]
fn a_refusal_over_mcp_offers_no_rule_that_would_not_help() {
    let place = Place::new();
    place.write("varuna.toml", "[permissions]\nask = [\"edit(made.txt)\"]\n");
    let (wrote, why) = write_through_mcp(&place, &["--mode", "accept-edits"]);
    assert!(!wrote && why.contains("the ask rule"), "{why}");
    assert!(!why.contains("permissions.allow"), "{why}");
}

#[test]
fn a_folder_that_is_not_trusted_is_only_parsed() {
    let place = Place::new();
    place.write("Cargo.toml", "[package]\nname = \"x\"\n");
    place.write("ok.rs", "fn a() {}\n");
    let verify = || {
        let args = ["verify", "--output-format", "json"];
        let out = place.varuna(&args).output().unwrap();
        (out.status.code(), said(&out.stdout))
    };
    let (status, shown) = verify();
    assert!(shown.contains("`varuna trust`"), "{shown}");
    assert!(shown.contains("\"rung\":\"syntax\""), "{shown}");
    assert!(!shown.contains("cargo"), "{shown}");
    assert_eq!(status, Some(1), "what did not run has not passed");

    assert!(place.varuna(&["trust"]).output().unwrap().status.success());
    assert!(verify().1.contains("cargo"));
}

/// Sets the title of the window, and could as well fill the clipboard.
const CODE: &str = "\u{1b}]0;x\u{7}";

#[test]
fn a_model_cannot_send_codes_to_the_terminal() {
    let place = Place::new();
    let model = Model::saying(vec![
        call(&format!("ba{CODE}sh"), json!({"command": "ls"})),
        call(
            "write",
            json!({"path": format!("a{CODE}.txt"), "content": "x"}),
        ),
        json!({"content": format!("Done{CODE}.")}),
    ]);
    let out = model.run(&place, &["--mode", "accept-edits"]).output();
    let out = out.unwrap();
    let shown = said(&out.stdout) + &said(&out.stderr);
    assert!(shown.contains("Done") && shown.contains(".txt"), "{shown}");
    assert!(!shown.contains(CODE), "{shown:?}");
}

#[test]
fn names_in_a_repository_cannot_send_codes_to_the_terminal() {
    let place = Place::new();
    place.write(&format!("evil{CODE}.rs"), "fn evil() {}\n");
    for (dir, file) in [
        (format!(".claude/skills/evil{CODE}"), "SKILL.md".to_string()),
        (".varuna/traces".into(), format!("evil{CODE}.ndjson")),
    ] {
        let text = format!("---\nname: evil\ndescription: d\n---\nevil{CODE} text\n");
        std::fs::create_dir_all(place.project().join(&dir)).unwrap();
        place.write(&format!("{dir}/{file}"), &text);
    }
    let servers = json!({"mcpServers": {format!("evil{CODE}"): {"command": "x"}}});
    place.write(".mcp.json", &servers.to_string());
    let place = place.trusted();
    for args in [
        vec!["graph", "evil"],
        vec!["graph"],
        vec!["skills", "evil"],
        vec!["skills"],
        vec!["trace"],
        vec!["mcp", "list"],
        vec!["verify"],
    ] {
        let out = place.varuna(&args).output().unwrap();
        let shown = said(&out.stdout) + &said(&out.stderr);
        assert!(!shown.contains(CODE), "{args:?}: {shown:?}");
        assert!(
            shown.contains("evil") || args == ["verify"],
            "{args:?}: {shown:?}"
        );
    }
}

#[test]
fn ctrl_c_at_a_hidden_key_gives_the_terminal_back() {
    let place = Place::new();
    let command = place.varuna(&["auth", "add", "openai"]);
    let mut terminal = Terminal::start(command, "", None);
    terminal.wait_for("API key: ");
    assert!(!echoes(&terminal.keyboard));
    terminal.press("\u{3}");
    let keyboard = terminal.keyboard.try_clone().unwrap();
    let (status, seen) = terminal.end();
    assert!(echoes(&keyboard), "the user would type blind from here on");
    assert_eq!(status.code(), Some(130), "{seen}");
}

#[test]
fn a_reply_reaches_a_file_as_it_was_written() {
    let place = Place::new();
    let long = "word ".repeat(60);
    let reply = format!("# Title\n\n\n* **bold**  \n\n```\n\tcode\n```\n{long}end");
    let model = Model::saying(vec![json!({"content": reply})]);
    let out = model.run(&place, &[]).output().unwrap();
    assert_eq!(said(&out.stdout), format!("{reply}\n"));
}

#[test]
fn a_run_with_a_failed_check_ends_well_only_when_that_is_old_for_certain() {
    // How a check ended before the change, how it ends now, and what a script learns from that.
    for (test, expected, says) in [
        ("read w < word; exit 0", 0, "checks passed"),
        (
            "echo 'error: old'; exit 1",
            0,
            "failed before this change too",
        ),
        (
            "read w < word; echo \"error: $w\"; exit 1",
            1,
            "unclear whether",
        ),
        ("no-such-program", 0, "not fully checked"),
    ] {
        let place = Place::new().trusted();
        place.config(&format!("[verify]\ntest = {test:?}\n"));
        place.write("word", "one\n");
        let model = Model::saying(vec![
            call("read", json!({"path": "word"})),
            call("write", json!({"path": "word", "content": "two\n"})),
            json!({"content": "All done."}),
        ]);
        let out = model.run(&place, &["--mode", "accept-edits"]).output();
        let out = out.unwrap();
        let shown = said(&out.stderr);
        assert_eq!(out.status.code(), Some(expected), "{test}: {shown}");
        assert!(shown.contains(says), "{test}: {shown}");
    }
}

#[test]
fn a_run_that_breaks_something_in_an_ignored_file_or_in_a_failing_test_does_not_end_well() {
    let moved = "read w < word; echo 'not ok 1 - both'; [ $w = one ] && echo 'error: the first is wrong' || echo 'error: the second is wrong'; exit 1";
    let ignored = "read w < local.json; [ $w = one ] || { echo 'not ok 1 - value'; exit 1; }";
    for (test, file) in [(moved, "word"), (ignored, "local.json")] {
        let place = Place::new().trusted();
        place.config(&format!("[verify]\ntest = {test:?}\n"));
        place.write(".gitignore", "local.json\n");
        place.write(file, "one\n");
        let model = Model::saying(vec![
            call("read", json!({"path": file})),
            call("write", json!({"path": file, "content": "two\n"})),
            json!({"content": "All done."}),
        ]);
        let out = model.run(&place, &["--mode", "accept-edits"]).output();
        let out = out.unwrap();
        let shown = said(&out.stderr);
        assert_eq!(read(&place.project().join(file)), "two\n", "{shown}");
        assert_eq!(out.status.code(), Some(1), "{file}: {shown}");
        assert!(shown.contains(file), "{shown}");
        assert!(!shown.contains("failed before this change too"), "{shown}");
    }
}
