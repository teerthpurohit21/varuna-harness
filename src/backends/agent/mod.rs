//! Wrapped vendor agents: `claude -p`, `codex exec`, `agy -p`.

use std::sync::Arc;

use crate::protocol::AgentBackend;

pub fn all() -> Vec<Arc<dyn AgentBackend>> {
    todo!("group F")
}
