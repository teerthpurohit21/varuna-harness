//! The one tool pipeline: emit, check, approve, snapshot, run, record. Nothing escapes it as a panic or an
//! unanswered call; only a broken session store is an `Err`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures::future::join_all;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::{Engine, synthetic, team};
use crate::extend::hooks::HookVerdict;
use crate::permissions::{Decision, Request};
use crate::protocol::{Attachment, LiveEvent, Outcome, ToolCall, ToolResult};
use crate::tools::{Subject, Tool, ToolCtx, ToolOutput, ask};
use crate::{Error, Result};

/// How long a cancelled tool gets to clean up its children before it is dropped.
const CANCEL_GRACE: Duration = Duration::from_secs(5);

struct Ready {
    call: ToolCall,
    tool: Arc<dyn Tool>,
    /// What was approved.
    subjects: Vec<Subject>,
}

/// One answered call and the files it wrote.
pub(super) struct Answer {
    pub result: ToolResult,
    pub wrote: Vec<PathBuf>,
}

impl Engine {
    /// Answers every call, in order. Neighbouring read-only calls run together.
    pub(super) async fn run_calls(
        &mut self,
        calls: &[ToolCall],
        goal: &str,
        cancel: &CancellationToken,
    ) -> Result<Vec<Answer>> {
        let mut answers = Vec::with_capacity(calls.len());
        let mut index = 0;
        while index < calls.len() {
            let is_read =
                |call: &ToolCall| self.registry.get(&call.name).is_some_and(|t| t.read_only());
            let run = calls[index..]
                .iter()
                .take_while(|c| is_read(c))
                .count()
                .max(1);
            let batch = &calls[index..index + run];
            index += run;

            let mut slots = Vec::with_capacity(batch.len());
            for call in batch {
                slots.push(self.prepare(call, goal, cancel).await?);
            }
            let work = slots.into_iter().map(|slot| async {
                match slot {
                    Ok(ready) => self.execute(ready, cancel).await,
                    Err(result) => Answer {
                        result,
                        wrote: Vec::new(),
                    },
                }
            });
            let finished = join_all(work).await;
            // What helpers of a call asked meanwhile.
            self.record_decided()?;
            for mut answer in finished {
                self.wrote.extend(answer.wrote.iter().cloned());
                self.session.record_result(&answer.result)?;
                if let Some(call) = batch.iter().find(|c| c.id == answer.result.call_id) {
                    // The tool has run, so its result stays whatever the user stops now.
                    let extra = tokio::select! {
                        biased;
                        () = cancel.cancelled() => None,
                        extra = self.hooks.post_tool(self.session.id(), call, &answer.result) => extra,
                    };
                    if let Some(extra) = extra {
                        self.add_note(&mut answer.result, &format!("[hook]\n{extra}"))?;
                    }
                }
                if batch.iter().any(|c| c.name == team::NAME) {
                    self.record_team(&answer.result.data)?;
                }
                self.live.send(LiveEvent::ToolEnd {
                    result: answer.result.clone(),
                });
                answers.push(answer);
            }
            self.hooks
                .take_warnings()
                .into_iter()
                .for_each(|warning| self.live.notice(warning));
        }
        Ok(answers)
    }

