//! Turning a goal into a validated plan.

use std::time::Duration;

use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::{Plan, Task, validate};
use crate::config::Config;
use crate::permissions::check_agent;
use crate::protocol::{AgentBackend, DelegateAccess, DelegateStatus, Delegation, LiveSink};
use crate::workspace::Workspace;
use crate::{Error, Result};

const TIMEOUT: Duration = Duration::from_secs(600);
const INSTRUCTIONS: &str = "Split the goal below into tasks for separate coding agents working in parallel, \
each in its own git worktree of this repository. Look at the code, do not change anything.

Rules:
- At most 6 tasks. Fewer is better; one task is fine.
- Tasks must be independent, with non-overlapping `scope`, so their changes merge without conflicts.
- Add `needs` only when a task truly cannot start before another is merged.
- `id`: 1-40 characters of a-z, 0-9 and '-', unique.
- `objective`: complete on its own; the agent sees nothing else.
- `verify`: optional shell command that exits 0 only when the task is done. Omit it if unsure.

Reply with only this JSON:
{\"tasks\": [{\"id\": \"short-id\", \"objective\": \"...\", \"scope\": [\"path\"], \"needs\": [], \"verify\": \"command\"}]}

Goal: ";

pub(super) async fn plan(
    goal: &str,
    backend: &dyn AgentBackend,
    workspace: &Workspace,
    config: &Config,
    live: LiveSink,
    cancel: CancellationToken,
) -> Result<Plan> {
    check_agent(backend.id(), &config.permissions.deny)?;
    if !backend.available() {
        return Err(Error::Config(format!(
            "'{}' is not installed or not on PATH",
            backend.id()
        )));
    }
    let mut task = Delegation {
        objective: format!("{INSTRUCTIONS}{goal}"),
        inputs: Vec::new(),
        scope: Vec::new(),
        deny: config.permissions.deny.clone(),
        workdir: workspace.root().to_path_buf(),
        access: DelegateAccess::ReadOnly,
        timeout: TIMEOUT,
        model: None,
        resume: None,
        started: None,
        tools: None,
        consent: None,
        messages: None,
        enclosed: Vec::new(),
        has_seen: false,
    };
    let mut retried = false;
    loop {
        let result = backend
            .run(task.clone(), live.clone(), cancel.clone())
            .await?;
        match result.status {
            DelegateStatus::Completed => {}
            DelegateStatus::Cancelled => return Err(Error::Cancelled),
            status => {
                let why = result.summary;
                return Err(Error::Other(format!(
                    "{} could not plan, it {}: {why}",
                    backend.id(),
                    status.told()
                )));
            }
        }
        match parse(&result.summary) {
            Ok(plan) => return Ok(plan),
            Err(why) if !retried => {
                retried = true;
                live.notice(format!("The plan was not usable, asking again: {why}"));
                task.inputs = vec![format!(
                    "Your previous reply was rejected: {why}. Reply with only the JSON."
                )];
                task.resume = result.session_ref;
            }
            Err(why) => {
                return Err(Error::Other(format!(
                    "{} produced no usable plan: {why}. Write the plan as [[task]] tables instead.",
                    backend.id()
                )));
            }
        }
    }
}

/// The first JSON object or array in `text` that reads as a list of tasks.
fn parse(text: &str) -> std::result::Result<Plan, String> {
    let mut why = "the reply contained no JSON".to_owned();
    let mut refused = false;
    for (start, _) in text.char_indices().filter(|(_, c)| matches!(c, '{' | '[')) {
        let Some(Ok(value)) = serde_json::Deserializer::from_str(&text[start..])
            .into_iter::<Value>()
            .next()
        else {
            continue;
        };
        let named = value.get("tasks");
        let Some(items) = named.unwrap_or(&value).as_array() else {
            continue;
        };
        match tasks(items) {
            Ok(plan) => return Ok(plan),
            // The lists inside a refused plan are read next, and say nothing about it.
            Err(error) if !refused => {
                why = error;
                refused = named.is_some();
            }
            Err(_) => {}
        }
    }
    Err(why)
}

fn tasks(items: &[Value]) -> std::result::Result<Plan, String> {
    let tasks = items
        .iter()
        .map(|item| {
            let mut item = item.clone();
            // Models add fields such as "title"; `agent` stays the user's choice.
            if let Some(map) = item.as_object_mut() {
                map.retain(|key, value| {
                    let empty = value.as_str().is_some_and(|text| text.trim().is_empty());
                    ["id", "objective", "scope", "needs", "verify"].contains(&key.as_str())
                        && !(key == "verify" && empty)
                });
            }
            serde_json::from_value::<Task>(item).map_err(|e| format!("bad task: {e}"))
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let plan = Plan { tasks };
    validate(&plan).map_err(|e| e.to_string())?;
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_plan_inside_prose() {
        let reply = "See [1] and {x}.\n```json\n{\"tasks\":[{\"id\":\"a\",\"objective\":\"o\",\"title\":\"t\",\"agent\":\"x\"}]}\n```";
        let plan = parse(reply).unwrap();
        assert_eq!(
            (plan.tasks[0].id.as_str(), &plan.tasks[0].agent),
            ("a", &None)
        );
        assert!(parse("no json here").is_err());
        assert!(
            parse("{\"tasks\":[]}")
                .unwrap_err()
                .contains("at least one")
        );
    }

    #[test]
    fn a_refused_plan_is_sent_back_with_its_own_error() {
        let cycle = r#"{"tasks":[{"id":"a","objective":"o","needs":["b"]},{"id":"b","objective":"o","needs":["a"]}]}"#;
        assert!(parse(cycle).unwrap_err().contains("cycle"));
        let bad_id =
            r#"[1] {"tasks":[{"id":"Add_CSV","objective":"o","scope":["src/a"],"needs":[]}]}"#;
        assert!(parse(bad_id).unwrap_err().contains("Add_CSV"));
    }

    #[test]
    fn an_empty_check_is_no_check() {
        let plan = parse(r#"{"tasks":[{"id":"a","objective":"o","verify":" "}]}"#).unwrap();
        assert_eq!(plan.tasks[0].verify, None);
    }
}
