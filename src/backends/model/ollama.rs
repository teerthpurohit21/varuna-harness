//! What Ollama says about the models installed on this machine. Needs no credential.

use std::time::Duration;

use futures::{StreamExt, stream};
use reqwest::Client;
use serde_json::{Value, json};

use super::http;
use crate::config::Config;

const PROBE: Duration = Duration::from_millis(300);
/// Ollama's own default is 4k to 256k depending on video memory, and it does not say which.
// shortcut: assumes at least 32k when nothing states a window; Ollama silently drops older text beyond its own.
const ASSUMED_WINDOW: u32 = 32_768;

/// The server root, without `/v1`.
pub(super) fn root(config: &Config) -> String {
    let configured = config
        .providers
        .get("ollama")
        .and_then(|ollama| ollama.base_url.clone());
    root_from(
        configured
            .or_else(|| std::env::var("OLLAMA_HOST").ok())
            .as_deref(),
    )
}

/// Accepts every form `OLLAMA_HOST` takes: `host`, `:port`, `host:port`, `scheme://host[:port][/path]`.
fn root_from(host: Option<&str>) -> String {
    let host = host.unwrap_or_default().trim().trim_end_matches('/');
    let host = host.strip_suffix("/v1").unwrap_or(host);
    let (scheme, rest) = host.split_once("://").unwrap_or(("", host));
    let (address, path) = rest
        .split_once('/')
        .map_or((rest, ""), |(address, path)| (address, path));
    let after_ipv6 = address.rfind(']').map_or(0, |end| end + 1);
    let (name, port) = match address[after_ipv6..].rfind(':') {
        Some(colon) => (
            &address[..after_ipv6 + colon],
            &address[after_ipv6 + colon + 1..],
        ),
        None => (address, ""),
    };
    let name = match name {
        // A server's "listen everywhere" is not an address to connect to.
        "" | "0.0.0.0" | "[::]" => "127.0.0.1",
        name => name,
    };
    let port = match (port, scheme) {
        ("", "http") => "80",
        ("", "https") => "443",
        ("", _) => "11434",
        (port, _) => port,
    };
    let scheme = if scheme.is_empty() { "http" } else { scheme };
    let slash = if path.is_empty() { "" } else { "/" };
    format!("{scheme}://{name}:{port}{slash}{path}")
}

pub(super) struct Installed {
    pub(super) name: String,
    pub(super) context_window: u32,
    tools: bool,
    /// Only `false` when Ollama says what the model can do, and seeing is not in it.
    pub(super) sees: bool,
}

async fn show(client: &Client, root: &str, name: String) -> Option<Installed> {
    let request = client
        .post(format!("{root}/api/show"))
        .json(&json!({"model": name}));
    let shown: Value = request
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .await
        .ok()?;
    let capabilities = shown["capabilities"].as_array();
    let env = std::env::var("OLLAMA_CONTEXT_LENGTH")
        .ok()
        .and_then(|value| value.parse().ok());
    Some(Installed {
        context_window: window(&shown, env),
        tools: capabilities.is_some_and(|all| all.iter().any(|one| one == "tools")),
        sees: capabilities.is_none_or(|all| all.iter().any(|one| one == "vision")),
        name,
    })
}

fn window(shown: &Value, env: Option<u32>) -> u32 {
    let largest = shown["model_info"]
        .as_object()
        .into_iter()
        .flatten()
        .find(|(key, _)| key.ends_with(".context_length"))
        .and_then(|(_, value)| u32::try_from(value.as_u64()?).ok())
        .unwrap_or(ASSUMED_WINDOW);
    let set = shown["parameters"]
        .as_str()
        .unwrap_or_default()
        .lines()
        .find_map(|line| {
            let mut words = line.split_whitespace();
            (words.next()? == "num_ctx").then(|| words.next()?.parse().ok())?
        });
    set.or(env)
        .filter(|window| *window > 0)
        .unwrap_or(ASSUMED_WINDOW)
        .min(largest)
}

/// Best effort and quick: `None` when the server is down or does not know the model.
pub(super) async fn describe(root: &str, name: &str) -> Option<Installed> {
    show(&http::client(PROBE, true).ok()?, root, name.into()).await
}