    /// Everything before execution. The outer `Err` is a broken store; the inner one is a finished answer.
    async fn prepare(
        &mut self,
        call: &ToolCall,
        goal: &str,
        cancel: &CancellationToken,
    ) -> Result<Result<Ready, ToolResult>> {
        self.session.emit_call(call)?;
        self.live.send(LiveEvent::ToolStart { call: call.clone() });
        // An answer without running a tool; mostly refusals.
        let refuse = |outcome, text: String| Ok(Err(synthetic(&call.id, outcome, text)));

        if cancel.is_cancelled() {
            return refuse(Outcome::Cancelled, "Cancelled before it ran.".into());
        }
        let Some(tool) = self.registry.get(&call.name) else {
            let names: Vec<String> = self.registry.specs().into_iter().map(|s| s.name).collect();
            return refuse(
                Outcome::Error,
                format!(
                    "There is no tool '{}'. Tools: {}",
                    call.name,
                    names.join(", ")
                ),
            );
        };
        if let Some(raw) = call.arguments.get("_malformed") {
            let raw = raw.as_str().map_or_else(|| raw.to_string(), String::from);
            return refuse(
                Outcome::Error,
                format!(
                    "The arguments were not valid JSON, so nothing ran. If they were cut off, send smaller parts. They began: {}",
                    super::prompt::cut(&raw, 300)
                ),
            );
        }
        let subjects = match tool.subjects(&call.arguments, &self.workspace) {
            Ok(subjects) => subjects,
            Err(error) => return refuse(Outcome::Error, error.to_string()),
        };
        if call.name == ask::NAME {
            let (question, options) = match ask::parse(&call.arguments) {
                Ok(parsed) => parsed,
                Err(error) => return refuse(Outcome::Error, error.to_string()),
            };
            let consent = self.consent();
            let answer = tokio::select! {
                biased;
                () = cancel.cancelled() => return refuse(Outcome::Cancelled, "Cancelled while waiting for an answer.".into()),
                answer = consent.question(&question, &options) => answer,
            };
            return match answer {
                Some(answer) => refuse(Outcome::Success, answer),
                None => refuse(Outcome::Error, "Nobody answered. Take the safest reading of the request, and say in your reply what you assumed.".into()),
            };
        }
        // Hooks run first and may only deny; policy and the user still decide after an abstain.
        let verdict = tokio::select! {
            biased;
            () = cancel.cancelled() => return refuse(Outcome::Cancelled, "Cancelled before it ran.".into()),
            verdict = self.hooks.pre_tool(self.session.id(), call) => verdict,
        };
        if let HookVerdict::Deny(reason) = verdict {
            self.log_decision(call, "denied_by_hook", &reason)?;
            return refuse(
                Outcome::Denied,
                format!("A project hook refused this: {reason}"),
            );
        }
        if let Err(why) = self.worth_asking(&tool, call, &subjects, cancel).await {
            return refuse(Outcome::Error, why.to_string());
        }
        let answer = self.may_run(call, &subjects, cancel).await;
        self.record_decided()?;
        match answer {
            Ok(()) => {}
            Err(Error::Cancelled) => {
                return refuse(
                    Outcome::Cancelled,
                    "Cancelled while waiting for approval.".into(),
                );
            }
            Err(Error::Permission(why)) => return refuse(Outcome::Denied, why),
            Err(error) => return refuse(Outcome::Denied, error.to_string()),
        }
        self.ran_commands |= subjects
            .iter()
            .any(|s| matches!(s, Subject::Exec(_) | Subject::External(_)));
        let changes = subjects.iter().any(|s| {
            matches!(
                s,
                Subject::Write(_) | Subject::Exec(_) | Subject::External(_)
            )
        });
        if changes && !tool.read_only() {
            self.ensure_checkpoint(goal).await?;
        }
        Ok(Ok(Ready {
            call: call.clone(),
            tool,
            subjects,
        }))
    }

    /// An error when the user would be asked about a call that comes to nothing even after a yes.
    async fn worth_asking(
        &self,
        tool: &Arc<dyn Tool>,
        call: &ToolCall,
        subjects: &[Subject],
        cancel: &CancellationToken,
    ) -> Result<()> {
        let decision = self.policy.decide(&call.name, subjects, &self.workspace);
        if !matches!(decision, Decision::Ask(_)) {
            return Ok(());
        }
        let (tool, args) = (Arc::clone(tool), call.arguments.clone());
        let ctx = self.tool_ctx(call, cancel);
        let checked = tokio::task::spawn_blocking(move || tool.check(&args, &ctx)).await;
        // If it crashed, `run` crashes too, and that is told there.
        checked.unwrap_or(Ok(()))
    }

    fn tool_ctx(&self, call: &ToolCall, cancel: &CancellationToken) -> ToolCtx {
        ToolCtx {
            workspace: self.workspace.clone(),
            state: self.state.clone(),
            live: self.live.clone(),
            cancel: cancel.clone(),
            call_id: call.id.clone(),
        }
    }

