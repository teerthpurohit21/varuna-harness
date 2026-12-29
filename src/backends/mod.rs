//! Two backend classes. Model backends serve one step; agent backends own a whole task.

use std::sync::Arc;
use std::time::Duration;

use crate::protocol::{AgentBackend, Asks, ModelBackend, Usage};
use crate::session::CostRecord;

pub mod agent;
pub mod choices;
pub mod effort;
pub mod install;
pub mod model;

/// All wrapped agents, installed or not.
pub fn agents() -> Vec<Arc<dyn AgentBackend>> {
    agent::all()
}

/// The agent a name such as `claude` or `claude:opus` stands for.
pub fn agent(name: &str) -> Option<Arc<dyn AgentBackend>> {
    let (id, _) = split(name);
    agents().into_iter().find(|a| a.id() == id)
}

/// How the one that is installed asks. Models do by calling our own tools.
pub async fn asks(name: &str) -> Asks {
    match agent(name) {
        Some(agent) => agent.asks().await,
        None => Asks::Tool,
    }
}

/// How it asks in the versions that can, for words that outlive the installed one.
pub fn asks_at_best(name: &str) -> Asks {
    agent(name).map_or(Asks::Tool, |agent| agent::asks_at_best(agent.id()))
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

/// What one request to a model cost. Nothing else is priced: the rate depends on the size of the request,
/// so the sum of several has none.
pub fn request_cost(
    spec: &str,
    backend: &dyn ModelBackend,
    usage: Usage,
    took: Duration,
) -> CostRecord {
    let on_plan = backend.on_plan();
    let local = backend.capabilities().local;
    // No request uses nothing, so this answer did not say what it used.
    let known = local || usage != Usage::default();
    let cost_usd = (!on_plan && known)
        .then(|| model::price_usd(backend.provider(), backend.model(), &usage))
        .flatten();
    let billing = match (local, &cost_usd) {
        _ if on_plan => "subscription",
        (true, _) => "local",
        (_, Some(_)) => "metered",
        _ => "unknown",
    };
    CostRecord {
        cost_usd,
        billing: billing.into(),
        ..agent_cost(spec, usage, took)
    }
}

/// What a whole task of a wrapped agent used. Its plan pays. The requests of a model that did a task are
/// priced one by one as it makes them.
pub fn agent_cost(name: &str, usage: Usage, took: Duration) -> CostRecord {
    let billing = if name.contains('/') {
        "unknown"
    } else {
        "subscription"
    };
    CostRecord {
        backend: name.into(),
        usage,
        latency_ms: u64::try_from(took.as_millis()).unwrap_or(u64::MAX),
        cost_usd: None,
        billing: billing.into(),
        purpose: None,
    }
}