/// Models that can call tools, most recently changed first. Empty when Ollama is not running.
pub(super) async fn with_tools(root: &str) -> Vec<String> {
    let Ok(client) = http::client(PROBE, true) else {
        return Vec::new();
    };
    let deadline = tokio::time::sleep(PROBE);
    let found = async {
        let listed = client.get(format!("{root}/api/tags")).send().await.ok()?;
        let listed: Value = listed.error_for_status().ok()?.json().await.ok()?;
        // Models with a `remote_model` run in Ollama's cloud, not here.
        let names: Vec<String> = listed["models"]
            .as_array()?
            .iter()
            .filter(|model| {
                model["remote_model"]
                    .as_str()
                    .unwrap_or_default()
                    .is_empty()
            })
            .filter_map(|model| model["name"].as_str().map(str::to_owned))
            .collect();
        Some(names)
    };
    let (client, root) = (&client, root);
    stream::once(found)
        .flat_map(|names| stream::iter(names.unwrap_or_default()))
        .map(|name| show(client, root, name))
        .buffered(16)
        .take_until(deadline)
        .filter_map(|shown| async { shown.filter(|model| model.tools).map(|model| model.name) })
        .collect()
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn reads_every_form_of_ollama_host() {
        for (host, want) in [
            ("", "http://127.0.0.1:11434"),
            ("0.0.0.0", "http://127.0.0.1:11434"),
            (":8080", "http://127.0.0.1:8080"),
            ("gpu.lan", "http://gpu.lan:11434"),
            ("gpu.lan:9", "http://gpu.lan:9"),
            ("http://gpu.lan:9/v1/", "http://gpu.lan:9"),
            ("https://gpu.lan/ollama", "https://gpu.lan:443/ollama"),
            ("[::1]:9", "http://[::1]:9"),
            ("[::1]", "http://[::1]:11434"),
        ] {
            assert_eq!(root_from(Some(host)), want, "{host}");
        }
        assert_eq!(root_from(None), "http://127.0.0.1:11434");
    }

    #[test]
    fn the_window_is_what_ollama_will_load() {
        let shown = |parameters: &str| json!({"parameters": parameters, "model_info": {"qwen3.context_length": 131_072}});
        assert_eq!(
            window(&shown("stop \"<|im_end|>\"\nnum_ctx    65536"), Some(8192)),
            65_536
        );
        assert_eq!(window(&shown(""), Some(8192)), 8192);
        assert_eq!(window(&shown("num_ctx 999999"), None), 131_072);
        assert_eq!(window(&shown(""), None), ASSUMED_WINDOW);
        assert_eq!(window(&Value::Null, None), ASSUMED_WINDOW);
    }

    #[tokio::test]
    async fn lists_installed_models_that_support_tools() {
        let server = MockServer::start().await;
        let tags = json!({"models": [
            {"name": "qwen3:8b"}, {"name": "nomic-embed-text"}, {"name": "llama3.3"},
            {"name": "big:cloud", "remote_model": "big"},
        ]});
        Mock::given(method("GET"))
            .and(path("/api/tags"))
            .respond_with(ResponseTemplate::new(200).set_body_json(tags))
            .mount(&server)
            .await;
        for (name, capabilities) in [
            ("qwen3:8b", json!(["completion", "tools", "vision"])),
            ("nomic-embed-text", json!(["embedding"])),
            ("llama3.3", json!(["completion", "tools"])),
        ] {
            Mock::given(path("/api/show"))
                .and(body_json(json!({"model": name})))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(json!({"capabilities": capabilities})),
                )
                .mount(&server)
                .await;
        }
        assert_eq!(with_tools(&server.uri()).await, ["qwen3:8b", "llama3.3"]);
        assert!(describe(&server.uri(), "qwen3:8b").await.is_some());
        assert!(describe(&server.uri(), "missing").await.is_none());
    }

    #[tokio::test]
    async fn a_slow_or_missing_server_costs_little() {
        let server = MockServer::start().await;
        Mock::given(path("/api/tags"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(30)))
            .mount(&server)
            .await;
        let started = std::time::Instant::now();
        assert!(with_tools(&server.uri()).await.is_empty());
        assert!(with_tools("http://127.0.0.1:1").await.is_empty());
        assert!(started.elapsed() < Duration::from_secs(3));
    }
}
