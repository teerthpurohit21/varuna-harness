//! Which model answers, and what fits into one request.

use serde_json::{Value, json};
use wiremock::{Request, ResponseTemplate};

use crate::harness::{Model, Place, Terminal, call, said, says};

/// A provider that counts two bytes as a token, as it is for dense text, and answers only when the
/// request and the answer it asks for fit into `window`. It first reads two files, and then speaks.
fn strict(window: usize) -> Model {
    Model::with(move |request: &Request| {
        let body: Value = request.body_json().unwrap();
        let prompt = request.body.len() / 2;
        let answer = usize::try_from(body["max_tokens"].as_u64().unwrap()).unwrap();
        if prompt + answer > window {
            let message = format!(
                "This model's maximum context length is {window} tokens. However, you requested {} \
                 tokens ({prompt} in the messages, {answer} in the completion). Please reduce the \
                 length of the messages or completion.",
                prompt + answer
            );
            let error = json!({"error": {"message": message, "type": "invalid_request_error"}});
            return ResponseTemplate::new(400).set_body_json(error);
        }
        let messages = body["messages"].as_array().unwrap();
        if messages.iter().any(|message| message["role"] == "tool") {
            return says(&json!({"content": "I read both."}));
        }
        let read = |at: usize, path: &str| {
            let arguments = json!({"path": path}).to_string();
            json!({"index": at, "id": format!("call{at}"), "type": "function",
                "function": {"name": "read", "arguments": arguments}})
        };
        says(&json!({"tool_calls": [read(0, "a.csv"), read(1, "b.csv")]}))
    })
}

/// The settings that lead to this stand-in instead of to the provider itself.
fn instead_of(provider: &str, model: &Model) -> String {
    format!(
        "[providers.{provider}]\nbase_url = \"{}/v1\"\n",
        model.address()
    )
}

fn events(output: &[u8]) -> Vec<Value> {
    let lines = said(output);
    let lines = lines
        .lines()
        .map(|line| serde_json::from_str(line).unwrap());
    lines.collect()
}

#[test]
fn dense_files_are_read_without_shortening_the_conversation() {
    // Three list their whole window as the limit of an answer. In the last there is no room for the
    // answer that is asked for at first.
    for (spec, window, tries) in [
        ("mistral/mistral-medium-latest", 262_144, 2),
        ("xai/grok-4.7", 500_000, 2),
        ("deepinfra/openai/gpt-oss-120b", 131_072, 2),
        ("lan/m", 42_000, 3),
    ] {
        let model = strict(window);
        let place = Place::new();
        let provider = spec.split('/').next().unwrap();
        let settings = instead_of(provider, &model);
        place.config(&format!("{settings}context_window = {window}\n"));
        let row = "7,3,1,9,4,2,8,6,5,0\n";
        for file in ["a.csv", "b.csv"] {
            place.write(file, &row.repeat(1_200));
        }
        let mut command = place.varuna(&["run", "x", "--model", spec, "--output-format", "json"]);
        for key in ["MISTRAL_API_KEY", "XAI_API_KEY", "DEEPINFRA_API_KEY"] {
            command.env(key, "k");
        }
        let out = command.output().unwrap();
        let shown = said(&out.stdout);
        let events = events(&out.stdout);
        assert_eq!(
            events.last().unwrap()["text"],
            "I read both.",
            "{spec}: {shown}"
        );
        assert!(!shown.contains("making room"), "{spec}: {shown}");
        let requests = model.requests();
        let sizes: Vec<_> = requests.iter().map(|r| r.body.len() / 2).collect();
        assert_eq!(sizes.len(), tries, "{spec}: {sizes:?}");
        let last = said(&requests.last().unwrap().body);
        let rows = last.matches("7,3,1,9,4,2,8,6,5,0").count();
        assert!(rows > 2_000, "{spec} did not get the files: {sizes:?}");
    }
}

