//! A model reached by key or on this computer, doing a whole task with Varuna's own tools.

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use super::purse::Purse;
use super::{Engine, Options, Stop, team};
use crate::config::{Config, Mode};
use crate::permissions::DenyAll;
use crate::protocol::*;
use crate::session::{Event, SessionStore};
use crate::verify::Status;
use crate::workspace::Workspace;
use crate::{Error, Result, auth, backends};
use std::sync::Arc;

pub(super) struct ModelWorker {
    /// `provider/model`.
    spec: String,
    config: Config,
    /// Apart from the user's own sessions, because `undo` and `--resume` act on the newest of those.
    sessions: std::path::PathBuf,
    /// Of the turn that this work is for.
    purse: Purse,
}

impl ModelWorker {
    pub fn new(spec: &str, config: &Config, workspace: &Workspace, purse: Purse) -> Self {
        let config = Config {
            model: Some(spec.into()),
            // The user named this model, so no other one does its work.
            roles: Default::default(),
            require_plan: false,
            ..config.clone()
        };
        Self {
            spec: spec.into(),
            config,
            sessions: workspace.state_dir().join("workers"),
            purse,
        }
    }

    pub(super) async fn work(
        &self,
        mut engine: Engine,
        task: Delegation,
        cancel: &CancellationToken,
    ) -> Result<DelegationResult> {
        // A helper has no helpers.
        engine.registry.remove(team::NAME);
        engine.helper = true;
        engine.purse = self.purse.clone();
        let id = engine.session.id().to_owned();
        if let Some(started) = &task.started {
            let _ = started.send(id.clone());
        }
        let mut prompt = task.objective;
        for input in &task.inputs {
            prompt.push_str("\n\n");
            prompt.push_str(input);
        }
        let earlier = engine.session.events().len();
        // Not `turn`: the task may quote a message that names agents, and must not start them again.
        let done = engine.turn_with(&prompt, Ok(Vec::new()), cancel).await?;
        let status = match done.stop {
            Stop::Done | Stop::VerifyFailed => DelegateStatus::Completed,
            Stop::Cancelled => DelegateStatus::Cancelled,
            // An error, because a failed task is tried again and there is nothing left to pay for that.
            Stop::Budget => {
                return Err(Error::Other(format!(
                    "{} was stopped: this turn has cost more than max_turn_usd allows",
                    self.spec
                )));
            }
            _ => DelegateStatus::Failed,
        };
        let mut summary = done.text;
        if status == DelegateStatus::Failed {
            summary = format!("{} stopped early ({:?}). {summary}", self.spec, done.stop);
        }
        if done.checks == Status::Failed {
            summary.push_str("\n\nThe checks still failed in its own copy of the files.");
        }
        Ok(DelegationResult {
            agent: self.spec.clone(),
            status,
            summary,
            session_ref: Some(id),
            usage: Some(used(&engine.session.events()[earlier..])),
            exit_code: None,
            trace_path: Some(engine.session.path().to_owned()),
        })
    }
}

#[async_trait]
impl AgentBackend for ModelWorker {
    fn id(&self) -> &str {
        &self.spec
    }

    fn family(&self) -> &str {
        self.spec.split('/').next().unwrap_or(&self.spec)
    }

    fn available(&self) -> bool {
        true
    }

    async fn run(
        &self,
        task: Delegation,
        live: LiveSink,
        cancel: CancellationToken,
    ) -> Result<DelegationResult> {
        // Fails here, with what to do about it, when there is no key for the provider.
        backends::model(&self.spec, &self.config).await?;
        let mut config = self.config.clone();
        config.mode = match task.access {
            // It works for another agent, where nobody can be asked.
            DelegateAccess::ReadOnly | DelegateAccess::Ask => Mode::Plan,
            DelegateAccess::WorkspaceWrite => Mode::AcceptEdits,
        };
        let engine = Engine::new(Options {
            workspace: Workspace::at(&task.workdir)?,
            config,
            // Agents are only started in a trusted project.
            trusted: true,
            store: SessionStore::new(&self.sessions, auth::known_secrets()),
            resume: task.resume.clone(),
            // Nobody watches this one closely enough to answer for it.
            approver: Arc::new(DenyAll),
            live,
        })
        .await?;
        self.work(engine, task, &cancel).await
    }
}

fn used(events: &[Event]) -> Usage {
    let records = events.iter().filter(|e| e.kind == "cost_recorded");
    records
        .filter_map(|e| serde_json::from_value::<Usage>(e.payload["usage"].clone()).ok())
        .fold(Usage::default(), |mut sum, usage| {
            sum += usage;
            sum
        })
}
