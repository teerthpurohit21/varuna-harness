//! Step-level model adapters.

use std::sync::Arc;

use crate::Result;
use crate::config::Config;
use crate::protocol::{ModelBackend, Usage};

pub async fn build(_spec: &str, _config: &Config) -> Result<Arc<dyn ModelBackend>> {
    todo!("group C")
}

/// `provider/model` specs that can run right now, best default first. Never fails; empty when none.
pub async fn usable(_config: &Config) -> Vec<String> {
    todo!("group C")
}

pub fn price_usd(_provider: &str, _model: &str, _usage: &Usage) -> Option<String> {
    todo!("group C")
}
