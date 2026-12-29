//! Making room in a conversation: before the model's window is full, when a provider says that it is too
//! long, and when the user asks for it. A summary takes the place of the older part, and the newest part
//! stays as it is.

use std::collections::HashSet;
use std::path::PathBuf;

use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::context::{self, Kept};
use super::model::Tier;
use super::router::Target;
use super::size::{Density, Measured, Room};
use super::summary::{self, HANDOFF, Writing, price};
use super::{Engine, delegate, is_sign_in, media, prompt, push_user};
use crate::backends::split;
use crate::config::Mode;
use crate::protocol::*;
use crate::session::CostRecord;
use crate::{BackendErrorKind, Error, Result};

pub(super) const SHORTENING: &str = "shortening the conversation";

/// What came of `/compact`.
#[derive(Debug, PartialEq, Eq)]
pub enum Compacted {
    Done,
    /// All of it would stay as it is.
    Nothing,
    /// This agent keeps a conversation of its own and does it by itself.
    Alone(String),
}

impl Engine {
    /// Make room before the next request, if it needs any. `force`: the provider has just said that the
    /// conversation is too long, so our count of it was too low.
    pub(super) async fn free_context(
        &mut self,
        tier: &Tier,
        role: Role,
        force: bool,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let room = Room::of(&tier.backend.capabilities());
        if !force && self.context_size() < room.limit {
            return Ok(());
        }
        let density = if force {
            Density::DENSE
        } else {
            self.density()
        };
        let request = self.goal.clone();
        if let Some((summary, kept)) = self.written_ahead(&room, density, cancel).await? {
            return self
                .put_in(tier, &room, density, &summary, kept, Some(&request))
                .await;
        }
        // What can be fetched again goes first. That costs nothing.
        let dropped = self.drop_old_output(density.bytes(room.keep))?;
        if self.context_size() < room.limit && (dropped || !force) {
            return Ok(());
        }
        let kept = self.stays(&room, density);
        let wrote = match self.writing(tier, role, density, "", cancel).await {
            Ok(mut writing) => {
                if force {
                    // What a provider has just called too long is not sent again as it is.
                    writing.whole = None;
                }
                self.summarise(writing, &kept, cancel).await
            }
            Err(error) => Err(error),
        };
        let summary = match wrote {
            Ok(summary) => summary,
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            // Losing the conversation to a bad summary is worse than carrying part of it as it is.
            Err(error) => {
                self.recovery(&format!(
                    "{error}; keeping the latest part of the conversation"
                ))?;
                let older = self.messages.len() - kept.len();
                context::transcript(&self.messages[..older], room.limit)
            }
        };
        self.put_in(tier, &room, density, &summary, kept, Some(&request))
            .await
    }

    /// `/compact`: shorten it now, whatever its size. `wish` is what the user said about the summary.
    /// When that fails, everything stays as it was.
    pub async fn compact(&mut self, wish: &str, cancel: &CancellationToken) -> Result<Compacted> {
        self.settle()?;
        self.purse.refill(self.config.max_turn_usd);
        let done = match self.router.main().clone() {
            Target::Agent(name) => match super::installed(split(&name).0) {
                Ok(agent) => self.compact_agent(agent, &name, wish, cancel).await,
                Err(error) => Err(error),
            },
            Target::Model(_) => self.compact_ours(wish.trim(), cancel).await,
        };
        if done.as_ref().is_err_and(is_sign_in) {
            self.router.forget();
        }
        if cancel.is_cancelled() {
            // The one beside the work, which this waited for, is not wanted either.
            self.stop_unfinished()?;
        }
        // It is no turn, whose end would write down what was told.
        self.reports.close(&mut self.session)?;
        done
    }

