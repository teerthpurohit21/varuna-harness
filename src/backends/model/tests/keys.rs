//! Which credential goes where, and in what form.

use super::*;

/// Asks every provider once in each wire format that its models use.
#[tokio::test]
#[ignore = "run by the test below, in a process whose environment is full of wrong keys"]
async fn ask_every_provider() {
    assert_eq!(std::env::var("XAI_API_KEY").unwrap(), "sentinel");
    let mut asked = 0;
    for provider in providers::ALL {
        let mut formats: Vec<(&str, &str)> = vec![(provider.api, provider.default)];
        for id in catalog::ids(provider.id) {
            let api = catalog::find(provider.id, id).unwrap().api.as_deref();
            if let Some(api) = api.filter(|api| formats.iter().all(|(known, _)| known != api)) {
                formats.push((api, id));
            }
        }
        for (api, id) in formats {
            let server = serve(sse(&[])).await;
            let spec = format!("{}/{id}", provider.id);
            let settings = ProviderConfig::default();
            let chosen = vec![key("chosen-key")];
            let mut adapter = adapter(&spec, &settings, chosen, None, "").unwrap();
            assert_eq!(
                (adapter.target.api, &*adapter.endpoint.base),
                (api, provider.base)
            );
            adapter.endpoint.base = format!("{}/base", server.uri());
            let _ = adapter.stream(with_tools()).await;

            let sent = server.received_requests().await.unwrap();
            assert_eq!(sent.len(), 1, "{spec}");
            assert!(sent[0].url.path().starts_with("/base/"), "{spec}");
            let body: serde_json::Value = sent[0].body_json().unwrap();
            assert!(
                sent[0].url.path().contains(id) || body["model"] == id,
                "{spec}"
            );
            let values = sent[0]
                .headers
                .values()
                .map(|value| value.to_str().unwrap());
            let (mut keys, mut wrong) = (0, 0);
            for value in values.chain([sent[0].url.as_str(), &body.to_string()]) {
                keys += value.matches("chosen-key").count();
                wrong += value.to_lowercase().matches("sentinel").count();
                // Not in opencode's name either.
                wrong += value.to_lowercase().matches("opencode").count();
            }
            assert_eq!((keys, wrong), (1, 0), "{spec}: {:?}", sent[0].headers);
            asked += 1;
        }
    }
    println!("asked {asked} times");
}

#[test]
fn every_provider_gets_the_chosen_key_whatever_is_in_the_environment() {
    let table = crate::auth::providers::PROVIDERS;
    let names = table
        .iter()
        .flat_map(|provider| provider.env)
        .chain(&crate::auth::providers::NOT_READ);
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "backends::model::tests::keys::ask_every_provider",
        ])
        .args(["--ignored", "--nocapture"])
        .envs(names.map(|name| (name, "sentinel")))
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let output = String::from_utf8_lossy(&child.stdout);
    let errors = String::from_utf8_lossy(&child.stderr);
    assert!(
        child.status.success() && output.contains("asked "),
        "{output}{errors}"
    );
}

#[test]
fn the_table_of_keys_and_the_table_of_addresses_name_the_same_providers() {
    let table = crate::auth::providers::PROVIDERS;
    let named: Vec<_> = table.iter().map(|provider| provider.id).collect();
    assert_eq!(named, providers().collect::<Vec<_>>());
    for provider in table {
        assert!(!provider.env.is_empty(), "{}", provider.id);
        let base = address(provider.id, None).unwrap();
        assert!(
            base.starts_with("https://") && !base.ends_with('/'),
            "{base}"
        );
    }
}

#[tokio::test]
async fn nothing_is_sent_to_another_address() {
    let (ours, other) = (serve(sse(&[])).await, serve(sse(&[])).await);
    let adapter = at("openai/gpt-6-sol", &ours.uri(), &["k"], STALL);
    // Longer than our address, but not below it.
    for elsewhere in [other.uri(), format!("{}0", ours.uri())] {
        let answer = Answer::new("openai", "gpt-6-sol", "chat-completions", &hello());
        let ask = |_: &str, login| adapter.target.request(&elsewhere, &hello(), 1, login);
        let error = adapter.endpoint.stream(ask, 1, answer).await.err().unwrap();
        assert_eq!(failure(Err(error)).0, BackendErrorKind::InvalidRequest);
    }
    assert!(other.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn only_a_plan_gets_its_requests_compressed() {
    let long = Request {
        messages: vec![Message::User {
            text: "fn main() { println!(\"नमस्ते\"); }\n".repeat(80_000),
        }],
        ..with_tools()
    };
    let session =
        |sent: &wiremock::Request| sent.headers["session-id"].to_str().unwrap().to_owned();
    let server = serve(plan_answer()).await;
    let plan = openai("openai/gpt-6-sol", &server, vec![login("access", 3600)]);
    for request in [long.clone(), hello()] {
        drop(plan.stream(request).await.unwrap());
    }
    let other = openai("openai/gpt-6-sol", &server, vec![login("access", 3600)]);
    drop(other.stream(hello()).await.unwrap());
    let sent = server.received_requests().await.unwrap();
    // The endpoint refuses more than about a mebibyte.
    let whole = unpacked(&sent[0]);
    assert!(whole.to_string().len() > 3 << 20 && sent[0].body.len() < 1 << 20);
    assert_eq!(unpacked(&sent[1])["input"][0]["content"][0]["text"], "hi");
    // One name for one conversation.
    assert_eq!(session(&sent[0]), session(&sent[1]));
    assert_ne!(session(&sent[0]), session(&sent[2]));
    for name in ["thread-id", "x-client-request-id"] {
        assert_eq!(sent[0].headers[name], sent[0].headers["session-id"]);
    }

    // The same request with a key, to OpenAI and to another address.
    let server = serve(plan_answer()).await;
    for adapter in [
        openai("openai/gpt-6-sol", &server, vec![key("k")]),
        at("openai/gpt-6-sol", &server.uri(), &["k"], STALL),
    ] {
        let _ = adapter.stream(hello()).await;
    }
    for sent in server.received_requests().await.unwrap() {
        assert!(!sent.headers.contains_key("content-encoding"));
        assert!(!sent.headers.contains_key("session-id"));
        assert!(sent.body_json::<serde_json::Value>().is_ok());
    }
}
