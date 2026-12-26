//! Two backend classes. Model backends serve one step; agent backends own a whole task.

use std::sync::Arc;

use crate::Result;
use crate::config::Config;
use crate::protocol::{AgentBackend, ModelBackend, Usage};

pub mod agent;
pub mod model;

/// Build the adapter for `provider/model`. Resolves the credential.
pub async fn model(_spec: &str, _config: &Config) -> Result<Arc<dyn ModelBackend>> {
    model::build(_spec, _config).await
}

/// All wrapped agents, installed or not.
pub fn agents() -> Vec<Arc<dyn AgentBackend>> {
    agent::all()
}

pub fn agent(id: &str) -> Option<Arc<dyn AgentBackend>> {
    agents().into_iter().find(|a| a.id() == id)
}

/// Exact decimal USD for a metered call, or `None` when the price is not known.
pub fn price_usd(provider: &str, model_id: &str, usage: &Usage) -> Option<String> {
    model::price_usd(provider, model_id, usage)
}
