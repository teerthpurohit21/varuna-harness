//! Two backend classes. Model backends serve one step; agent backends own a whole task.

use std::sync::Arc;
use std::time::Duration;

use crate::Result;
use crate::config::Config;
use crate::protocol::{AgentBackend, ModelBackend, Usage};
use crate::session::CostRecord;

pub mod agent;
pub mod choices;
pub mod effort;
pub mod model;

/// Build the adapter for `provider/model`. Resolves the credential.
pub async fn model(_spec: &str, _config: &Config) -> Result<Arc<dyn ModelBackend>> {
    model::build(_spec, _config).await
}

/// All wrapped agents, installed or not.
pub fn agents() -> Vec<Arc<dyn AgentBackend>> {
    agent::all()
}

/// The agent a name such as `claude` or `claude:opus` stands for.
pub fn agent(name: &str) -> Option<Arc<dyn AgentBackend>> {
    let (id, _) = split(name);
    agents().into_iter().find(|a| a.id() == id)
}

/// `claude:opus` is an agent and the model it should use, which may carry an effort (`opus:high`).
/// `ollama/qwen3:8b` is a model, colon and all.
pub fn split(name: &str) -> (&str, Option<&str>) {
    match name.split_once(':') {
        Some((id, model)) if !id.contains('/') && !model.is_empty() => (id, Some(model)),
        _ => (name, None),
    }
}

#[cfg(test)]
#[test]
fn an_agent_name_may_carry_a_model() {
    assert_eq!(split("claude"), ("claude", None));
    assert_eq!(split("claude:opus"), ("claude", Some("opus")));
    assert_eq!(split("ollama/qwen3:8b"), ("ollama/qwen3:8b", None));
    assert_eq!(
        agent("codex:gpt-x").map(|a| a.id().to_owned()),
        Some("codex".into())
    );
}

/// What a whole-task run cost. A vendor agent uses its subscription; a model has a price.
pub fn agent_cost(name: &str, usage: Usage, took: Duration) -> CostRecord {
    let model = effort::split(name).0.split_once('/');
    let cost_usd = model.and_then(|(provider, id)| price_usd(provider, id, &usage));
    let billing = match (model, &cost_usd) {
        (None, _) => "subscription",
        (Some(("ollama", _)), _) => "local",
        (_, Some(_)) => "metered",
        _ => "unknown",
    };
    CostRecord {
        backend: name.into(),
        usage,
        latency_ms: u64::try_from(took.as_millis()).unwrap_or(u64::MAX),
        cost_usd,
        billing: billing.into(),
    }
}

/// Exact decimal USD for a metered call, or `None` when the price is not known.
pub fn price_usd(provider: &str, model_id: &str, usage: &Usage) -> Option<String> {
    model::price_usd(provider, model_id, usage)
}
