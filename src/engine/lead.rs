//! Who leads a turn: whoever leads the chat, or the only one that the message names.

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use super::delegate::{Order, installed, still_trusted};
use super::router::{self, Target, is_model};
use super::team::Work;
use super::{Engine, TurnOutcome};
use crate::backends::split;
use crate::protocol::{AgentBackend, Asks};
use crate::swarm::{Job, check_repo};
use crate::vcs::git;
use crate::{Error, Result};

/// The agents that start with a message. Models do not count: they bring no program of their own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Starts {
    Nobody,
    /// Such as `claude:opus`.
    One(String),
    Several,
}

impl Engine {
    /// Which agents `turn` would start with this message.
    pub async fn starts(&self, input: &str) -> Starts {
        match &self.jobs(input).unwrap_or_default()[..] {
            [] => self.leader(),
            [job] if is_model(&job.agent) => Starts::Nobody,
            [job] => Starts::One(job.agent.clone()),
            _ if check_repo(self.workspace.root()).await.is_err() => Starts::Nobody,
            _ => Starts::Several,
        }
    }

    /// Which agent starts when a message names nobody.
    pub fn leader(&self) -> Starts {
        match self.router.main() {
            Target::Model(_) => Starts::Nobody,
            Target::Agent(name) => Starts::One(name.clone()),
        }
    }

    /// Whoever leads this chat leads this turn.
    pub(super) async fn usual_turn(
        &mut self,
        input: &str,
        cancel: &CancellationToken,
    ) -> Result<TurnOutcome> {
        let Target::Agent(name) = self.router.main().clone() else {
            return self.model_turn(input, cancel).await;
        };
        let agent = self.trusted_agent(&name)?;
        let order = Order {
            agent: &name,
            message: input,
            task: input,
            trigger: "default",
        };
        self.work_of(agent, order, cancel).await
    }

    /// The only one that the message names leads this turn. The next one is led as before.
    pub(super) async fn named_turn(
        &mut self,
        input: &str,
        job: &Job,
        cancel: &CancellationToken,
    ) -> Result<TurnOutcome> {
        if is_model(&job.agent) {
            let (gate, names) = (self.gate(), [job.agent.clone()]);
            gate.may_start(&names, Work::Here { asks: true }, cancel)
                .await?;
            self.router.named = Some(job.agent.clone());
            let outcome = self.model_turn(input, cancel).await;
            self.router.named = None;
            return outcome;
        }
        let agent = self.trusted_agent(&job.agent)?;
        if !self.leads(agent.as_ref()).await {
            return self.team_turn(input, vec![job.clone()], cancel).await;
        }
        let order = Order {
            agent: &job.agent,
            message: input,
            task: &job.task,
            trigger: router::NAMED,
        };
        self.work_of(agent, order, cancel).await
    }

    /// Whether an agent that is named alone works on the user's own files, as the agent of a chat does.
    /// One that cannot ask gets a copy instead, where git can make one.
    pub(super) async fn leads(&self, agent: &dyn AgentBackend) -> bool {
        agent.asks().await != Asks::No || !git::is_repo(self.workspace.root()).await
    }

    fn trusted_agent(&self, name: &str) -> Result<Arc<dyn AgentBackend>> {
        let id = split(name).0;
        if !self.trusted {
            return Err(Error::Trust(format!(
                "{id} loads this project's own hooks and MCP servers. Run `varuna trust` here first if you trust it"
            )));
        }
        still_trusted(&self.workspace)?;
        installed(id)
    }
}
