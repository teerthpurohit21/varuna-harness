//! Provider-neutral tools. A tool never decides its own permission; it declares what it touches.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::Result;
use crate::protocol::{LiveSink, ToolSpec};
use crate::workspace::Workspace;

/// Longest text a tool returns to the model. Longer output is cut in the middle with a note.
pub const MAX_OUTPUT_BYTES: usize = 30_000;

/// What one call would touch. The permission policy judges these, not the tool name alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Subject {
    /// Resolved, inside the workspace.
    Read(PathBuf),
    Write(PathBuf),
    Exec(String),
    Network(String),
    /// Varuna's own state: todo list, skill loading.
    Internal,
    /// An MCP or extension tool with unknown effects.
    External(String),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolOutput {
    pub content: String,
    pub diff: Option<String>,
    pub data: Value,
    /// The tool ran but reports failure (non-zero exit). Not the same as `Err`.
    pub is_error: bool,
}

impl ToolOutput {
    pub fn text(content: impl Into<String>) -> Self {
        Self { content: content.into(), ..Self::default() }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Todo {
    pub text: String,
    /// "pending", "in_progress" or "done".
    pub status: String,
    /// Required to mark an item done.
    #[serde(default)]
    pub evidence: Option<String>,
}

/// State shared by every tool in a session.
#[derive(Debug, Default)]
pub struct SharedState {
    /// SHA-256 of each file as the model last saw it. An edit to a changed file is refused.
    pub seen: HashMap<PathBuf, String>,
    pub todos: Vec<Todo>,
}

#[derive(Clone)]
pub struct ToolCtx {
    pub workspace: Workspace,
    pub state: Arc<Mutex<SharedState>>,
    pub live: LiveSink,
    pub cancel: CancellationToken,
    pub call_id: String,
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;
    /// Validate arguments and name what the call touches. Runs before permission and before `run`.
    fn subjects(&self, args: &Value, workspace: &Workspace) -> Result<Vec<Subject>>;
    /// May be run alongside other read-only calls.
    fn read_only(&self) -> bool {
        false
    }
    async fn run(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput>;
}

#[derive(Clone, Default)]
pub struct Registry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
}

impl Registry {
    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        self.tools.insert(tool.spec().name, tool);
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    /// Sorted by name, so the prompt prefix is stable.
    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools.values().map(|t| t.spec()).collect()
    }

    pub fn read_only(&self) -> Self {
        Self {
            tools: self
                .tools
                .iter()
                .filter(|(_, t)| t.read_only())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        }
    }
}

/// read, ls, glob, grep, edit, write, bash, todo, fetch.
pub fn builtin() -> Registry {
    todo!("group D")
}
