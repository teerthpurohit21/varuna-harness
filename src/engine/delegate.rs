//! Whole tasks handed to a vendor agent. Varuna owns trust, scope, cancellation and the checks afterwards.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::{Engine, Stop, TurnOutcome, describe, prompt, synthetic};
use crate::config::Mode;
use crate::extend::builtin;
use crate::permissions::Approval;
use crate::protocol::*;
use crate::session::CostRecord;
use crate::tools::{Subject, Tool, ToolCtx, ToolOutput};
use crate::verify::{Status, verdict};
use crate::workspace::Workspace;
use crate::{BackendErrorKind, Error, Result, backends};

const TASK_TIMEOUT: Duration = Duration::from_secs(60 * 60);

impl Engine {
    pub(super) async fn agent_turn(
        &mut self,
        id: &str,
        input: &str,
        cancel: &CancellationToken,
    ) -> Result<TurnOutcome> {
        if !self.trusted {
            return Err(Error::Trust(format!(
                "{id} loads this project's own hooks and MCP servers. Run `varuna trust` here first if you trust it"
            )));
        }
        let agent = installed(id)?;
        self.push_user(input, "user")?;
        self.route(Role::Edit, id, "default")?;
        let access = self.agent_access(id, cancel).await?;

        let mut objective = input.to_string();
        let mut inputs = if self.agent_sessions.contains_key(id) {
            Vec::new()
        } else {
            skill_texts(input)
        };
        let mut failures = 0;
        loop {
            if access == DelegateAccess::WorkspaceWrite {
                self.ensure_checkpoint(input).await?;
            }
            let call = ToolCall {
                id: format!("agent_{}", uuid::Uuid::new_v4().simple()),
                name: "agent".into(),
                arguments: json!({"agent": id, "objective": objective, "access": access}),
            };
            self.session.emit_call(&call)?;
            let (sender, mut session_ids) = tokio::sync::mpsc::unbounded_channel();
            let task = Delegation {
                objective: objective.clone(),
                inputs: std::mem::take(&mut inputs),
                scope: Vec::new(),
                workdir: self.workspace.root().to_path_buf(),
                access,
                timeout: TASK_TIMEOUT,
                model: None,
                resume: self.agent_sessions.get(id).cloned(),
                started: Some(sender),
            };
            let started = std::time::Instant::now();
            let mut run = agent.run(task, self.live.clone(), cancel.clone());
            let result = loop {
                tokio::select! {
                    result = &mut run => break result,
                    // Saved right away, so a crash does not lose the vendor's conversation.
                    Some(reference) = session_ids.recv() => {
                        self.session.append("delegation", json!({"agent": id, "status": "running", "session_ref": reference}))?;
                    }
                }
            };
            drop(run);
            let result = match result {
                Ok(result) => result,
                Err(error) => {
                    self.session.record_result(&synthetic(
                        &call.id,
                        Outcome::Error,
                        error.to_string(),
                    ))?;
                    return Err(error);
                }
            };
            self.session.record_result(&synthetic(
                &call.id,
                outcome(result.status),
                result.summary.clone(),
            ))?;
            self.session.append("delegation", json!({
                "agent": id, "status": result.status, "session_ref": result.session_ref, "trace": result.trace_path,
            }))?;
            self.bill_agent(id, result.usage.unwrap_or_default(), started.elapsed())?;
            if let Some(reference) = &result.session_ref {
                self.agent_sessions.insert(id.into(), reference.clone());
            }
            // Kept so a later switch to a model backend knows what happened.
            self.session.append(
                "assistant_message",
                json!({"text": result.summary, "calls": [], "native": null}),
            )?;
            self.messages.push(Message::Assistant {
                text: result.summary.clone(),
                calls: Vec::new(),
                native: None,
            });

            let text = result.summary;
            match result.status {
                DelegateStatus::Completed => {}
                DelegateStatus::Cancelled => return Err(Error::Cancelled),
                DelegateStatus::Failed | DelegateStatus::TimedOut => {
                    return self
                        .finish(Stop::AgentFailed, text, Status::Inconclusive)
                        .await;
                }
            }
            let changed = self.changed_this_turn().await;
            if changed.is_empty() && !self.unsnapshotted {
                return Ok(TurnOutcome {
                    stop: Stop::Done,
                    text,
                    changed,
                    checks: Status::Skipped,
                });
            }
            let mut evidence = self.check_edit(&changed, cancel).await;
            if verdict(&evidence) != Status::Failed {
                evidence.extend(self.check_tests(&changed, cancel).await);
            }
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let note = describe(&evidence);
            self.record_checks(None, &note, &evidence)?;
            let checks = verdict(&evidence);
            failures += u32::from(checks == Status::Failed);
            if checks != Status::Failed || failures >= self.config.escalate_after.max(1) {
                let stop = if checks == Status::Failed {
                    Stop::VerifyFailed
                } else {
                    Stop::Done
                };
                return self.finish(stop, text, checks).await;
            }
            objective = format!(
                "The checks failed after your change. Fix the cause. If a failure existed before your change, say so and stop.\n\n{note}"
            );
            self.push_user(&objective, "verify")?;
        }
    }

    pub(super) fn bill_agent(&mut self, id: &str, usage: Usage, elapsed: Duration) -> Result<()> {
        self.session.record_cost(&CostRecord {
            backend: id.into(),
            usage,
            latency_ms: elapsed.as_millis() as u64,
            cost_usd: None,
            billing: "subscription".into(),
        })?;
        Ok(())
    }

