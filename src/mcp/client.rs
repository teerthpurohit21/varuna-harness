//! Lazy MCP client. A server is started on first use, not at launch.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::config::{Config, McpServerConfig};
use crate::tools::Tool;
use crate::workspace::Workspace;

/// Config servers plus imported `.mcp.json`. Project-supplied ones need `trusted`.
pub fn servers(_workspace: &Workspace, _config: &Config, _trusted: bool) -> BTreeMap<String, McpServerConfig> {
    todo!("group G")
}

/// Two tools keep the prompt small whatever is connected: `mcp_search` (find tools by words)
/// and `mcp_call` (server, tool, arguments). Both go through the normal pipeline.
/// `mcp_call` reports `Subject::External("mcp__<server>__<tool>")`.
pub fn tools(_servers: BTreeMap<String, McpServerConfig>) -> Vec<Arc<dyn Tool>> {
    todo!("group G")
}
