//! Provider-neutral tools. A tool never decides its own permission; it declares what it touches.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::protocol::{LiveSink, ToolSpec};
use crate::workspace::Workspace;
use crate::{Error, Result};

pub mod ask;
mod bash;
mod edit;
mod fetch;
mod read;
mod search;
mod todo;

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
        Self {
            content: content.into(),
            ..Self::default()
        }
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
    let mut registry = Registry::default();
    let tools: [Arc<dyn Tool>; 9] = [
        Arc::new(read::Read),
        Arc::new(search::Ls),
        Arc::new(search::Glob),
        Arc::new(search::Grep),
        Arc::new(edit::Edit),
        Arc::new(edit::Write),
        Arc::new(bash::Bash),
        Arc::new(todo::TodoTool),
        Arc::new(fetch::Fetch::default()),
    ];
    for tool in tools {
        registry.register(tool);
    }
    registry
}

fn spec(name: &str, description: &str, properties: Value, required: &[&str]) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: description.into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        }),
    }
}

fn str_arg<'a>(args: &'a Value, name: &str) -> Result<&'a str> {
    args.get(name).and_then(Value::as_str).ok_or_else(|| {
        Error::tool(format!(
            "Missing string argument `{name}`. Pass it and retry."
        ))
    })
}

fn opt_str<'a>(args: &'a Value, name: &str) -> Result<Option<&'a str>> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => str_arg(args, name).map(Some),
    }
}

fn int_arg(args: &Value, name: &str, default: u64, min: u64, max: u64) -> Result<u64> {
    let value = match args.get(name) {
        None | Some(Value::Null) => return Ok(default),
        Some(v) => v.as_u64(),
    };
    value.filter(|v| (min..=max).contains(v)).ok_or_else(|| {
        Error::tool(format!(
            "`{name}` must be a whole number from {min} to {max}."
        ))
    })
}

fn bool_arg(args: &Value, name: &str) -> Result<bool> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(false),
        Some(v) => v
            .as_bool()
            .ok_or_else(|| Error::tool(format!("`{name}` must be true or false."))),
    }
}

/// Keep the head and tail of long text, on char boundaries.
pub(crate) fn cut_middle(text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let half = max.saturating_sub(80) / 2;
    let mut head = half;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = text.len() - half;
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    format!(
        "{}\n[... {} bytes omitted ...]\n{}",
        &text[..head],
        tail - head,
        &text[tail..]
    )
}

fn hash(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A panicked tool must not poison the session for every later call.
fn lock(state: &Mutex<SharedState>) -> std::sync::MutexGuard<'_, SharedState> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
fn test_ctx(dir: &std::path::Path) -> ToolCtx {
    ToolCtx {
        workspace: Workspace::at(dir).unwrap(),
        state: Arc::default(),
        live: LiveSink::null(),
        cancel: CancellationToken::new(),
        call_id: "c1".into(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn registry_holds_the_nine_tools_with_object_schemas() {
        let all = super::builtin();
        let names: Vec<String> = all.specs().into_iter().map(|s| s.name).collect();
        assert_eq!(
            names,
            [
                "bash", "edit", "fetch", "glob", "grep", "ls", "read", "todo", "write"
            ]
        );
        assert!(
            all.specs()
                .iter()
                .all(|s| s.input_schema["type"] == "object")
        );
        let safe: Vec<String> = all
            .read_only()
            .specs()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(safe, ["fetch", "glob", "grep", "ls", "read"]);
    }
}
