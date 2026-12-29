//! Whole tasks handed to a vendor agent. Varuna owns trust, scope, cancellation and the checks afterwards.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;
use tokio_util::sync::CancellationToken;

use super::spoken::Spoken;
use super::team::{LeadServer, Note};
use super::{Engine, Stop, TurnOutcome, media, prompt, synthetic};
use crate::backends::agent::with_access;
use crate::backends::split;
use crate::extend::builtin;
#[cfg(not(test))]
use crate::permissions::trust;
use crate::permissions::{self, checkpoint};
use crate::protocol::*;
use crate::verify::{Status, verdict};
use crate::workspace::Workspace;
use crate::{BackendErrorKind, Error, Result, backends};

pub(super) const TASK_TIMEOUT: Duration = Duration::from_secs(60 * 60);
/// What claude says when it is to go on with a conversation it does not have. Codex's driver says it by
/// `DelegationResult::lost`.
const LOST: &str = "No conversation found";

/// Without it an agent takes its missing write access for a fault and looks for a way around it.
const PLAN_ONLY: &str = "The user wants a plan, not a change, and you can only read. Look at the code, then answer with a short numbered plan: what changes in which file, and how it will be checked. Do not try to edit and do not ask other agents to.";

/// What the agent that leads a turn is to do.
#[derive(Clone, Copy)]
pub(super) struct Order<'a> {
    /// Such as `claude:opus`.
    pub agent: &'a str,
    /// As the user wrote it, for the chat.
    pub message: &'a str,
    /// The same for the agent, without its own name.
    pub task: &'a str,
    /// Why it is this agent.
    pub trigger: &'a str,
}

impl Engine {
    pub(super) fn may_start(&self, id: &str) -> Result<()> {
        if !self.trusted {
            return Err(Error::Trust(format!(
                "{id} loads this project's own hooks and MCP servers. Run `varuna trust` here first if you trust it"
            )));
        }
        still_trusted(&self.workspace)
    }
}