    async fn may_run(
        &self,
        call: &ToolCall,
        subjects: &[Subject],
        cancel: &CancellationToken,
    ) -> Result<()> {
        if call.name == team::NAME {
            return self.gate().call(call, cancel).await;
        }
        let request = Request {
            call,
            subjects,
            more: "",
            says: "",
        };
        let consent = self.consent();
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(Error::Cancelled),
            answer = consent.decide(&request) => answer.map_err(Error::Permission),
        }
    }

    async fn execute(&self, ready: Ready, cancel: &CancellationToken) -> Answer {
        let Ready {
            call,
            tool,
            subjects,
        } = ready;
        // The user can cancel while the approval or the snapshot is still settling.
        if cancel.is_cancelled() {
            return Answer {
                result: synthetic(&call.id, Outcome::Cancelled, "Cancelled before it ran."),
                wrote: Vec::new(),
            };
        }
        // A link may have been put in the way while the user was thinking.
        let now = tool.subjects(&call.arguments, &self.workspace);
        if !now.is_ok_and(|now| now == subjects) {
            return Answer {
                result: synthetic(
                    &call.id,
                    Outcome::Error,
                    "Nothing ran: the path leads somewhere else now than when it was approved. Look at it again, then repeat the call.",
                ),
                wrote: Vec::new(),
            };
        }
        let ctx = self.tool_ctx(&call, cancel);
        let args = call.arguments.clone();
        // Its own task, so a panic in a tool becomes an answer instead of ending the session.
        let mut task = tokio::spawn(async move { tool.run(args, &ctx).await });
        let joined = tokio::select! {
            biased;
            joined = &mut task => Some(joined),
            () = async { cancel.cancelled().await; tokio::time::sleep(CANCEL_GRACE).await } => {
                task.abort();
                None
            }
        };
        let result = match joined {
            Some(Ok(Ok(mut output))) => {
                let kept = output.pictures.iter().map(|p| self.session.put_picture(p));
                let kept = kept.collect::<Result<_>>().unwrap_or_else(|error| {
                    let note = format!("\n[The picture could not be stored: {error}]");
                    output.content.push_str(&note);
                    Vec::new()
                });
                finished(&call.id, output, kept)
            }
            Some(Ok(Err(Error::Cancelled))) | None => {
                synthetic(&call.id, Outcome::Cancelled, "Cancelled.")
            }
            Some(Ok(Err(error))) => synthetic(&call.id, Outcome::Error, error.to_string()),
            Some(Err(crash)) => synthetic(
                &call.id,
                Outcome::Error,
                format!("The tool crashed. This is a Varuna bug; try another way. ({crash})"),
            ),
        };
        let wrote = if result.outcome == Outcome::Success && result.diff.is_some() {
            let written = |subject| match subject {
                Subject::Write(path) => Some(path),
                _ => None,
            };
            subjects.into_iter().filter_map(written).collect()
        } else {
            Vec::new()
        };
        Answer { result, wrote }
    }

    /// Extra text for the model on a finished result. Logged, so a resumed session reads the same.
    pub(super) fn add_note(&mut self, result: &mut ToolResult, note: &str) -> Result<()> {
        self.session
            .append("note", json!({"call_id": result.call_id, "note": note}))?;
        result.content.push_str(&format!("\n\n{note}"));
        Ok(())
    }

    fn log_decision(&mut self, call: &ToolCall, decision: &str, reason: &str) -> Result<()> {
        self.session.append(
            "permission",
            json!({"call_id": call.id, "decision": decision, "reason": reason}),
        )?;
        Ok(())
    }
}

fn finished(id: &str, output: ToolOutput, attachments: Vec<Attachment>) -> ToolResult {
    let ToolOutput {
        content,
        diff,
        data,
        is_error,
        ..
    } = output;
    let outcome = if is_error {
        Outcome::Error
    } else {
        Outcome::Success
    };
    let content = if content.is_empty() {
        "(no output)".into()
    } else {
        content
    };
    ToolResult {
        call_id: id.into(),
        outcome,
        content,
        diff,
        data,
        attachments,
    }
}
