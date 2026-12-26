//! Claude Code hook format. A hook may deny or add context; it can never grant.

use serde_json::Value;

use crate::config::Config;
use crate::protocol::{ToolCall, ToolResult};
use crate::workspace::Workspace;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookVerdict {
    Abstain,
    Deny(String),
}

#[derive(Debug, Clone, Default)]
pub struct Hooks {
    #[allow(dead_code)]
    entries: Vec<Value>,
}

impl Hooks {
    /// `.claude/settings.json` hooks, only when the project is trusted.
    pub fn load(_workspace: &Workspace, _config: &Config, _trusted: bool) -> Self {
        todo!("group G")
    }

    /// A broken or missing hook command abstains with a notice; exit code 2 or a deny decision denies.
    pub async fn pre_tool(&self, _session_id: &str, _call: &ToolCall) -> HookVerdict {
        todo!("group G")
    }

    /// Text to append for the model, if any.
    pub async fn post_tool(&self, _session_id: &str, _call: &ToolCall, _result: &ToolResult) -> Option<String> {
        todo!("group G")
    }

    pub async fn session_start(&self, _session_id: &str) -> Option<String> {
        todo!("group G")
    }
}
