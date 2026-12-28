//! The code graph as a tool, opened in the background.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::graph::Graph;
use crate::permissions::kept_from;
use crate::protocol::ToolSpec;
use crate::tools::{Subject, Tool, ToolCtx, ToolOutput};
use crate::workspace::Workspace;
use crate::{Error, Result};

const MAX_TOKENS: usize = 2_500;

type Shared = Arc<Mutex<Option<Graph>>>;

struct GraphTool {
    graph: Shared,
    /// Files that a `read` rule in here covers are left out.
    rules: Vec<String>,
}

/// The tool, plus a repo map if the index was ready in time. Both leave out what the `read` rules cover.
pub(super) async fn open(
    workspace: &Workspace,
    map_tokens: usize,
    wait: Duration,
    rules: &[String],
) -> (Arc<dyn Tool>, String) {
    let graph: Shared = Arc::default();
    let (shared, ws, own) = (graph.clone(), workspace.clone(), rules.to_vec());
    let job = tokio::task::spawn_blocking(move || {
        with_graph(&shared, &ws, &own, |g| g.repo_map(&[], map_tokens))
    });
    let map = match tokio::time::timeout(wait, job).await {
        Ok(Ok(Ok(map))) => map,
        // Too slow, or not indexable: the tool still answers later, with its own error if needed.
        _ => String::new(),
    };
    let rules = rules.to_vec();
    (Arc::new(GraphTool { graph, rules }), map)
}

fn with_graph<T>(
    shared: &Shared,
    workspace: &Workspace,
    rules: &[String],
    use_it: impl FnOnce(&Graph) -> T,
) -> Result<T> {
    let mut slot = shared
        .lock()
        .map_err(|_| Error::tool("The code index failed. Use grep instead."))?;
    match slot.as_mut() {
        Some(graph) => {
            graph.refresh()?;
        }
        None => {
            let kept = kept_from("graph", rules, workspace.root(), workspace);
            *slot = Some(Graph::open(workspace)?.without(kept));
        }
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
        let rules = self.rules.clone();
        let found = tokio::task::spawn_blocking(move || {
            with_graph(&shared, &workspace, &rules, |g| {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::test_ctx;

    #[tokio::test]
    async fn the_index_does_not_show_what_a_read_rule_covers() {
        let dir = tempfile::tempdir().unwrap();
        for folder in ["private", "src"] {
            std::fs::create_dir(dir.path().join(folder)).unwrap();
            let code = format!("pub fn launch_code_{folder}(pin: u32) {{}}\n");
            std::fs::write(dir.path().join(folder).join("a.rs"), code).unwrap();
        }
        let ctx = test_ctx(dir.path());
        let rules = ["read(private/**)".to_string()];
        let wait = Duration::from_secs(20);
        let (tool, map) = open(&ctx.workspace, 2_000, wait, &rules).await;
        let question = json!({"question": "launch code"});
        let found = tool.run(question, &ctx).await.unwrap().content;
        for text in [map, found] {
            assert!(text.contains("launch_code_src"), "{text}");
            assert!(!text.contains("private"), "{text}");
        }
    }
}