impl Engine {
    /// The agent works on the task until its checks pass or it had all its tries.
    pub(super) async fn work_of(
        &mut self,
        agent: Arc<dyn AgentBackend>,
        order: Order<'_>,
        cancel: &CancellationToken,
    ) -> Result<TurnOutcome> {
        let Order {
            agent: name,
            message,
            task,
            trigger,
        } = order;
        let (id, model) = split(name);
        let mut inputs: Vec<String> = self.chat_since(Some(id)).into_iter().collect();
        let (mut skills, new) = self.skills_for(id);
        inputs.extend(skill_texts(&new));
        self.show_skills(id, &new);
        skills.extend(new.into_iter().map(String::from));
        skills.extend(prompt::typed_skill(&self.goal).0.map(String::from));
        if self.policy.only_reads() {
            inputs.push(PLAN_ONLY.into());
        }
        // For when the vendor has lost its side of the conversation.
        let whole: Vec<String> = self.chat_since(None).into_iter().collect();
        // Before the message takes them.
        let enclosed = media::enclosed(&self.attached, task, self.session.store());
        let mut has_seen = false;
        self.push_user(message, "user")?;
        let asks = agent.asks().await;
        let reader = agent.takes_messages().then(|| self.reader(true));
        self.route(Role::Edit, name, trigger)?;
        let gate = self.gate();
        let access = gate.lead_access(name, asks != Asks::No, cancel).await;
        self.record_decided()?;
        let mut access = access?;

        let mut objective = task.to_string();
        let mut failures = 0;
        loop {
            self.reports.close(&mut self.session)?;
            self.reports.lead = Spoken::default();
            // Without it the agent works alone, which is no reason to fail.
            let mut lead = self
                .serve_lead(access, asks == Asks::Tool)
                .inspect_err(|e| {
                    self.live
                        .notice(format!("{id} cannot ask you or start other agents: {e}"))
                })
                .ok();
            if access == DelegateAccess::Ask && asks == Asks::Tool && lead.is_none() {
                access = DelegateAccess::ReadOnly;
            }
            if access != DelegateAccess::ReadOnly {
                self.ensure_checkpoint(message).await?;
                self.keep_copies().await;
                self.ran_commands = true;
            }
            let call = ToolCall {
                id: format!("agent_{}", uuid::Uuid::new_v4().simple()),
                name: "agent".into(),
                arguments: json!({"agent": name, "objective": objective, "access": access}),
            };
            self.session.emit_call(&call)?;
            let (sender, mut session_ids) = unbounded_channel();
            let (read, mut messages) = unbounded_channel();
            // Its answer about old failures decides whose they are, so nothing else may come in between.
            let reader = reader.as_ref().filter(|_| !self.old.is_open());
            let inbox = reader.map(|reader| reader.inbox(read));
            let task = Delegation {
                objective: objective.clone(),
                inputs: std::mem::take(&mut inputs),
                scope: Vec::new(),
                deny: self.policy.rules.deny.clone(),
                workdir: self.workspace.root().to_path_buf(),
                access,
                timeout: TASK_TIMEOUT,
                model: model.map(String::from),
                resume: self.agent_sessions.get(id).cloned(),
                started: Some(sender),
                tools: lead.as_ref().map(|lead| lead.offered.clone()),
                consent: (asks == Asks::Itself).then(|| with_access(self.consent(), access)),
                messages: inbox,
                enclosed: enclosed.clone(),
                has_seen,
            };
            has_seen = true;
            let writes = access == DelegateAccess::WorkspaceWrite;
            let _bound = (access != DelegateAccess::Ask).then(|| self.policy.bind(writes));
            let started = std::time::Instant::now();
            let live = self.reports.listen(&self.live);
            let mut run = agent.run(task, live.clone(), cancel.clone());
            let result = loop {
                tokio::select! {
                    // The agent goes on only when all it has said so far is recorded: what it changes after
                    // a message of the user belongs to that message.
                    biased;
                    // Saved right away, so a crash does not lose the vendor's conversation.
                    Some(reference) = session_ids.recv() => {
                        self.session.append("delegation", json!({"agent": id, "status": "running", "session_ref": reference}))?;
                    }
                    Some(message) = messages.recv() => self.interrupted(&message).await?,
                    Some(note) = noted(&mut lead) => self.note(note)?,
                    Some(decided) = self.decided.recv() => {
                        self.session.append("permission", decided)?;
                    }
                    Some(report) = self.reports.next() => self.reports.write(&report, &mut self.session)?,
                    result = &mut run => break result,
                }
            };
            drop(run);
            while let Ok(message) = messages.try_recv() {
                self.interrupted(&message).await?;
            }
            if let Some(lead) = lead {
                for note in lead.close().await {
                    self.note(note)?;
                }
            }
            self.record_decided()?;
            let undone = match access {
                DelegateAccess::ReadOnly => None,
                _ => self.put_back_refused(id).await?,
            };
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
            self.unanswered.clear();
            self.session.record_result(&synthetic(
                &call.id,
                outcome(result.status),
                result.summary.clone(),
            ))?;
            // Another account, or cleaned up by the vendor. Everything is told again, once.
            if result.status == DelegateStatus::Failed
                && (result.lost || result.summary.contains(LOST))
                && self.agent_sessions.remove(id).is_some()
            {
                inputs.clone_from(&whole);
                inputs.extend(skill_texts(&skills));
                has_seen = false;
                continue;
            }
            self.session.append("delegation", json!({
                "agent": id, "status": result.status, "session_ref": result.session_ref, "trace": result.trace_path,
                "skills": skills,
            }))?;
            self.agent_skills.insert(id.into(), skills.clone());
            self.bill_agent(name, result.usage.unwrap_or_default(), started.elapsed())?;
            if let Some(reference) = &result.session_ref {
                self.agent_sessions.insert(id.into(), reference.clone());
            }
            if let Some(answer) = self.reports.lead.rest(&result.summary) {
                // Of work that did not end well, the reason follows below.
                let is_answer = result.status == DelegateStatus::Completed;
                let said = if is_answer { &result.summary } else { "" };
                let shown = self.reports.lead.end(said);
                self.push_answer(&answer, &shown)?;
            }
            self.agents_seen.insert(id.into(), self.messages.len());
            if let Some(undone) = undone {
                // The agent believes that its change is there. So does everyone who reads its answer.
                self.push_user(&undone, "rules")?;
                inputs.push(undone);
            }

            // What the agent said before is on screen already, so only the reason follows.
            let why = result.reason().to_owned();
            let text = result.summary;
            match result.status {
                DelegateStatus::Completed => {}
                DelegateStatus::Cancelled => return Err(Error::Cancelled),
                DelegateStatus::Failed
                | DelegateStatus::TimedOut
                | DelegateStatus::OverBudget
                | DelegateStatus::Unreachable => {
                    live.send(LiveEvent::Error { message: why });
                    return self
                        .finish(Stop::AgentFailed, text, Status::Inconclusive)
                        .await;
                }
            }
            if self.old.is_open() {
                if !self.went_on().await {
                    return self.finish(Stop::Done, text, Status::Skipped).await;
                }
                self.take_old().await;
                failures += 1;
            }
            let changed = self.changed_this_turn().await;
            if changed.is_empty() && !self.unsnapshotted {
                return Ok(TurnOutcome {
                    stop: Stop::Done,
                    text,
                    changed,
                    checks: Status::Skipped,
                    unclear: false,
                    uncovered: Vec::new(),
                });
            }
            let evidence = self.check_all(&changed, cancel).await?;
            let checks = verdict(&evidence);
            failures += u32::from(checks == Status::Failed);
            if checks != Status::Failed
                && self.ran_commands
                && let Some(question) = self.ask_about_old(&text, checks).await?
            {
                objective = question;
                still_trusted(&self.workspace)?;
                continue;
            }
            if checks != Status::Failed || failures >= self.config.escalate_after.max(1) {
                let stop = if checks == Status::Failed {
                    Stop::VerifyFailed
                } else {
                    Stop::Done
                };
                return self.finish(stop, text, checks).await;
            }
            objective = self.repair(&evidence);
            self.push_user(&objective, "verify")?;
            still_trusted(&self.workspace)?;
        }
    }

