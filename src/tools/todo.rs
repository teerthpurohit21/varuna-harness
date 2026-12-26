use async_trait::async_trait;
use serde_json::{Value, json};

use super::{Subject, Todo, Tool, ToolCtx, ToolOutput, lock, spec};
use crate::protocol::ToolSpec;
use crate::workspace::Workspace;
use crate::{Error, Result};

const MAX_ITEMS: usize = 100;

fn parse(args: &Value) -> Result<Vec<Todo>> {
    let items: Vec<Todo> =
        serde_json::from_value(args.get("todos").cloned().unwrap_or_default())
            .map_err(|e| Error::tool(format!("`todos` must be a list of {{text, status}}: {e}")))?;
    if items.len() > MAX_ITEMS {
        return Err(Error::tool(format!(
            "Keep the list under {MAX_ITEMS} items."
        )));
    }
    for item in &items {
        if item.text.trim().is_empty()
            || !["pending", "in_progress", "done"].contains(&item.status.as_str())
        {
            return Err(Error::tool(
                "Each item needs text and status pending, in_progress or done.",
            ));
        }
        if item.status == "done" && item.evidence.as_deref().is_none_or(|e| e.trim().is_empty()) {
            return Err(Error::tool(format!(
                "Cannot mark \"{}\" done without evidence. Say what was run and what it showed.",
                item.text
            )));
        }
    }
    Ok(items)
}

pub(super) struct TodoTool;

#[async_trait]
impl Tool for TodoTool {
    fn spec(&self) -> ToolSpec {
        spec(
            "todo",
            "Replace the task list. Send every item each time. An item can be done only with evidence, such as a command and its result.",
            json!({"todos": {"type": "array", "items": {
                "type": "object",
                "properties": {
                    "text": {"type": "string"},
                    "status": {"type": "string", "enum": ["pending", "in_progress", "done"]},
                    "evidence": {"type": "string", "description": "Required when status is done"},
                },
                "required": ["text", "status"],
                "additionalProperties": false,
            }}}),
            &["todos"],
        )
    }

    fn subjects(&self, args: &Value, _workspace: &Workspace) -> Result<Vec<Subject>> {
        parse(args)?;
        Ok(vec![Subject::Internal])
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput> {
        let items = parse(&args)?;
        let content = items
            .iter()
            .map(|t| {
                let mark = match t.status.as_str() {
                    "done" => "x",
                    "in_progress" => ">",
                    _ => " ",
                };
                format!("[{mark}] {}", t.text)
            })
            .collect::<Vec<_>>()
            .join("\n");
        let data = json!({"todos": items});
        lock(&ctx.state).todos = items;
        Ok(ToolOutput {
            content,
            data,
            ..ToolOutput::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::test_ctx;

    #[tokio::test]
    async fn done_requires_evidence_and_the_list_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let done = |e: &str| json!({"todos": [{"text": "a", "status": "done", "evidence": e}]});
        assert!(TodoTool.run(done("  "), &ctx).await.is_err());
        let missing = json!({"todos": [{"text": "a", "status": "done"}]});
        assert!(TodoTool.run(missing, &ctx).await.is_err());
        assert!(
            TodoTool
                .run(json!({"todos": [{"text": "a", "status": "no"}]}), &ctx)
                .await
                .is_err()
        );
        assert!(TodoTool.run(json!({}), &ctx).await.is_err());
        assert!(lock(&ctx.state).todos.is_empty());
        TodoTool.run(done("tests pass"), &ctx).await.unwrap();
        assert_eq!(lock(&ctx.state).todos.len(), 1);
        TodoTool.run(json!({"todos": []}), &ctx).await.unwrap();
        assert!(lock(&ctx.state).todos.is_empty());
    }
}