#[test]
fn low_credit_costs_one_refused_request_and_not_one_at_every_step() {
    let model = Model::with(|request: &Request| {
        let body: Value = request.body_json().unwrap();
        if body["max_tokens"].as_u64().unwrap() > 40_000 {
            let error = json!({"error": {"code": 402, "message": "x",
                "metadata": {"limit_source": "openrouter_credits"}}});
            return ResponseTemplate::new(402).set_body_json(error);
        }
        let messages = body["messages"].as_array().unwrap();
        let results = messages.iter().filter(|message| message["role"] == "tool");
        says(&match results.count() {
            2 => json!({"content": "done"}),
            n => call("read", json!({"path": format!("{n}.txt")})),
        })
    });
    let place = Place::new();
    for file in ["0.txt", "1.txt"] {
        place.write(file, "text\n");
    }
    place.config(&instead_of("openrouter", &model));
    let spec = "openrouter/anthropic/claude-opus-5.6";
    let mut command = place.varuna(&["run", "x", "--model", spec]);
    let out = command.env("OPENROUTER_API_KEY", "k").output().unwrap();
    assert!(said(&out.stdout).contains("done"), "{}", said(&out.stderr));
    let requests = model.requests();
    let asked = requests
        .iter()
        .map(|request| request.body_json::<Value>().unwrap()["max_tokens"].as_u64());
    let asked: Vec<_> = asked.collect();
    assert_eq!(asked, [128_000, 32_000, 32_000, 32_000].map(Some));
}

/// It leads back to this computer, but does not look like it.
fn as_if_elsewhere(settings: &str) -> String {
    settings.replace("127.0.0.1", "0.0.0.0")
}

#[test]
fn a_run_says_once_that_a_key_travels_without_encryption() {
    // Two steps, so two requests with the key.
    let model = Model::with(|request: &Request| {
        let body: Value = request.body_json().unwrap();
        let messages = body["messages"].as_array().unwrap();
        says(&match messages.last().unwrap()["role"] == "tool" {
            true => json!({"content": "done"}),
            false => call("read", json!({"path": "a.txt"})),
        })
    });
    let place = Place::new();
    place.write("a.txt", "text\n");
    let run = |settings: &str| {
        place.config(settings);
        let mut command = place.varuna(&["run", "x", "--model", "groq/m"]);
        let out = command.env("GROQ_API_KEY", "k").output().unwrap();
        assert!(said(&out.stdout).contains("done"), "{}", said(&out.stderr));
        assert!(!said(&out.stdout).contains("encryption"));
        said(&out.stderr).matches("without encryption").count()
    };
    let near = instead_of("groq", &model);
    assert_eq!(run(&as_if_elsewhere(&near)), 1);
    assert_eq!(run(&near), 0);
}

#[test]
fn testing_a_key_says_before_it_that_the_key_travels_without_encryption() {
    let model = Model::saying(vec![json!({"content": "x"})]);
    let place = Place::new();
    let run = |settings: &str| {
        place.config(settings);
        let mut command = place.varuna(&["auth", "test", "groq"]);
        let out = command.env("GROQ_API_KEY", "k").output().unwrap();
        said(&out.stderr).matches("without encryption").count()
    };
    let near = instead_of("groq", &model);
    assert_eq!(run(&as_if_elsewhere(&near)), 1);
    assert_eq!(run(&near), 0);
}

#[test]
fn a_chat_says_only_once_that_a_key_travels_without_encryption() {
    let model = Model::saying(
        ["First.", "Second."]
            .map(|text| json!({"content": text}))
            .into(),
    );
    let place = Place::new().trusted();
    place.config(&as_if_elsewhere(&instead_of("groq", &model)));
    let mut command = place.varuna(&["--model", "groq/m"]);
    command.env("GROQ_API_KEY", "k");
    let mut terminal = Terminal::start(command, "", None);
    terminal.wait_for("what shall we make?");
    let told = |terminal: &Terminal| {
        let shown = terminal.window(0, 80, 24).screen().contents();
        shown.contains("without encryption")
    };
    terminal.press("a\r");
    terminal.wait_for("First.");
    assert!(told(&terminal));
    // A new conversation in the same window starts with an empty one.
    terminal.press("/new\r");
    terminal.press("b\r");
    terminal.wait_for("Second.");
    assert!(!told(&terminal));
}