    /// An agent is not asked before each change, so what it did against a deny rule goes back here.
    /// Returns what the user, and whoever works on this next, has to know.
    pub(super) async fn put_back_refused(&mut self, who: &str) -> Result<Option<String>> {
        self.tested = None;
        let changed = self.changed_this_turn().await;
        let rules = &self.policy.rules;
        let Some((before, kept)) = self.checkpoint.clone().zip(self.tested.clone()) else {
            if !rules.deny.is_empty() {
                self.live.notice(format!(
                    "Without an undo point nothing shows whether {who} kept to your deny rules: {}",
                    rules.deny.join(", ")
                ));
            }
            return Ok(None);
        };
        let refused = permissions::refused(rules, &changed, &self.workspace);
        if refused.is_empty() {
            return Ok(None);
        }
        let kept = kept.get(..12).unwrap_or(&kept);
        let reasons: Vec<&str> = refused.iter().map(|(_, why)| why.as_str()).collect();
        let paths: Vec<_> = refused.iter().map(|(path, _)| path.clone()).collect();
        let back = checkpoint::restore_only(&self.workspace, &before, &paths).await;
        let name = |path: &PathBuf| self.workspace.relative(path).display().to_string();
        let root = self.workspace.root();
        // One that no snapshot has stays as it is.
        let is_back = |path: &&PathBuf| {
            let mut files = back.iter().flatten();
            files.any(|file| root.join(file) == **path)
        };
        let (done, stays): (Vec<&PathBuf>, Vec<&PathBuf>) = paths.iter().partition(is_back);
        let said = match &back {
            Err(error) => format!(". They could NOT be put back ({error})"),
            Ok(_) if done.is_empty() => String::new(),
            Ok(_) if stays.is_empty() => ". They were put back".to_owned(),
            Ok(_) => ". Some were put back".to_owned(),
        };
        let mut text = format!(
            "{who} changed files that a rule protects{said}:\n- {}",
            reasons.join("\n- ")
        );
        if back.is_ok() && !stays.is_empty() {
            let stays: Vec<String> = stays.iter().map(|path| name(path)).collect();
            let stays = stays.join(", ");
            text += &format!("\nNOT put back, because there is no copy from before: {stays}");
        }
        let kept_one = if back.is_ok() {
            done.first().copied()
        } else {
            paths.first()
        };
        if let Some(example) = kept_one.map(name) {
            text += &format!(
                "\nIts version is kept. To see it: git --git-dir=.varuna/checkpoints show \"{kept}:{example}\""
            );
        }
        let is_restored = back.is_ok() && stays.is_empty();
        self.session.append(
            "changes_refused",
            json!({"agent": who, "files": paths, "restored": is_restored, "kept": kept}),
        )?;
        self.live.notice(text.clone());
        Ok(Some(text))
    }

