//! Step-level model adapters, over opencode's library `opencode-ai`.
//!
//! The library knows the wire formats: `ask` puts our request into its words, `answer` puts its events
//! into ours. Between it and the network stand `http`, which holds the credentials, and `wire`, which
//! sees each event first. No type of the library leaves this folder.

use std::sync::Arc;

use async_trait::async_trait;
use reqwest::header::{AUTHORIZATION, HeaderName};

use super::effort;
use crate::auth::{Candidate, Candidates, CredentialSummary};
use crate::config::{Config, ProviderConfig};
use crate::protocol::{Capabilities, EventStream, ModelBackend, Request, Takes, Usage};
use crate::{Error, Result};

mod answer;
mod ask;
mod catalog;
pub(crate) mod failure;
mod http;
mod normalize;
mod ollama;
mod phrases;
mod printed;
mod providers;
mod sse;
mod wire;

use answer::Answer;
use ask::Target;
use catalog::OLLAMA;
pub(crate) use http::exposed;

/// What chose the first model before Varuna knew more providers, and still does. Any other variable
/// may be set for another program, so it starts a provider only when nothing else can run.
const STARTS: [&str; 5] = [
    "env:ANTHROPIC_API_KEY",
    "env:OPENAI_API_KEY",
    "env:GEMINI_API_KEY",
    "env:DEEPSEEK_API_KEY",
    "env:OPENROUTER_API_KEY",
];

pub async fn build(spec: &str, config: &Config) -> Result<Arc<dyn ModelBackend>> {
    let (provider, model) = split(effort::split(spec).0)?;
    let settings = config.providers.get(provider).cloned().unwrap_or_default();
    if !knows(provider, config) {
        let known: Vec<&str> = providers().collect();
        return Err(Error::Config(format!(
            "unknown provider '{provider}'. Use {} or {OLLAMA}, or set `base_url` under \
             [providers.{provider}] in varuna.toml",
            known.join(", ")
        )));
    }
    let root = ollama::root(config);
    if provider == OLLAMA {
        let installed = ollama::describe(&root, model).await;
        return Ok(Arc::new(adapter(
            spec,
            &settings,
            Vec::new(),
            installed,
            &root,
        )?));
    }
    let credentials = match crate::auth::candidates(provider, settings.credential.as_deref()).await
    {
        Ok(found) => found,
        // A self-hosted server often needs no key. If this one does, it will say so.
        Err(Error::Credential(_))
            if settings.base_url.is_some() && settings.credential.is_none() =>
        {
            Candidates::default()
        }
        Err(error) => return Err(error),
    };
    let mut adapter = adapter(spec, &settings, credentials.usable, None, &root)?;
    if adapter.target.direct {
        adapter.endpoint.lost_login = credentials.lost_login.into();
    }
    Ok(Arc::new(adapter))
}

/// Built in, or given an address in the config.
pub fn knows(provider: &str, config: &Config) -> bool {
    let configured = config.providers.get(provider);
    provider == OLLAMA
        || providers::find(provider).is_some()
        || configured.is_some_and(|p| p.base_url.is_some())
}

/// The built-in providers that take an API key.
pub fn providers() -> impl Iterator<Item = &'static str> {
    providers::ALL.iter().map(|provider| provider.id)
}

/// Where a provider takes its requests, and so its key: at the `base_url` from the user's own config,
/// or else at its maker's address.
pub fn address(provider: &str, configured: Option<&str>) -> Option<String> {
    Some(match configured {
        // Anthropic's own tools take this address without the version, and others with it.
        Some(base) if provider == "anthropic" => {
            let base = base.trim_end_matches('/');
            format!("{}/v1", base.strip_suffix("/v1").unwrap_or(base))
        }
        Some(base) => base.into(),
        None => providers::find(provider)?.base.into(),
    })
}

/// The header that carries a key. A login always goes into `authorization`.
pub fn key_header(provider: &str, configured: Option<&str>) -> HeaderName {
    match provider {
        "anthropic" => HeaderName::from_static("x-api-key"),
        // Behind another address it is asked in OpenAI's format.
        "gemini" if configured.is_none() => HeaderName::from_static("x-goog-api-key"),
        _ => AUTHORIZATION,
    }
}

