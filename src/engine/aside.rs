//! A side question about the chat, `/btw`. Whoever leads the chat answers it from what was said so far, and
//! neither the question nor the answer becomes a part of it, so it works while a turn runs. After opencode,
//! `packages/cli-rs/crates/tui/src/plugins/btw.rs`.

use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use super::delegate::{installed, still_trusted};
use super::model::{Reply, room_for_reply, stream_reply};
use super::purse::Purse;
use super::router::{Router, Target};
use super::team::{Gate, Work};
use super::{Engine, MAX_CHAT, close_dangling, context, media, push_user, rebuild};
use crate::backends::{self, split};
use crate::files::Files;
use crate::protocol::*;
use crate::session::back::Now;
use crate::session::{CostRecord, SessionStore};
use crate::vcs::forge::untrusted;
use crate::workspace::Workspace;
use crate::{Error, Result};

const ASK: &str = "The user is asking a quick side question about the conversation so far. \
    Answer directly and concisely in markdown from what you already know. \
    Do not call any tools and do not take any actions.";
/// It is a quick question.
const TIMEOUT: Duration = Duration::from_secs(300);

/// What it takes to answer, apart from the engine, which may be at work.
#[derive(Clone)]
pub struct Aside {
    workspace: Workspace,
    store: SessionStore,
    /// The question can have pictures too.
    files: Files,
    session: String,
    router: Router,
    trusted: bool,
    /// The same instructions and tools as in the chat, because the provider keeps what begins the same.
    system: Vec<String>,
    tools: Vec<ToolSpec>,
    overhead: usize,
    purse: Purse,
    gate: Gate,
}

impl Engine {
    pub fn aside(&self) -> Aside {
        Aside {
            workspace: self.workspace.clone(),
            store: self.session.store().clone(),
            files: self.files.clone(),
            session: self.session.id().into(),
            router: self.router.clone(),
            trusted: self.trusted,
            system: self.prompt.with_note(""),
            tools: self.registry.specs(),
            overhead: self.overhead,
            purse: self.purse.clone(),
            gate: self.gate(),
        }
    }

    /// Writes down what side questions have cost since the last turn.
    pub(super) fn settle_aside(&mut self) -> Result<()> {
        self.record_owed()
    }
}

impl Aside {
    pub async fn answer(mut self, question: &str, cancel: &CancellationToken) -> Result<String> {
        // From the file, because the engine changes what it has in memory while it works.
        let events = self.store.read(&self.session)?;
        let mut messages = rebuild(&Now::of(&events).events);
        if messages.is_empty() {
            return Err(Error::Other(
                "a side question is about the chat, and nothing was said yet".into(),
            ));
        }
        // Calls that run now have no result yet.
        close_dangling(&mut messages);
        let attached = media::named_in(question, &self.files, &self.store)?;
        let enclosed = media::enclosed(&attached, question, &self.store);
        let question = |place| {
            let files = media::attached_lines(&attached, None, place);
            format!("{ASK}\n\n{question}{files}")
        };
        let answer = match self.router.main().clone() {
            Target::Model(_) => {
                let question = question(None);
                let files = attached.into_iter().map(|(_, file)| file).collect();
                self.ask_model(messages, &question, files, cancel).await?
            }
            Target::Agent(name) => {
                let question = question(Some(&self.store));
                self.ask_agent(&name, &messages, question, enclosed, cancel)
                    .await?
            }
        };
        match answer.trim() {
            "" => Err(Error::Other(
                "there was no answer. It may take looking at something, so ask it in the chat"
                    .into(),
            )),
            answer => Ok(answer.into()),
        }
    }

    async fn ask_model(
        &mut self,
        mut messages: Vec<Message>,
        question: &str,
        files: Vec<Attachment>,
        cancel: &CancellationToken,
    ) -> Result<String> {
        let ready = cancel.run_until_cancelled(self.router.for_role(Role::Edit));
        let (spec, backend) = ready.await.ok_or(Error::Cancelled)??;
        let caps = backend.capabilities();
        let window = caps.context_window as usize;
        if self.overhead + context::estimate(&messages) > window / 4 * 3 {
            // As many bytes as fit into half of it.
            let chat = context::transcript(&messages, window * 2);
            messages.clear();
            push_user(&mut messages, &untrusted("chat", &chat), Vec::new());
        }
        push_user(&mut messages, question, files.clone());
        let load = |one: &Attachment| self.store.media(one);
        // What does not go along is named in its place, and the answer says so.
        let (media, _) = media::gather(&mut messages, &files, backend.takes(), usize::MAX, load);
        let size = self.overhead + context::estimate(&messages);
        let request = Request {
            system: self.system.clone(),
            messages,
            media,
            tools: self.tools.clone(),
            max_tokens: room_for_reply(&caps, 0, size),
        };
        let mut reply = Reply::default();
        let started = Instant::now();
        let stop = stream_reply(
            backend.provider(),
            backend.stream(request),
            &LiveSink::null(),
            cancel,
            &mut reply,
        )
        .await;
        if stop.is_ok() || reply.usage != Usage::default() {
            let took = started.elapsed();
            self.owe(backends::request_cost(
                &spec,
                backend.as_ref(),
                reply.usage,
                took,
            ));
        }
        stop?;
        Ok(reply.text)
    }

    /// A new one that only reads, so the vendor's side of the chat stays as it is.
    async fn ask_agent(
        &self,
        name: &str,
        messages: &[Message],
        question: String,
        enclosed: Vec<Enclosed>,
        cancel: &CancellationToken,
    ) -> Result<String> {
        let (id, model) = split(name);
        if !self.trusted {
            return Err(Error::Trust(format!(
                "{id} loads this project's own hooks and MCP servers"
            )));
        }
        still_trusted(&self.workspace)?;
        let agent = installed(id)?;
        self.gate
            .may_start(&[name.to_owned()], Work::Reading, cancel)
            .await?;
        let chat = context::transcript(messages, MAX_CHAT);
        let task = Delegation {
            objective: question,
            inputs: vec![format!("The conversation:\n{}", untrusted("chat", &chat))],
            scope: Vec::new(),
            deny: self.gate.consent.policy.rules.deny.clone(),
            workdir: self.workspace.root().to_path_buf(),
            access: DelegateAccess::ReadOnly,
            timeout: TIMEOUT,
            model: model.map(String::from),
            resume: None,
            started: None,
            tools: None,
            consent: None,
            messages: None,
            enclosed,
            has_seen: false,
        };
        let started = Instant::now();
        let done = agent.run(task, LiveSink::null(), cancel.clone()).await?;
        let usage = done.usage.unwrap_or_default();
        self.owe(backends::agent_cost(name, usage, started.elapsed()));
        match done.status {
            DelegateStatus::Completed => Ok(done.summary),
            DelegateStatus::Cancelled => Err(Error::Cancelled),
            _ => Err(Error::Other(format!("{id}: {}", done.reason()))),
        }
    }

    /// The session gets it from the engine, which alone writes to it.
    fn owe(&self, cost: CostRecord) {
        self.purse.pay(&cost, &self.gate.consent.live);
        self.purse.owe(cost);
    }
}

#[cfg(test)]
#[path = "aside_tests.rs"]
mod tests;
