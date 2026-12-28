//! How claude asks whether a tool may run: its program calls a tool that we offer. This translates its
//! question into ours and the answer back, and decides nothing.

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::Result;
use crate::permissions::{Consent, Request};
use crate::protocol::{Running, ToolCall, ToolSpec};
use crate::tools::{Subject, Tool, ToolCtx, ToolOutput};
use crate::workspace::Workspace;

/// The agent's program calls it; its model never sees it.
const NAME: &str = "approve";
/// The same as claude knows it.
pub(super) const OFFERED_AS: &str = "mcp__varuna__approve";

pub struct Approve {
    pub consent: Consent,
    pub running: Arc<AtomicUsize>,
}

/// What a question about the call would not show, because our own tool has no such field.
fn unshown(input: &Value, shown: &[&str]) -> String {
    let fields = input.as_object().into_iter().flatten();
    fields
        .filter(|(key, _)| *key != "description" && !shown.contains(&key.as_str()))
        .map(|(key, value)| format!(", with {key}: {value}"))
        .collect()
}

/// The agent's call as the one of ours that does the same, what it would touch, and what else to show.
fn ours(
    name: &str,
    input: &Value,
    workspace: &Workspace,
) -> Result<(ToolCall, Vec<Subject>, String)> {
    let mut more = String::new();
    let text = |key: &str| input[key].as_str().unwrap_or_default();
    let (name, arguments, subjects) = match name {
        "Edit" | "Write" => {
            let file = workspace.resolve(text("file_path"))?;
            let path = workspace.relative(&file).display().to_string();
            let shown = ["file_path", "old_string", "new_string", "replace_all"];
            let (name, arguments) = match name {
                "Edit" => (
                    "edit",
                    json!({
                        "path": path,
                        "old": input["old_string"],
                        "new": input["new_string"],
                        "replace_all": input["replace_all"],
                    }),
                ),
                _ => ("write", json!({"path": path, "content": input["content"]})),
            };
            more = match name {
                "edit" => unshown(input, &shown),
                _ => unshown(input, &["file_path", "content"]),
            };
            (name, arguments, vec![Subject::Write(file)])
        }
        // Shown whole, as it came: we have no tool like it.
        "NotebookEdit" => {
            let file = workspace.resolve(text("notebook_path"))?;
            (name, input.clone(), vec![Subject::Write(file)])
        }
        "Bash" => {
            more = unshown(input, &["command"]);
            let command = Subject::Exec(text("command").into());
            ("bash", input.clone(), vec![command])
        }
        "WebFetch" => (
            "fetch",
            input.clone(),
            vec![Subject::Network(text("url").into())],
        ),
        // Files here it reads without asking, so this is somewhere else.
        "Read" => {
            let file = workspace.place(text("file_path"));
            (name, input.clone(), vec![Subject::Read(file)])
        }
        "Glob" | "Grep" => {
            let folder = workspace.place(text("path"));
            (name, input.clone(), vec![Subject::Read(folder)])
        }
        _ => (name, input.clone(), vec![Subject::External(name.into())]),
    };
    let call = ToolCall {
        id: String::new(),
        name: name.into(),
        arguments,
    };
    Ok((call, subjects, more))
}

#[async_trait]
impl Tool for Approve {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: NAME.into(),
            description: "Asks the user whether a tool may run.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tool_name": {"type": "string"},
                    "input": {"type": "object"},
                    "tool_use_id": {"type": "string"}
                },
                "required": ["tool_name", "input"]
            }),
        }
    }

    fn subjects(&self, _: &Value, _: &Workspace) -> Result<Vec<Subject>> {
        Ok(vec![Subject::Internal])
    }

    fn read_only(&self) -> bool {
        true
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput> {
        // The agent is silent while the user thinks, but not stuck.
        let _running = Running::new(&self.running);
        let name = args["tool_name"].as_str().unwrap_or_default();
        let answer = match ours(name, &args["input"], &self.consent.workspace) {
            Ok((mut call, subjects, more)) => {
                call.id = args["tool_use_id"].as_str().unwrap_or(NAME).into();
                let request = Request {
                    call: &call,
                    subjects: &subjects,
                    more: &more,
                };
                tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => Err("Cancelled while waiting for approval.".into()),
                    answer = self.consent.decide(&request) => answer,
                }
            }
            Err(error) => Err(error.to_string()),
        };
        let answer = match answer {
            Ok(()) => json!({"behavior": "allow", "updatedInput": args["input"]}),
            Err(why) => json!({"behavior": "deny", "message": why}),
        };
        Ok(ToolOutput {
            content: answer.to_string(),
            ..ToolOutput::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Mode, PermissionConfig};
    use crate::permissions::{Decision, Policy};

    #[test]
    fn rules_reach_the_tools_of_another_agent() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        let rules = PermissionConfig {
            deny: vec!["edit(gen/**)".into()],
            ..Default::default()
        };
        let policy = Policy::new(Mode::Ask, rules, false);
        let input = json!({"notebook_path": "gen/a.ipynb", "new_source": "x"});
        let (call, subjects, _) = ours("NotebookEdit", &input, &ws).unwrap();
        let decision = policy.decide(&call.name, &subjects, &ws);
        assert!(matches!(decision, Decision::Deny(_)), "{decision:?}");

        // "Always" for one file outside the project is not every file there.
        let read = |file: &str| ours("Read", &json!({"file_path": file}), &ws).unwrap();
        let (call, subjects, _) = read("/srv/notes (old).txt");
        let rule = policy.suggest_rule(&call.name, &subjects, &ws);
        policy.allow_for_session(rule);
        assert_eq!(policy.decide("Read", &subjects, &ws), Decision::Allow);
        let (_, other, _) = read("/srv/diary.txt");
        let decision = policy.decide("Read", &other, &ws);
        assert!(matches!(decision, Decision::Ask(_)), "{decision:?}");
    }
}