    async fn compact_ours(&mut self, wish: &str, cancel: &CancellationToken) -> Result<Compacted> {
        self.close_interrupted()?;
        let role = match self.policy.mode() {
            Mode::Plan => Role::Plan,
            _ => Role::Edit,
        };
        let ready = cancel.run_until_cancelled(self.router.for_role(role));
        let (spec, backend) = ready.await.ok_or(Error::Cancelled)??;
        let tier = Tier { spec, backend };
        let room = Room::of(&tier.backend.capabilities());
        let density = self.density();
        let kept = self.stays(&room, density);
        let shortened_before = usize::from(self.has_handoff());
        if self.messages.len() == shortened_before
            || wish.is_empty() && kept.len() + shortened_before == self.messages.len()
        {
            return Ok(Compacted::Nothing);
        }
        let ahead = match wish {
            "" => self.written_ahead(&room, density, cancel).await?,
            // It was written without these words.
            _ => None,
        };
        let (summary, kept) = match ahead {
            Some(ready) => ready,
            None => {
                let writing = self.writing(&tier, role, density, wish, cancel).await?;
                (self.summarise(writing, &kept, cancel).await?, kept)
            }
        };
        // Between two turns nothing is asked for that is not done.
        self.put_in(&tier, &room, density, &summary, kept, None)
            .await?;
        Ok(Compacted::Done)
    }

    /// The conversation is the agent's own, so it is asked, if it can do that.
    pub(super) async fn compact_agent(
        &mut self,
        agent: std::sync::Arc<dyn AgentBackend>,
        name: &str,
        wish: &str,
        cancel: &CancellationToken,
    ) -> Result<Compacted> {
        let (id, model) = split(name);
        if !agent.shortens() {
            return Ok(Compacted::Alone(id.into()));
        }
        let Some(session) = self.agent_sessions.get(id).cloned() else {
            return Ok(Compacted::Nothing);
        };
        self.may_start(id)?;
        self.checking(SHORTENING);
        let task = Delegation {
            objective: format!("/compact {wish}").trim_end().into(),
            inputs: Vec::new(),
            scope: Vec::new(),
            deny: self.policy.rules.deny.clone(),
            workdir: self.workspace.root().to_path_buf(),
            access: DelegateAccess::ReadOnly,
            timeout: delegate::TASK_TIMEOUT,
            model: model.map(String::from),
            resume: Some(session.clone()),
            has_seen: false,
            started: None,
            tools: None,
            consent: None,
            messages: None,
            enclosed: Vec::new(),
        };
        let started = std::time::Instant::now();
        let live = self.reports.listen(&self.live);
        let result = agent.run(task, live, cancel.clone()).await?;
        self.bill_agent(name, result.usage.unwrap_or_default(), started.elapsed())?;
        if let Some(now) = result.session_ref.as_ref().filter(|now| **now != session) {
            self.session.append(
                "delegation",
                json!({"agent": id, "status": result.status, "session_ref": now}),
            )?;
            self.agent_sessions.insert(id.into(), now.clone());
        }
        match result.status {
            DelegateStatus::Completed => {
                self.tell_shortened(&[]);
                Ok(Compacted::Done)
            }
            DelegateStatus::Cancelled => Err(Error::Cancelled),
            _ => Err(Error::Other(format!(
                "{id} could not do it: {}",
                result.reason()
            ))),
        }
    }

    pub(super) fn has_handoff(&self) -> bool {
        matches!(self.messages.first(), Some(Message::User { text, .. }) if text.starts_with(HANDOFF))
    }

    /// How many bytes a token has here, as far as a provider has counted.
    pub(super) fn density(&self) -> Density {
        let counted = self
            .measured
            .and_then(|m| Some((self.messages.get(..m.messages)?, m.tokens)));
        counted.map_or(Density::PLAIN, |(messages, tokens)| {
            Density::of(
                context::bytes(messages),
                tokens.saturating_sub(self.overhead),
            )
        })
    }

    /// The newest part, which a summary is not to replace.
    fn stays(&self, room: &Room, density: Density) -> Kept {
        let before = usize::from(self.has_handoff());
        let messages = &self.messages[before..];
        let mut kept = context::newest(messages, density.bytes(room.keep));
        if kept.len() == messages.len() && before == 0 {
            // Nothing would be left to sum up. What the user said last, and all since, is the newest part then.
            let last = messages
                .iter()
                .rposition(|m| matches!(m, Message::User { .. }));
            kept = kept.split_off(last.filter(|at| *at > 0).unwrap_or(kept.len()));
        }
        kept
    }

    /// All but the newest `room` bytes. Whether there was any.
    fn drop_old_output(&mut self, room: usize) -> Result<bool> {
        let dropped = context::old_outputs(&self.messages, room);
        if dropped.is_empty() {
            return Ok(false);
        }
        self.session
            .append("context_evicted", json!({"calls": dropped}))?;
        let files = media::all(&self.messages).cloned().collect();
        let saved = context::drop_outputs(&mut self.messages, &dropped);
        self.tell_gone(files);
        self.measured = self.measured.map(|measured| measured.without(saved));
        self.forget_reads(&dropped);
        self.recovery(&format!("dropped {} old tool outputs", dropped.len()))?;
        Ok(true)
    }