    /// The skills this agent's conversation has already, and those that the user's message calls for on top.
    pub(super) fn skills_for(&self, id: &str) -> (BTreeSet<String>, Vec<&'static str>) {
        let mut known = self.agent_skills.get(id).cloned().unwrap_or_default();
        let mut new = prompt::skills_for(&self.goal);
        // One that starts anew has lost them, and they are for the whole chat.
        if !self.agent_sessions.contains_key(id) {
            let lost = std::mem::take(&mut known);
            let all = builtin::SKILLS.iter().map(|(name, _)| *name);
            let lost = all.filter(|name| lost.contains(*name) && !new.contains(name));
            new = lost.chain(new.iter().copied()).collect();
        }
        new.retain(|name| !known.contains(*name));
        (known, new)
    }

    pub(super) fn show_skills(&self, who: &str, names: &[&str]) {
        if !names.is_empty() {
            self.live.notice(format!("{who} uses {}", names.join(", ")));
        }
    }

    pub(super) fn bill_agent(&mut self, id: &str, usage: Usage, elapsed: Duration) -> Result<()> {
        let cost = backends::agent_cost(id, usage, elapsed);
        self.session.record_cost(&cost)
    }
}

/// Asked before every start, because a turn can change a file that starts programs.
pub(super) fn still_trusted(workspace: &Workspace) -> Result<()> {
    // Tests must not read the list of whoever runs them.
    #[cfg(test)]
    let outdated = |workspace: &Workspace| workspace.state_dir().join("outdated").exists();
    #[cfg(not(test))]
    let outdated = trust::is_outdated;
    if outdated(workspace) {
        return Err(Error::Trust(
            "its hooks, MCP servers, settings or a script they start changed since you trusted it, so no agent is started now. Look at the change, then run `varuna trust` here".into(),
        ));
    }
    Ok(())
}

async fn noted(lead: &mut Option<LeadServer>) -> Option<Note> {
    lead.as_mut()?.notes.recv().await
}

pub(crate) fn installed(id: &str) -> Result<Arc<dyn AgentBackend>> {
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

pub(super) fn skill_texts(names: impl IntoIterator<Item: AsRef<str>>) -> Vec<String> {
    let text = |name: &str| builtin::SKILLS.iter().find(|(known, _)| *known == name);
    names
        .into_iter()
        .filter_map(|name| text(name.as_ref()))
        .map(|(name, text)| {
            format!("Follow these {name} rules where they fit, now and later in this conversation:\n{text}")
        })
        .collect()
}

fn outcome(status: DelegateStatus) -> Outcome {
    match status {
        DelegateStatus::Completed => Outcome::Success,
        DelegateStatus::Cancelled => Outcome::Cancelled,
        DelegateStatus::Failed
        | DelegateStatus::TimedOut
        | DelegateStatus::OverBudget
        | DelegateStatus::Unreachable => Outcome::Error,
    }
}