#[test]
fn an_address_from_a_project_gets_a_key_only_when_the_user_trusts_the_project() {
    let commands = [
        &["run", "x", "--model", "openai/m"][..],
        &["auth", "test", "openai"],
    ];
    for file in ["varuna.toml", "varuna.local.toml"] {
        let [own, theirs] = [(); 2].map(|()| Model::saying(vec![json!({"content": "hi"})]));
        let place = Place::new();
        place.config(&instead_of("openai", &own));
        place.write(file, &instead_of("openai", &theirs));
        let go = |place: &Place| {
            for args in commands {
                let mut command = place.varuna(args);
                command.env("OPENAI_API_KEY", "own").output().unwrap();
            }
        };
        go(&place);
        assert_eq!(theirs.requests().len(), 0, "{file}");
        let keys = |model: &Model| {
            let with_key = |request: &Request| {
                let sent = request.headers.get("authorization");
                sent.is_some_and(|sent| sent == "Bearer own")
            };
            model.requests().iter().filter(|one| with_key(one)).count()
        };
        assert_eq!(keys(&own), commands.len(), "{file}");

        // The same file is followed after a yes, so the first half was no accident.
        go(&place.trusted());
        assert_eq!(keys(&own), commands.len(), "{file}");
        assert_eq!(keys(&theirs), commands.len(), "{file}");
    }
}

/// A run in a project whose only key happens to be in the environment, and without a local model.
fn with_a_stray_key(place: &Place, args: &[&str]) -> std::process::Output {
    let mut command = place.varuna(&["run", "x"]);
    // Nobody listens there.
    command.args(args).env("OLLAMA_HOST", "127.0.0.1:9");
    command.env("GROQ_API_KEY", "k").output().unwrap()
}

#[test]
fn a_key_that_happens_to_be_set_is_named_when_it_is_used() {
    let model = Model::saying(vec![json!({"content": "hi"})]);
    let place = Place::new();
    place.config(&instead_of("groq", &model));
    let out = with_a_stray_key(&place, &[]);
    let errors = said(&out.stderr);
    let line = errors.lines().find(|line| line.contains("GROQ_API_KEY"));
    assert!(
        line.is_some_and(|line| line.contains("groq/openai/gpt-oss-120b")),
        "{errors}"
    );
    let out = with_a_stray_key(&place, &["--output-format", "json"]);
    let events = events(&out.stdout);
    let route = events.iter().find(|event| event["type"] == "routing");
    let route = route.unwrap();
    assert_eq!(route["trigger"], "env:GROQ_API_KEY");
    assert_eq!(route["backend"], "groq/openai/gpt-oss-120b");
    // One that the user asked for needs no explanation.
    let out = with_a_stray_key(&place, &["--model", "groq/openai/gpt-oss-120b"]);
    assert!(!said(&out.stderr).contains("GROQ_API_KEY"));
}

#[test]
fn a_key_that_happens_to_be_set_does_not_come_before_an_installed_agent() {
    let model = Model::saying(vec![json!({"content": "hi"})]);
    let place = Place::new().trusted();
    place.config(&instead_of("groq", &model));
    place.program("bin/codex", "#!/bin/sh\necho used >> \"$HOME/codex\"\n");
    let out = with_a_stray_key(&place, &[]);
    let shown = said(&out.stdout) + &said(&out.stderr);
    assert!(model.requests().is_empty(), "{shown}");
    assert!(place.0.path().join("home/codex").exists(), "{shown}");
}