    /// The summary, paid for and told.
    async fn summarise(
        &mut self,
        mut writing: Writing,
        kept: &Kept,
        cancel: &CancellationToken,
    ) -> Result<String> {
        self.checking(SHORTENING);
        // Those that stay need no summary. Sent whole they do no harm, and the provider knows them.
        let older = self.messages.len() - kept.len();
        writing.messages.truncate(older);
        let mut patience = self.patience();
        let wrote = loop {
            match writing.write(cancel).await {
                // What came is no summary, and another one would cost the same.
                Err(
                    error @ Error::Backend {
                        kind: BackendErrorKind::Malformed,
                        ..
                    },
                ) => break Err(error),
                Err(error) => {
                    if let Err(error) = self.wait_out(error, &mut patience, cancel).await {
                        break Err(error);
                    }
                }
                wrote => break wrote,
            }
        };
        let costs = writing.bill.costs(&writing.tier);
        for cost in &costs {
            self.charge(cost)?;
        }
        if wrote.is_ok() {
            self.tell_shortened(&costs);
        } else if let Some(price) = price(&costs) {
            self.live
                .notice(format!("a summary came to nothing, {price}"));
        }
        wrote
    }

    pub(super) fn tell_shortened(&self, costs: &[CostRecord]) {
        let price = price(costs).map(|price| format!(", {price}"));
        self.live.notice(format!(
            "conversation shortened{}",
            price.unwrap_or_default()
        ));
    }

    /// All that is needed to sum up the conversation as it is now.
    pub(super) async fn writing(
        &mut self,
        tier: &Tier,
        role: Role,
        density: Density,
        wish: &str,
        cancel: &CancellationToken,
    ) -> Result<Writing> {
        let prompt = summary::prompt(self.has_handoff(), wish);
        let other = self.config.roles.get(&Role::Compact);
        let (tier, whole) = if other.is_some_and(|spec| *spec != tier.spec) {
            let ready = cancel.run_until_cancelled(self.router.for_role(Role::Compact));
            let (spec, backend) = ready.await.ok_or(Error::Cancelled)??;
            (Tier { spec, backend }, None)
        } else {
            (tier.clone(), self.whole(tier, role, &prompt))
        };
        Ok(Writing {
            tier,
            whole,
            messages: self.messages.clone(),
            prompt,
            density,
            bill: summary::Bill::default(),
        })
    }

    /// The next request as it would be, with the wish for a summary at its end, so that the provider finds
    /// all the rest in its cache.
    fn whole(&self, tier: &Tier, role: Role, prompt: &str) -> Option<(Request, usize)> {
        let tokens = self.context_size() + Density::DENSE.tokens(prompt.len());
        let max_tokens = Writing::answer(&tier.backend.capabilities(), tokens)?;
        let files = self.media_limits.get(&tier.spec).copied();
        let (mut request, _) = self.request(tier, role, files);
        push_user(&mut request.messages, prompt, Vec::new());
        request.max_tokens = max_tokens;
        Some((request, tokens))
    }