/// How hard a listed model can be told to think, weakest first. `None` when nothing is known.
pub fn efforts(provider: &str, model: &str) -> Option<Vec<String>> {
    Some(catalog::efforts(provider, model)?.to_vec())
}

/// Models of a provider that Varuna knows the price and limits of, or that Ollama has installed.
pub async fn offered(provider: &str, config: &Config) -> Vec<String> {
    if provider == OLLAMA {
        return ollama::with_tools(&ollama::root(config)).await;
    }
    catalog::ids(provider).map(Into::into).collect()
}

/// `provider/model` specs that can run right now, best default first. Never fails; empty when none.
pub async fn usable(config: &Config) -> Vec<String> {
    let (chosen, stray) = ranked(config).await;
    let stray = stray.into_iter().map(|(spec, _)| spec);
    chosen.into_iter().chain(stray).collect()
}

/// The best default, unless all that speaks for it is a variable outside [`STARTS`].
pub async fn preferred(config: &Config) -> Option<String> {
    ranked(config).await.0.into_iter().next()
}

/// The best default that only such a variable speaks for, and the name of the variable.
pub async fn stray(config: &Config) -> Option<(String, String)> {
    ranked(config).await.1.into_iter().next()
}

async fn ranked(config: &Config) -> (Vec<String>, Vec<(String, String)>) {
    let saved = crate::auth::list().unwrap_or_default();
    rank(&saved, ollama::with_tools(&ollama::root(config)).await)
}

/// Models that the user has set up, and those that can run only through a variable outside [`STARTS`].
fn rank(saved: &[CredentialSummary], local: Vec<String>) -> (Vec<String>, Vec<(String, String)>) {
    let by_chance = |held: &&CredentialSummary| {
        held.source.starts_with("env:") && !STARTS.contains(&held.source.as_str())
    };
    let (mut chosen, mut stray) = (Vec::new(), Vec::new());
    for provider in providers::ALL {
        let of_it = saved.iter().filter(|held| held.provider == provider.id);
        let held: Vec<_> = of_it.collect();
        let spec = format!("{}/{}", provider.id, provider.default);
        match held.first() {
            None => {}
            Some(first) if held.iter().all(by_chance) => {
                stray.push((spec, first.source.trim_start_matches("env:").into()));
            }
            Some(_) => chosen.push(spec),
        }
    }
    chosen.extend(local.into_iter().map(|model| format!("{OLLAMA}/{model}")));
    (chosen, stray)
}

pub fn price_usd(provider: &str, model: &str, usage: &Usage) -> Option<String> {
    catalog::price_at(provider, model, usage, chrono::Utc::now())
}

/// At the first slash only: OpenRouter's model names contain one.
fn split(spec: &str) -> Result<(&str, &str)> {
    spec.split_once('/').filter(|(provider, model)| !provider.is_empty() && !model.is_empty()).ok_or_else(
        || {
            Error::Config(format!(
                "model '{spec}' must be written provider/model, for example anthropic/claude-opus-5-6"
            ))
        },
    )
}

struct Adapter {
    target: Target,
    family: String,
    capabilities: Capabilities,
    takes: Takes,
    endpoint: http::Endpoint,
    /// A ChatGPT login is among the credentials.
    plan: bool,
}

fn adapter(
    spec: &str,
    settings: &ProviderConfig,
    credentials: Vec<Candidate>,
    installed: Option<ollama::Installed>,
    ollama_root: &str,
) -> Result<Adapter> {
    let (spec, effort) = effort::split(spec);
    let (provider, model) = split(spec)?;
    let configured = settings.base_url.as_deref();
    let direct = configured.is_none();
    let base = if provider == OLLAMA {
        format!("{ollama_root}/v1")
    } else {
        address(provider, configured)
            .ok_or_else(|| Error::Config(format!("provider '{provider}' has no base_url")))?
    };
    // A login is for its own provider only, never for a proxy.
    let credentials: Vec<_> = credentials
        .into_iter()
        .filter(|credential| direct || !credential.summary.is_login())
        .collect();
    let key_header = key_header(provider, configured);
    Ok(Adapter {
        capabilities: capabilities(provider, model, settings, installed.as_ref()),
        takes: takes(provider, model, installed.as_ref()),
        family: catalog::family(provider, model),
        plan: provider == "openai" && credentials.iter().any(|held| held.summary.is_login()),
        endpoint: http::Endpoint::new(provider, &base, key_header, credentials)?,
        target: Target::new(provider, model, effort, direct),
    })
}