    /// A vendor agent cannot stop and ask, so the question comes once, before it starts.
    async fn agent_access(
        &mut self,
        id: &str,
        cancel: &CancellationToken,
    ) -> Result<DelegateAccess> {
        let rule = format!("agent({id})");
        let allow = &self.policy.rules.allow;
        let allowed = self.agents_allowed.contains(id)
            || allow.contains(&rule)
            || allow.iter().any(|r| r == "agent");
        match self.policy.mode {
            _ if self.policy.plan_pending => {
                self.live
                    .notice("No plan is approved yet, so the agent can only read.");
                Ok(DelegateAccess::ReadOnly)
            }
            Mode::Plan => Ok(DelegateAccess::ReadOnly),
            Mode::AcceptEdits => Ok(DelegateAccess::WorkspaceWrite),
            Mode::Ask if allowed => Ok(DelegateAccess::WorkspaceWrite),
            Mode::Ask => {
                let call = ToolCall {
                    id: rule.clone(),
                    name: "agent".into(),
                    arguments: json!({"agent": id}),
                };
                let reason = format!(
                    "{id} wants to edit files and run build commands in {}",
                    self.workspace.root().display()
                );
                let approval = tokio::select! {
                    () = cancel.cancelled() => return Err(Error::Cancelled),
                    approval = self.approver.approve(&call, &reason, &rule) => approval,
                };
                self.session.append(
                    "permission",
                    json!({"call_id": rule, "decision": format!("{approval:?}"), "reason": reason}),
                )?;
                match approval {
                    Approval::Once => Ok(DelegateAccess::WorkspaceWrite),
                    Approval::Session(_) => {
                        self.agents_allowed.insert(id.into());
                        Ok(DelegateAccess::WorkspaceWrite)
                    }
                    Approval::Deny(_) => {
                        self.live.notice(format!("{id} will only read this time."));
                        Ok(DelegateAccess::ReadOnly)
                    }
                }
            }
        }
    }
}

pub(super) fn installed(id: &str) -> Result<Arc<dyn AgentBackend>> {
    let agent = backends::agent(id)
        .ok_or_else(|| Error::Config(format!("there is no agent called '{id}'")))?;
    if agent.available() {
        return Ok(agent);
    }
    Err(Error::backend(
        id,
        BackendErrorKind::Unavailable,
        format!("`{id}` is not installed or not on PATH"),
    ))
}

/// Vendor agents cannot call Varuna's skill tool, so the matching built-in lessons travel with the task.
fn skill_texts(objective: &str) -> Vec<String> {
    let wanted = prompt::skills_for(objective);
    builtin::SKILLS
        .iter()
        .filter(|(name, _)| wanted.contains(name))
        .map(|(name, text)| format!("Follow these {name} rules for this task:\n{text}"))
        .collect()
}

fn outcome(status: DelegateStatus) -> Outcome {
    match status {
        DelegateStatus::Completed => Outcome::Success,
        DelegateStatus::Cancelled => Outcome::Cancelled,
        DelegateStatus::Failed | DelegateStatus::TimedOut => Outcome::Error,
    }
}

/// Lets a model hand a self-contained task to a vendor agent.
pub(super) struct AgentTool;

#[async_trait]
impl Tool for AgentTool {
    fn spec(&self) -> ToolSpec {
        let names: Vec<String> = backends::agents()
            .iter()
            .filter(|a| a.available())
            .map(|a| a.id().into())
            .collect();
        ToolSpec {
            name: "agent".into(),
            description: "Hand a self-contained task to another coding agent and get its final report. It cannot see this \
                conversation: put every fact it needs in `objective`. Use read_only for research and second opinions."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "agent": {"type": "string", "enum": names},
                    "objective": {"type": "string"},
                    "access": {"type": "string", "enum": ["read_only", "workspace_write"]}
                },
                "required": ["agent", "objective"]
            }),
        }
    }

    fn subjects(&self, args: &Value, _workspace: &Workspace) -> Result<Vec<Subject>> {
        let id = args
            .get("agent")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::tool("agent needs an `agent` name."))?;
        if args
            .get("objective")
            .and_then(Value::as_str)
            .is_none_or(|o| o.trim().is_empty())
        {
            return Err(Error::tool("agent needs an `objective`."));
        }
        installed(id).map_err(|e| Error::tool(e.to_string()))?;
        Ok(vec![Subject::External(format!("agent({id})"))])
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput> {
        let id = args["agent"].as_str().unwrap_or_default();
        let objective = args["objective"].as_str().unwrap_or_default().to_string();
        let write = args.get("access").and_then(Value::as_str) == Some("workspace_write");
        let task = Delegation {
            inputs: skill_texts(&objective),
            objective,
            scope: Vec::new(),
            workdir: ctx.workspace.root().to_path_buf(),
            access: if write {
                DelegateAccess::WorkspaceWrite
            } else {
                DelegateAccess::ReadOnly
            },
            timeout: TASK_TIMEOUT,
            model: None,
            resume: None,
            started: None,
        };
        let result = installed(id)?
            .run(task, ctx.live.for_agent(id), ctx.cancel.clone())
            .await?;
        Ok(ToolOutput {
            content: result.summary,
            data: json!({"status": result.status, "trace": result.trace_path, "usage": result.usage}),
            is_error: result.status != DelegateStatus::Completed,
            diff: None,
        })
    }
}
