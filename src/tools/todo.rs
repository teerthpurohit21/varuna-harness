use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Subject, Todo, Tool, ToolCtx, ToolOutput, lock, spec};
use crate::protocol::ToolSpec;
use crate::workspace::Workspace;
use crate::{Error, Result};

const MAX_ITEMS: usize = 100;

/// An item as a model writes it. Some know the task lists of other programs and use their words.
#[derive(Deserialize)]
struct Written {
    #[serde(alias = "content")]
    text: String,
    status: String,
    evidence: Option<String>,
}

impl From<Written> for Todo {
    fn from(item: Written) -> Self {
        let status = match item.status.as_str() {
            "completed" => "done".into(),
            _ => item.status,
        };
        Self {
            text: item.text,
            status,
            evidence: item.evidence,
        }
    }
}

struct List {
    items: Vec<Todo>,
    /// What will not be done after all.
    cancelled: Vec<String>,
}

fn parse(args: &Value) -> Result<List> {
    let written: Vec<Written> =
        serde_json::from_value(args.get("todos").cloned().unwrap_or_default())
            .map_err(|e| Error::tool(format!("`todos` must be a list of {{text, status}}: {e}")))?;
    if written.len() > MAX_ITEMS {
        return Err(Error::tool(format!(
            "Keep the list under {MAX_ITEMS} items."
        )));
    }
    let (cancelled, items): (Vec<Written>, Vec<Written>) = written
        .into_iter()
        .partition(|item| item.status == "cancelled");
    let items: Vec<Todo> = items.into_iter().map(Todo::from).collect();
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
                "Cannot mark \"{}\" done without `evidence`. Say there what was run and what it showed.",
                item.text
            )));
        }
    }
    let cancelled = cancelled.into_iter().map(|item| item.text).collect();
    Ok(List { items, cancelled })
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
        let List { items, cancelled } = parse(&args)?;
        let mut content = items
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
        if !cancelled.is_empty() {
            let line = format!("Not on the list any more: {}", cancelled.join(", "));
            content = [content, line].join("\n").trim_start().into();
        }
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
    async fn the_words_that_other_programs_use_are_understood() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let list = json!({"todos": [
            {"id": "1", "content": "read it", "status": "completed", "priority": "high", "evidence": "read"},
            {"content": "paint it", "status": "in_progress"},
            {"content": "sell it", "status": "cancelled"},
        ]});
        let out = TodoTool.run(list, &ctx).await.unwrap();
        let ours = json!([
            {"text": "read it", "status": "done", "evidence": "read"},
            {"text": "paint it", "status": "in_progress", "evidence": null},
        ]);
        assert_eq!(out.data["todos"], ours);
        assert_eq!(
            out.content,
            "[x] read it\n[>] paint it\nNot on the list any more: sell it"
        );

        let unproven = json!({"todos": [{"content": "a", "status": "completed"}]});
        let error = TodoTool.run(unproven, &ctx).await.unwrap_err();
        assert!(error.to_string().contains("`evidence`"), "{error}");
        assert_eq!(lock(&ctx.state).todos.len(), 2, "the list stays");
    }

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
