//! Step-level model adapters.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};

use super::effort;
use crate::auth::{Candidate, Candidates, CredentialSummary};
use crate::config::{Config, ProviderConfig};
use crate::protocol::{Capabilities, EventStream, ModelBackend, Request, Usage};
use crate::{Error, Result};

mod anthropic;
mod catalog;
mod http;
mod normalize;
mod ollama;
mod openai_compat;
mod phrases;
mod printed;
mod responses;
mod sse;

use catalog::{OLLAMA, PROVIDERS};

pub async fn build(spec: &str, config: &Config) -> Result<Arc<dyn ModelBackend>> {
    let (provider, model) = split(effort::split(spec).0)?;
    let settings = config.providers.get(provider).cloned().unwrap_or_default();
    if !knows(provider, config) {
        let known: Vec<&str> = PROVIDERS.iter().map(|(id, ..)| *id).collect();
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
    if adapter.direct {
        adapter.endpoint.lost_login = credentials.lost_login.into();
    }
    Ok(Arc::new(adapter))
}

/// Built in, or given an address in the config.
pub fn knows(provider: &str, config: &Config) -> bool {
    let configured = config.providers.get(provider);
    provider == OLLAMA
        || PROVIDERS.iter().any(|(id, ..)| *id == provider)
        || configured.is_some_and(|p| p.base_url.is_some())
}

/// The built-in providers that take an API key.
pub fn providers() -> impl Iterator<Item = &'static str> {
    PROVIDERS.iter().map(|(id, ..)| *id)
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
    let saved = crate::auth::list().unwrap_or_default();
    rank(&saved, ollama::with_tools(&ollama::root(config)).await)
}

fn rank(saved: &[CredentialSummary], local: Vec<String>) -> Vec<String> {
    PROVIDERS
        .iter()
        .filter(|(id, ..)| saved.iter().any(|credential| credential.provider == *id))
        .map(|(id, _, model)| format!("{id}/{model}"))
        .chain(local.into_iter().map(|model| format!("{OLLAMA}/{model}")))
        .collect()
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
    provider: String,
    model: String,
    family: String,
    capabilities: Capabilities,
    endpoint: http::Endpoint,
    /// Talking to the vendor itself, not to a gateway that may lag behind it.
    direct: bool,
    /// Uses OpenAI's Responses API instead of Chat Completions.
    responses: bool,
    effort: Option<String>,
    /// A ChatGPT login is among the credentials. It takes only the Responses API, for any model.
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
    let url = if provider == "anthropic" {
        let base = settings
            .base_url
            .as_deref()
            .unwrap_or(PROVIDERS[0].1)
            .trim_end_matches('/');
        Some(format!(
            "{}/v1/messages",
            base.strip_suffix("/v1").unwrap_or(base)
        ))
    } else {
        openai_compat::url(provider, settings.base_url.as_deref(), ollama_root)
    };
    let mut url =
        url.ok_or_else(|| Error::Config(format!("provider '{provider}' has no base_url")))?;
    let direct = settings.base_url.is_none();
    // A login is for its own provider only, never for a proxy.
    let credentials: Vec<_> = credentials
        .into_iter()
        .filter(|credential| direct || !credential.summary.is_login())
        .collect();
    let plan = provider == "openai" && credentials.iter().any(|held| held.summary.is_login());
    // Several models take an effort together with tools only through Responses.
    let responses =
        direct && provider == "openai" && (responses::needed(model) || effort.is_some());
    if responses {
        url = url.replace("/chat/completions", "/responses");
    }
    Ok(Adapter {
        capabilities: capabilities(provider, model, settings, installed.as_ref()),
        family: catalog::family(provider, model),
        endpoint: http::Endpoint::new(provider, url, credentials)?,
        direct,
        responses,
        effort: effort.map(Into::into),
        plan,
        provider: provider.into(),
        model: model.into(),
    })
}

fn capabilities(
    provider: &str,
    model: &str,
    settings: &ProviderConfig,
    installed: Option<&ollama::Installed>,
) -> Capabilities {
    let local = catalog::on_this_machine(provider, model);
    let remote = PROVIDERS.iter().any(|(id, ..)| *id == provider);
    let (window, output, vision) = match (catalog::find(provider, model), installed) {
        (Some(known), _) => (known.context_window, known.max_output, known.vision),
        (None, Some(found)) => (found.context_window, found.context_window / 4, found.vision),
        // Low enough for any model still served; `[providers.<id>]` raises it.
        (None, None) if remote => (128_000, 32_000, false),
        (None, None) => (32_768, 8192, false),
    };
    let context_window = settings.context_window.unwrap_or(window);
    Capabilities {
        context_window,
        max_output: settings.max_output.unwrap_or(output).min(context_window),
        parallel_calls: true,
        prompt_cache: remote,
        vision,
        local,
    }
}

impl Adapter {
    /// One setting with three spellings.
    fn set_effort(&self, body: &mut Value) {
        let Some(effort) = &self.effort else {
            return;
        };
        if self.provider == "anthropic" {
            body["output_config"] = json!({"effort": effort});
        } else if self.responses || self.provider == "openrouter" {
            body["reasoning"] = json!({"effort": effort});
        } else {
            body["reasoning_effort"] = json!(effort);
        }
    }
}

#[async_trait]
impl ModelBackend for Adapter {
    fn provider(&self) -> &str {
        &self.provider
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn family(&self) -> &str {
        &self.family
    }

    fn capabilities(&self) -> Capabilities {
        self.capabilities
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
        if self.provider == "anthropic" {
            let mut body = anthropic::body(&self.model, &request, max_tokens, self.direct);
            self.set_effort(&mut body);
            let headers = anthropic::headers(self.direct);
            return self
                .endpoint
                .stream(&body, headers, anthropic::Decoder::default(), None)
                .await;
        }
        let plan = self.plan.then(|| {
            let mut body = responses::body(&self.model, &request, max_tokens);
            self.set_effort(&mut body);
            responses::for_plan(body)
        });
        if self.responses {
            let mut body = responses::body(&self.model, &request, max_tokens);
            self.set_effort(&mut body);
            let decoder = responses::Decoder::default();
            return self.endpoint.stream(&body, &[], decoder, plan).await;
        }
        let mut body = openai_compat::body(&self.provider, &self.model, &request, max_tokens);
        self.set_effort(&mut body);
        let decoder = openai_compat::Decoder::new(&self.provider, &self.model, &request);
        self.endpoint.stream(&body, &[], decoder, plan).await
    }
}

#[cfg(test)]
mod tests;
