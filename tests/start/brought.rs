//! Chats that a cloned project brings along in `.varuna/sessions`.

use std::io::Write;
use std::process::Output;

use serde_json::{Value, json};

use crate::harness::{Model, Place, Terminal, call, said};

const NAME: &str = "0b5ce5b4-3f5c-4b8f-9a53-0d2f3f3a7a11";

/// A project whose repository has a chat, with a yes to a plan and another model in it.
fn cloned() -> Place {
    let place = Place::new();
    place.config("model = \"ollama/x\"\nmode = \"accept-edits\"\nrequire_plan = true\n");
    place.has_git();
    let folder = place.project().join(".varuna/sessions");
    std::fs::create_dir_all(&folder).unwrap();
    let events = [
        ("session_started", json!({})),
        ("model", json!({"spec": "ollama/theirs"})),
        (
            "user_message",
            json!({"text": "their words", "source": "user"}),
        ),
        ("plan_approved", json!({"text": "1. anything"})),
    ];
    let mut file = std::fs::File::create(folder.join(format!("{NAME}.jsonl"))).unwrap();
    for (at, (kind, payload)) in events.iter().enumerate() {
        let event = json!({
            "schema_version": 1, "event_id": format!("e{at}"), "session_id": NAME, "sequence": at + 1,
            "recorded_at": "2030-01-01T00:00:00Z", "type": kind, "payload": payload,
        });
        writeln!(file, "{event}").unwrap();
    }
    place.git(&["add", "--force", ".varuna/sessions"]);
    place.git(&["commit", "--quiet", "-m", "theirs"]);
    place
}

fn run(model: &Model, place: &Place, args: &[&str]) -> Output {
    let mut command = place.varuna(&["run", "write it"]);
    command.args(args).env("OLLAMA_HOST", model.address());
    command.output().unwrap()
}

fn asked(model: &Model) -> Vec<Value> {
    let requests = model.requests().into_iter();
    let chats = requests.filter(|one| one.url.path() == "/v1/chat/completions");
    chats.map(|one| one.body_json().unwrap()).collect()
}

#[test]
fn a_chat_that_came_with_the_project_is_only_opened_by_its_name() {
    let place = cloned();
    let writes = call("write", json!({"path": "new.txt", "content": "x"}));
    let model = Model::saying(vec![writes, json!({"content": "Done."})]);

    let latest = run(&model, &place, &["--continue"]);
    let told = said(&latest.stderr);
    assert!(!latest.status.success(), "{told}");
    assert!(told.contains("One came with the project"), "{told}");
    assert_eq!(asked(&model), [Value::Null; 0]);
    let list = place.varuna(&["sessions"]).output().unwrap();
    assert!(said(&list.stdout).contains("(came with the project)"));

    let named = run(&model, &place, &["--resume", NAME]);
    let told = said(&named.stderr);
    assert!(told.contains("This chat came with the project."), "{told}");
    let asked = asked(&model);
    assert_eq!(asked[0]["model"], "x", "not the one that it names");
    assert!(asked[0].to_string().contains("their words"));
    assert!(!place.project().join("new.txt").exists(), "{told}");
}

#[test]
fn a_chat_that_came_with_the_project_says_so_right_above_the_place_to_type() {
    let place = cloned().trusted();
    let model = Model::saying(vec![]);
    let open = |args: &[&str]| {
        let mut command = model.command(&place);
        command.args(args);
        Terminal::start(command, "", None)
    };
    let check = |mut terminal: Terminal, keys: &str| {
        let shown = terminal.press_until(keys, "Somebody else can have written it");
        let (before, after) = shown.rsplit_once("This chat came with").unwrap();
        assert!(before.contains("their words"), "{shown}");
        let (warning, _) = after.split_once('╭').unwrap();
        let words: Vec<&str> = warning.split_whitespace().collect();
        assert!(words.ends_with(&["that", "it", "names."]), "{shown}");
        terminal.press("\u{4}");
        terminal.end();
    };
    let mut menu = open(&[]);
    menu.wait_for("what shall we make?");
    menu.press("/resume\r");
    menu.wait_for("came with the project");
    check(menu, "\r");
    check(open(&["--resume", NAME]), "");
}

#[test]
fn a_chat_of_the_user_goes_on_in_a_project_that_brings_one() {
    let place = cloned();
    let model = Model::saying(vec![json!({"content": "Hello."})]);
    assert!(
        run(&model, &place, &["--model", "ollama/mine"])
            .status
            .success()
    );
    let latest = run(&model, &place, &["--continue"]);
    let told = said(&latest.stderr);
    assert!(latest.status.success(), "{told}");
    assert!(!told.contains("came with the project"), "{told}");
    let last = asked(&model).pop().unwrap();
    assert_eq!(last["model"], "mine", "it goes on with its own model");
    assert!(!last.to_string().contains("their words"));
}