/// The longest answer to ask for when the config does not say, from what the catalogue lists. The two
/// numbers are opencode's, from `packages/core/src/session/model-request.ts`.
fn longest_answer(window: u32, listed: u32) -> u32 {
    /// No answer needs more, whatever the model allows.
    const LONGEST: u32 = 256_000;
    /// opencode asks for this much when no limit is known.
    const USUAL: u32 = 32_000;
    // Many models list all or most of their window. That says "whatever is left" and is no limit, and
    // asking for it leaves no room for the prompt.
    let real = listed <= window / 2;
    listed.min(if real { LONGEST } else { USUAL })
}

/// A model that nobody has described may take a file: it says so itself if it does not.
fn takes(provider: &str, model: &str, installed: Option<&ollama::Installed>) -> Takes {
    let known = catalog::find(provider, model);
    let blind =
        known.is_some_and(|model| model.blind) || installed.is_some_and(|found| !found.sees);
    let usual = Takes::default();
    Takes {
        pictures: !blind,
        // Ollama has no way to send one, and OpenRouter answers for the models that it lists.
        pdfs: known.map_or(!matches!(provider, OLLAMA | "openrouter"), |model| {
            model.pdf
        }),
        room: match provider {
            // They take 20 MB for a whole request:
            // <https://ai.google.dev/gemini-api/docs/image-understanding>,
            // <https://console.groq.com/docs/vision>
            "gemini" | "groq" => 15 * 1024 * 1024,
            _ => usual.room,
        },
    }
}

fn capabilities(
    provider: &str,
    model: &str,
    settings: &ProviderConfig,
    installed: Option<&ollama::Installed>,
) -> Capabilities {
    let local = catalog::on_this_machine(provider, model);
    let remote = providers::find(provider).is_some();
    let (window, output) = match (catalog::find(provider, model), installed) {
        (Some(known), _) => (known.window, known.output),
        (None, Some(found)) => (found.context_window, found.context_window / 4),
        // Low enough for any model still served; `[providers.<id>]` raises it.
        (None, None) if remote => (128_000, 32_000),
        (None, None) => (32_768, 8192),
    };
    let context_window = settings.context_window.unwrap_or(window);
    Capabilities {
        context_window,
        max_output: settings
            .max_output
            .unwrap_or(longest_answer(window, output))
            .min(context_window),
        local,
    }
}

#[async_trait]
impl ModelBackend for Adapter {
    fn provider(&self) -> &str {
        &self.target.provider
    }

    fn model(&self) -> &str {
        &self.target.model
    }

    fn family(&self) -> &str {
        &self.family
    }

    fn capabilities(&self) -> Capabilities {
        let most = self.capabilities.max_output;
        Capabilities {
            max_output: self.endpoint.affordable().unwrap_or(most),
            ..self.capabilities
        }
    }

    fn takes(&self) -> Takes {
        self.takes
    }

    fn on_plan(&self) -> bool {
        self.plan && self.endpoint.on_login()
    }

    fn notice(&self) -> Option<String> {
        self.endpoint.notice()
    }

    async fn stream(&self, request: Request) -> Result<EventStream> {
        let most = self.capabilities.max_output;
        let max_tokens = if request.max_tokens == 0 {
            most
        } else {
            request.max_tokens.min(most)
        };
        let Target {
            provider,
            model,
            api,
            ..
        } = &self.target;
        let answer = Answer::new(provider, model, api, &request);
        let ask = |base: &str, login: bool| self.target.request(base, &request, max_tokens, login);
        self.endpoint.stream(ask, max_tokens, answer).await
    }
}

#[cfg(test)]
mod tests;