    /// Put a summary in the place of all that is not kept, with what is known without it. `request` is
    /// what the user is waiting for.
    async fn put_in(
        &mut self,
        tier: &Tier,
        room: &Room,
        density: Density,
        summary: &str,
        kept: Kept,
        request: Option<&str>,
    ) -> Result<()> {
        let own = match request {
            Some(_) => self.own.clone(),
            None => Vec::new(),
        };
        let (files, attached) = self.attached_before(&kept, &own, room.files());
        // A quarter of the window, so a pasted log survives as far as it can. This turn's own request, not
        // the newest "user" message: that can be one of our notes about failed checks.
        let request = request.map_or_else(String::new, |request| {
            format!(
                "\n\n## Current request\n{}",
                prompt::cut(request, room.limit)
            )
        });
        // They are part of every request, so they count too.
        self.renew_instructions();
        let tasks = self.task_list();
        let facts = self.facts(&kept, room.limit, !request.is_empty()).await;
        let follows = match kept.is_empty() {
            true => "",
            false => " The newest part of it follows after this message, as it was.",
        };
        let whole = format!(
            "{HANDOFF}{follows} Files on disk are the truth: read before you edit.\n\n{summary}{tasks}{facts}{attached}{request}"
        );
        let size = |engine: &Self, packet: &str, files: &[Attachment], kept: &Kept| {
            let bytes = packet.len() + context::kept_bytes(&engine.messages, kept);
            engine.overhead + density.tokens(bytes) + context::tokens(files)
        };
        let mut tokens = size(self, &whole, &files, &kept);
        let (mut packet, mut files, mut kept) = (whole, files, kept);
        if tokens >= room.limit {
            // In a very small window only what nobody can do without.
            kept = Kept::new();
            let attached;
            (files, attached) = self.attached_before(&kept, &own, 0);
            packet = format!(
                "{HANDOFF} Files on disk are the truth: read before you edit.\n\n{summary}{tasks}{attached}{request}"
            );
            tokens = size(self, &packet, &files, &kept);
        }
        self.reset_context(&packet, files, &kept, Some(tokens))?;
        self.tell_size(tier, tokens)?;
        if tokens >= room.limit {
            if tokens - context::tokens(&own) < room.limit {
                return Err(media::too_long(tier, &own));
            }
            // Summarising again would cost the same and change nothing.
            return Err(Error::Config(format!(
                "{} is too small for this project: instructions and tools alone take about {} of its {} tokens. Pick a model with a larger context",
                tier.spec,
                self.overhead,
                tier.backend.capabilities().context_window
            )));
        }
        Ok(())
    }

    /// `files` go along with the packet. `tokens` is how large it is then, as far as we know.
    pub(super) fn reset_context(
        &mut self,
        packet: &str,
        files: Vec<Attachment>,
        kept: &Kept,
        tokens: Option<usize>,
    ) -> Result<()> {
        self.forget_ahead()?;
        self.session.append(
            "context_reset",
            json!({"packet": packet, "attachments": files, "kept": kept, "tokens": tokens}),
        )?;
        let known = self.texts_in(kept);
        let before = media::all(&self.messages).cloned().collect();
        context::replace(&mut self.messages, packet, kept, files);
        self.tell_gone(before);
        self.renew_instructions();
        self.measured = tokens.map(|tokens| Measured::anew(self.messages.len(), tokens));
        // The packet is new to every agent, whatever it knew of the messages before.
        self.agents_seen.clear();
        if let Ok(mut state) = self.state.lock() {
            state.seen.retain(|path, _| known.contains(path));
        }
        Ok(())
    }

    /// The files whose text stays in the conversation. No other may be edited before it is read again.
    pub(super) fn texts_in(&self, kept: &Kept) -> HashSet<PathBuf> {
        let start = self.messages.len().saturating_sub(kept.len());
        let stay = || self.messages[start..].iter().zip(kept);
        let whole: HashSet<&str> = stay()
            .filter_map(|(message, most)| match message {
                Message::Tool { results } => Some((results, most.unwrap_or(usize::MAX))),
                _ => None,
            })
            .flat_map(|(results, most)| results.iter().filter(move |r| r.content.len() <= most))
            .map(|result| result.call_id.as_str())
            .collect();
        stay()
            .filter_map(|(message, _)| match message {
                Message::Assistant { calls, .. } => Some(calls),
                _ => None,
            })
            .flatten()
            .filter(|call| matches!(call.name.as_str(), "read" | "write"))
            .filter(|call| whole.contains(call.id.as_str()))
            .filter_map(|call| {
                self.workspace
                    .resolve(call.arguments["path"].as_str()?)
                    .ok()
            })
            .collect()
    }

    /// An edit must not rely on text the model can no longer see.
    pub(super) fn forget_reads(&mut self, dropped: &[String]) {
        let calls = self.messages.iter().filter_map(|m| {
            if let Message::Assistant { calls, .. } = m {
                Some(calls)
            } else {
                None
            }
        });
        let paths = calls
            .flatten()
            .filter(|c| c.name == "read" && dropped.contains(&c.id))
            .filter_map(|c| self.workspace.resolve(c.arguments["path"].as_str()?).ok());
        if let Ok(mut state) = self.state.lock() {
            paths.for_each(|path| drop(state.seen.remove(&path)));
        }
    }
}
