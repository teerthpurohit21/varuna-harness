//! The code graph as a tool, opened in the background.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::graph::Graph;
use crate::protocol::ToolSpec;
use crate::tools::{Subject, Tool, ToolCtx, ToolOutput};
use crate::workspace::Workspace;
use crate::{Error, Result};

const MAX_TOKENS: usize = 2_500;

type Shared = Arc<Mutex<Option<Graph>>>;

struct GraphTool {
    graph: Shared,
}

/// The tool, plus a repo map if the index was ready in time.
pub(super) async fn open(
    workspace: &Workspace,
    map_tokens: usize,
    wait: Duration,
) -> (Arc<dyn Tool>, String) {
    let graph: Shared = Arc::default();
    let (shared, ws) = (graph.clone(), workspace.clone());
    let job = tokio::task::spawn_blocking(move || {
        with_graph(&shared, &ws, |g| g.repo_map(&[], map_tokens))
    });
    let map = match tokio::time::timeout(wait, job).await {
        Ok(Ok(Ok(map))) => map,
        // Too slow, or not indexable: the tool still answers later, with its own error if needed.
        _ => String::new(),
    };
    (Arc::new(GraphTool { graph }), map)
}

fn with_graph<T>(
    shared: &Shared,
    workspace: &Workspace,
    use_it: impl FnOnce(&Graph) -> T,
) -> Result<T> {
    let mut slot = shared
        .lock()
        .map_err(|_| Error::tool("The code index failed. Use grep instead."))?;
    match slot.as_mut() {
        Some(graph) => {
            graph.refresh()?;
        }
        None => *slot = Some(Graph::open(workspace)?),
    }
    let graph = slot
        .as_ref()
        .ok_or_else(|| Error::tool("The code index is empty. Use grep instead."))?;
    Ok(use_it(graph))
}

#[async_trait]
impl Tool for GraphTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "graph".into(),
            description: "Find where things are defined and how files relate, from the code index. Ask with names or words \
                (\"session store append\"). Returns ranked path:line entries. Start here; use grep for exact text."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "question": {"type": "string"},
                    "scope": {"type": "array", "items": {"type": "string"}, "description": "Limit to these path prefixes"}
                },
                "required": ["question"]
            }),
        }
    }

    fn subjects(&self, args: &Value, workspace: &Workspace) -> Result<Vec<Subject>> {
        if args
            .get("question")
            .and_then(Value::as_str)
            .is_none_or(|q| q.trim().is_empty())
        {
            return Err(Error::tool("graph needs a `question`."));
        }
        Ok(vec![Subject::Read(workspace.root().to_path_buf())])
    }

    fn read_only(&self) -> bool {
        true
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput> {
        let question = args["question"].as_str().unwrap_or_default().to_string();
        let scope: Vec<String> = args
            .get("scope")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let (shared, workspace) = (self.graph.clone(), ctx.workspace.clone());
        let found = tokio::task::spawn_blocking(move || {
            with_graph(&shared, &workspace, |g| {
                g.query(&question, &scope, MAX_TOKENS)
            })
        })
        .await
        .map_err(|_| Error::tool("The code index failed. Use grep instead."))??;
        Ok(ToolOutput::text(if found.is_empty() {
            "Nothing in the index matches. Try grep.".into()
        } else {
            found
        }))
    }
}
