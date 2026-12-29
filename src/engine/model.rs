//! Turns driven by Varuna's own loop: one model call per step, recovery and escalation kept apart.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::media::{self, LeftOut, too_long};
use super::patience::Patience;
use super::{Engine, MAX_REPEATS, Stop, TurnOutcome, context, dedupe, describe, escalates, prompt};
use crate::config::Mode;
use crate::protocol::*;
use crate::verify::{Evidence, Status, verdict};
use crate::{BackendErrorKind, Error, Result, backends};

/// Never ask for a shorter answer than this many tokens.
const MIN_ANSWER: u32 = 1_024;
/// Start freeing context at this share of the window.
const FULL_PERCENT: usize = 80;
/// Kept free for the reply. Some models allow far more output than any step needs.
const REPLY_ROOM: u32 = 32_768;
const MAX_CONTINUES: u32 = 3;

/// What has arrived of a reply. It is filled in as it comes, so one that breaks off is not lost.
#[derive(Default)]
pub(super) struct Reply {
    pub(super) text: String,
    calls: Vec<ToolCall>,
    native: Option<Native>,
    pub(super) usage: Usage,
}

/// The model in use for this turn.
pub(super) struct Tier {
    pub(super) spec: String,
    pub(super) backend: Arc<dyn ModelBackend>,
}

/// One rejected try. This, not the transcript, is what a stronger model receives.
struct Attempt {
    diff: String,
    failure: String,
}

impl Engine {
    pub(super) async fn model_turn(
        &mut self,
        input: &str,
        cancel: &CancellationToken,
    ) -> Result<TurnOutcome> {
        let role = if self.policy.mode() == Mode::Plan {
            Role::Plan
        } else {
            Role::Edit
        };
        self.tell_instructions()?;
        if !input.is_empty() {
            self.push_user(input, "user")?;
        }
        let reader = self.reader(false);
        // Reading a key can wait for the user to unlock the keyring.
        let ready = cancel.run_until_cancelled(self.router.for_role(role));
        let (spec, backend) = ready.await.ok_or(Error::Cancelled)??;
        let trigger = self.router.trigger(&spec);
        self.route(role, &spec, &trigger)?;
        let mut tier = Tier { spec, backend };
        self.check_attached(&tier)?;

        // With what the user adds to it on the way.
        let mut task = match input {
            "" => self.goal.clone(),
            _ => input.to_owned(),
        };
        let mut wrote = BTreeSet::new();
        let mut attempts: Vec<Attempt> = Vec::new();
        let mut escalated = false;
        let mut continues = 0;
        let mut repeats = Repeats::default();

        for step in 1..=self.config.max_steps {
            self.hear(&reader, &tier, &mut task, cancel).await?;
            let Some((reply, stop)) = self.call_model(&mut tier, role, cancel).await? else {
                // A helper reports it as the reason why it stopped.
                if !self.helper {
                    self.live.notice(format!(
                        "This turn passed ${}. Raise max_turn_usd to allow more.",
                        self.config.max_turn_usd
                    ));
                }
                return self
                    .finish(Stop::Budget, String::new(), Status::Inconclusive)
                    .await;
            };
            self.unanswered.clear();
            let Reply {
                text,
                mut calls,
                mut native,
                ..
            } = reply;
            if stop == StopReason::Refused {
                // Not added to the conversation: a refused reply tends to be refused again on replay.
                self.session
                    .append("refused", json!({"backend": tier.spec, "text": text}))?;
                let text = if text.trim().is_empty() {
                    "The model declined to answer this.".into()
                } else {
                    text
                };
                return self.finish(Stop::Refused, text, Status::Inconclusive).await;
            }
            let half_a_call = stop == StopReason::MaxTokens && !calls.is_empty();
            if half_a_call {
                calls.clear();
                native = None;
            }
            self.session.append(
                "assistant_message",
                json!({"text": text, "calls": calls, "native": native}),
            )?;
            self.messages.push(Message::Assistant {
                text: text.clone(),
                calls: calls.clone(),
                native,
            });

            if !calls.is_empty() {
                let answers = self.run_calls(&calls, &task, cancel).await?;
                let step_wrote = dedupe(answers.iter().flat_map(|a| a.wrote.clone()));
                let mut results: Vec<ToolResult> = answers.into_iter().map(|a| a.result).collect();
                if !step_wrote.is_empty() && self.old.is_open() {
                    let (diff, evidence) = self.take_old().await;
                    attempts.push(self.reject(&task, &tier.spec, diff, &evidence)?);
                }
                if !step_wrote.is_empty() && !cancel.is_cancelled() {
                    let evidence = self.check_edit(&step_wrote, cancel).await;
                    self.attach(&mut results, &evidence)?;
                }
                wrote.extend(step_wrote);
                let count = repeats.record(&calls, &results);
                if count >= MAX_REPEATS
                    && let Some(last) = results.last_mut()
                {
                    self.add_note(last, &format!("[You have made this exact call {count} times with the same result. Do something different or explain what blocks you.]"))?;
                }
                self.messages.push(Message::Tool { results });
                if cancel.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                if count >= 2 * MAX_REPEATS {
                    return self
                        .finish(Stop::NoProgress, text, Status::Inconclusive)
                        .await;
                }
                continue;
            }

            if stop == StopReason::MaxTokens && continues < MAX_CONTINUES {
                continues += 1;
                self.recovery("output was cut off; asking the model to continue")?;
                let ask = if half_a_call {
                    "Your reply was cut off inside a tool call, so nothing ran. Send that work in smaller parts."
                } else {
                    "Your reply was cut off. Continue exactly where you stopped."
                };
                self.push_user(ask, "recovery")?;
                continue;
            }

            let done = if stop == StopReason::MaxTokens {
                Stop::CutOff
            } else {
                Stop::Done
            };
            let can_hear = done == Stop::Done && !self.old.is_open() && !self.purse.is_empty();
            if can_hear && step < self.config.max_steps && self.has_unheard(cancel).await? {
                continue;
            }
            if self.old.is_open() {
                if !self.went_on().await {
                    return self.finish(done, text, Status::Skipped).await;
                }
                let (diff, evidence) = self.take_old().await;
                attempts.push(self.reject(&task, &tier.spec, diff, &evidence)?);
            }
            // The model says it is done. Its word is not evidence.
            let mut changed = self.changed_this_turn().await;
            changed = dedupe(changed.into_iter().chain(wrote.iter().cloned()));
            // The user may have changed the mode on the way, and then something was written after all.
            let only_planned =
                role == Role::Plan && self.policy.mode() == Mode::Plan && wrote.is_empty();
            if (changed.is_empty() && !self.unsnapshotted) || only_planned {
                return self.finish(done, text, Status::Skipped).await;
            }
            let evidence = self.check_all(&changed, cancel).await?;
            let checks = verdict(&evidence);
            if checks != Status::Failed {
                let has_room = step < self.config.max_steps && !self.purse.is_empty();
                let is_ours = !wrote.is_empty() || self.ran_commands;
                if done == Stop::Done
                    && has_room
                    && is_ours
                    && self.ask_about_old(&text, checks).await?.is_some()
                {
                    continue;
                }
                return self.finish(done, text, checks).await;
            }
            let diff = self.turn_diff().await;
            attempts.push(self.reject(&task, &tier.spec, diff, &evidence)?);
            if attempts.len() < self.config.escalate_after.max(1) as usize
                || (escalated && attempts.len() < 2 * self.config.escalate_after.max(1) as usize)
            {
                self.push_user(&self.repair(&evidence), "verify")?;
                continue;
            }
            let stronger = if escalated || !escalates(&evidence) {
                None
            } else {
                let stronger = cancel.run_until_cancelled(self.router.escalation(&tier.spec));
                stronger.await.ok_or(Error::Cancelled)?
            };
            let Some((spec, backend)) = stronger else {
                return self.finish(Stop::VerifyFailed, text, checks).await;
            };
            let packet = escalation_packet(&task, &attempts);
            self.session.append("escalated", json!({"from": tier.spec, "to": spec, "attempts": attempts.len(), "spent_usd": self.session.whole_cost_usd()}))?;
            self.reset_context(&packet)?;
            self.route(Role::Escalate, &spec, "verify_failure")?;
            tier = Tier { spec, backend };
            escalated = true;
        }
        self.finish(Stop::StepLimit, String::new(), Status::Inconclusive)
            .await
    }

    /// Write down a try that did not pass its checks.
    fn reject(
        &mut self,
        goal: &str,
        backend: &str,
        diff: String,
        evidence: &[Evidence],
    ) -> Result<Attempt> {
        let blob = self.session.put_blob(diff.as_bytes())?;
        self.session.append(
            "attempt_failed",
            json!({"goal": goal, "backend": backend, "diff_blob": blob, "evidence": evidence}),
        )?;
        Ok(Attempt {
            diff,
            failure: describe(evidence),
        })
    }

    /// Put the evidence on the last result, where the model reads it next.
    fn attach(&mut self, results: &mut [ToolResult], evidence: &[Evidence]) -> Result<()> {
        if evidence.is_empty() {
            return Ok(());
        }
        let note = describe(evidence);
        let Some(last) = results.iter_mut().rev().find(|r| r.diff.is_some()) else {
            return Ok(());
        };
        last.content.push_str(&format!("\n\n{note}"));
        let id = last.call_id.clone();
        self.record_checks(Some(&id), &note, evidence)
    }

    /// The recovery ladder. Nothing here ever picks a stronger model. `None` when the turn may not cost more.
    async fn call_model(
        &mut self,
        tier: &mut Tier,
        role: Role,
        cancel: &CancellationToken,
    ) -> Result<Option<(Reply, StopReason)>> {
        let mut patience = self.patience();
        let mut compactions = 0;
        let mut tried = Vec::new();
        let mut shorter = None;
        let mut fewer = None;
        loop {
            if self.purse.is_empty() {
                return Ok(None);
            }
            self.make_room(tier, false, cancel).await?;
            let known = self.media_limits.get(&tier.spec).copied();
            let (mut request, left) = self.request(tier, role, fewer.or(known));
            self.tell_left_out(&tier.spec, &left);
            let sent = media::count(&request.messages);
            let own = media::own(&request.messages).len();
            let names = media::names(media::all(&request.messages));
            request.max_tokens = shorter
                .unwrap_or(request.max_tokens)
                .min(request.max_tokens);
            let answer = request.max_tokens;
            let mut reply = Reply::default();
            let live = self.live.clone();
            let asked = self.ask(tier, request, &live, cancel, &mut reply).await;
            // Whatever the user was told before the answer stands above it.
            self.record_decided()?;
            let error = match asked {
                Ok(stop) => {
                    if let Some(limit) = fewer {
                        self.media_limits.insert(tier.spec.clone(), limit);
                    }
                    self.unique_ids(&mut reply.calls);
                    let Usage {
                        input_tokens,
                        cache_read_tokens,
                        cache_write_tokens,
                        ..
                    } = reply.usage;
                    let size = (input_tokens + cache_read_tokens + cache_write_tokens) as usize;
                    self.measured = (size > 0).then_some((self.messages.len(), size));
                    let used = self.context_size() as u64;
                    let window = tier.backend.capabilities().context_window.into();
                    let size = json!({"used": used, "window": window});
                    self.session.append("context", size)?;
                    self.live.send(LiveEvent::Context { used, window });
                    return Ok(Some((reply, stop)));
                }
                Err(error) => error,
            };
            let shown = reply.text;
            if !shown.trim().is_empty() {
                if matches!(error, Error::Cancelled) {
                    // The user read this much, so the next turn may refer to it.
                    let text = format!("{shown}\n\n[The user stopped this reply here.]");
                    self.session.append(
                        "assistant_message",
                        json!({"text": text, "calls": [], "native": null}),
                    )?;
                    self.messages.push(Message::Assistant {
                        text,
                        calls: Vec::new(),
                        native: None,
                    });
                } else {
                    self.session
                        .append("partial_reply", json!({"text": shown}))?;
                }
            }
            let Error::Backend { kind, .. } = &error else {
                return Err(error);
            };
            match kind {
                BackendErrorKind::Auth => return Err(Error::Credential(error.to_string())),
                // It may take fewer in one request, or none, and says so in words of its own.
                BackendErrorKind::InvalidRequest if sent > own => {
                    let next = (sent / 2).max(own);
                    fewer = Some(next);
                    let how = match next {
                        0 => format!("without {names}"),
                        _ => format!("with {next} instead of {sent} pictures and PDFs"),
                    };
                    self.recovery(&format!("{error}; asking again {how}"))?;
                }
                // An answer without what the user asks about would be worth nothing.
                BackendErrorKind::InvalidRequest if own > 0 => {
                    return Err(error.and(&format!(
                        "{names} went along, so {} may not take such files.",
                        tier.spec
                    )));
                }
                BackendErrorKind::InvalidRequest | BackendErrorKind::NoAccess => return Err(error),
                // The answer that was asked for counts too, and our own count of the prompt can be too low.
                BackendErrorKind::ContextOverflow | BackendErrorKind::TooDear
                    if shorter.is_none() && answer > MIN_ANSWER =>
                {
                    shorter = Some((answer / 4).max(MIN_ANSWER));
                    self.recovery(match kind {
                        BackendErrorKind::TooDear => {
                            "too little credit for so long an answer; asking for a shorter one"
                        }
                        _ => "too long together with the answer; asking for a shorter one",
                    })?;
                }
                BackendErrorKind::ContextOverflow if compactions < 2 => {
                    compactions += 1;
                    shorter = None;
                    self.recovery("the conversation is too long for the model; making room")?;
                    self.make_room(tier, true, cancel).await?;
                }
                _ => {
                    let asked = tier.spec.clone();
                    self.wait_or_switch(error, tier, role, &mut patience, &mut tried, cancel)
                        .await?;
                    if tier.spec != asked {
                        shorter = None;
                        fewer = None;
                    }
                }
            }
        }
    }

    fn patience(&self) -> Patience {
        Patience::new(Duration::from_secs(
            self.config.max_wait_secs.unwrap_or_default(),
        ))
    }

    /// Once waiting takes long, another provider takes over if the user has set one up.
    async fn wait_or_switch(
        &mut self,
        error: Error,
        tier: &mut Tier,
        role: Role,
        patience: &mut Patience,
        tried: &mut Vec<String>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        if let Error::Backend {
            kind, retry_after, ..
        } = &error
            && patience.is_long(*kind, *retry_after)
        {
            let offline = *kind == BackendErrorKind::Offline;
            tried.push(tier.spec.clone());
            let other = self.router.fallback(tried, offline);
            let other = cancel.run_until_cancelled(other).await;
            if let Some((spec, backend)) = other.ok_or(Error::Cancelled)? {
                self.recovery(&format!("{error}; switching provider"))?;
                self.route(role, &spec, "availability")?;
                *tier = Tier { spec, backend };
                patience.switched();
                return Ok(());
            }
        }
        self.wait_out(error, patience, cancel).await
    }

    /// Returns when the same model may be asked again, or the error when waiting does not help. This is
    /// no failed attempt: nothing is learned from it and no stronger model is called.
    async fn wait_out(
        &mut self,
        error: Error,
        patience: &mut Patience,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let Error::Backend {
            kind, retry_after, ..
        } = &error
        else {
            return Err(error);
        };
        let Some(pause) = patience.pause(*kind, *retry_after) else {
            return Err(patience.gave_up(error));
        };
        let reason = error.to_string();
        let seconds = pause.as_secs_f64().ceil() as u64;
        let action = format!("{reason}; trying again in {seconds}s");
        self.session.append("recovery", json!({"action": action}))?;
        self.live.send(LiveEvent::Waiting {
            reason,
            seconds,
            attempt: patience.count(),
        });
        let slept = cancel.run_until_cancelled(tokio::time::sleep(pause)).await;
        slept.ok_or(Error::Cancelled)
    }

    /// With at most `files` attached, when it is known that the model takes no more. Also says what stayed
    /// behind.
    fn request(&self, tier: &Tier, role: Role, files: Option<usize>) -> (Request, LeftOut) {
        let note = match (role, self.policy.plan_pending) {
            (Role::Plan, _) if self.helper => {
                "You can only read here. Do the task and give your answer; do not try to change anything."
            }
            (Role::Plan, _) => {
                "You are in plan mode: read only. Explore, then reply with a short numbered plan: what changes, in which files, how it will be checked, and any decision the user must make."
            }
            (_, true) => {
                "No plan is approved yet, so edits are refused. Propose a short plan and stop."
            }
            _ => "",
        };
        let registry = if role == Role::Plan {
            self.registry.read_only()
        } else {
            self.registry.clone()
        };
        let (measured, estimated) = self.prompt_size();
        let backend = &tier.backend;
        let mut messages = self.messages.clone();
        let load = |one: &Attachment| self.session.media(one);
        let most = files.unwrap_or(usize::MAX);
        let (media, left) = media::gather(&mut messages, backend.takes(), most, load);
        let request = Request {
            system: self.prompt.with_note(note),
            media,
            messages,
            tools: registry.specs(),
            max_tokens: room_for_reply(&backend.capabilities(), measured, estimated),
        };
        (request, left)
    }

    /// Tokens the next request will carry.
    fn context_size(&self) -> usize {
        let (measured, estimated) = self.prompt_size();
        measured + estimated
    }

    /// What the provider told us about the next request, and our estimate of the rest.
    fn prompt_size(&self) -> (usize, usize) {
        match self.measured {
            Some((count, size)) if count <= self.messages.len() => {
                (size, context::estimate(&self.messages[count..]))
            }
            _ => (0, self.overhead + context::estimate(&self.messages)),
        }
    }

    /// Local models often number every reply's calls from zero; the ledger needs unique ids.
    fn unique_ids(&mut self, calls: &mut [ToolCall]) {
        for call in calls {
            if call.id.is_empty() || self.call_ids.contains(&call.id) {
                call.id = format!("call_{}", uuid::Uuid::new_v4().simple());
            }
            self.call_ids.insert(call.id.clone());
        }
    }

    /// One request, paid for whatever became of it: one that broke off or was cancelled costs too.
    async fn ask(
        &mut self,
        tier: &Tier,
        request: Request,
        live: &LiveSink,
        cancel: &CancellationToken,
        reply: &mut Reply,
    ) -> Result<StopReason> {
        // Before a key is sent somewhere, not after.
        tier.backend
            .notice()
            .into_iter()
            .for_each(|text| self.live.notice(text));
        let started = Instant::now();
        let stop = stream_reply(&tier.backend, request, live, cancel, reply).await;
        if stop.is_ok() || reply.usage != Usage::default() {
            if let Some(text) = tier.backend.notice() {
                self.live.notice(text);
            }
            let (usage, took) = (reply.usage, started.elapsed());
            let cost = backends::request_cost(&tier.spec, tier.backend.as_ref(), usage, took);
            self.purse.pay(&cost, &self.live);
            if self.helper {
                self.purse.owe(cost.clone());
            }
            self.session.record_cost(&cost)?;
            let cost_usd = cost.cost_usd;
            self.live.send(LiveEvent::Usage { usage, cost_usd });
        }
        stop
    }

    /// Pictures and PDFs do not survive it yet, so the user hears that they are gone.
    async fn make_room(
        &mut self,
        tier: &Tier,
        force: bool,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let before = media::count(&self.messages);
        self.free_context(tier, force, cancel).await?;
        if media::count(&self.messages) < before {
            self.live.notice(
                "To save room, the model no longer sees the older pictures and PDFs of this chat. Attach \
                 one again if it matters.",
            );
        }
        Ok(())
    }

    /// Evict old tool output first; only then pay for a rebuild.
    pub(super) async fn free_context(
        &mut self,
        tier: &Tier,
        force: bool,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let caps = tier.backend.capabilities();
        let window = window(&caps);
        let limit = window * FULL_PERCENT / 100;
        if !force && self.context_size() < limit {
            return Ok(());
        }
        let dropped = context::evict(&mut self.messages);
        if !dropped.is_empty() {
            self.measured = None;
            self.session
                .append("context_evicted", json!({"calls": dropped}))?;
            self.forget_reads(&dropped);
            self.recovery(&format!("dropped {} old tool outputs", dropped.len()))?;
        }
        if self.context_size() < limit && (!dropped.is_empty() || !force) {
            return Ok(());
        }
        let summary = match self.summarise(tier, window * 2, cancel).await {
            Ok(summary) => summary,
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            // Losing the conversation to a bad summary is worse than carrying part of it as it is.
            Err(error) => {
                self.recovery(&format!(
                    "could not summarise ({error}); keeping the latest part of the conversation"
                ))?;
                context::transcript(&self.messages, window)
            }
        };
        // A quarter of the window, so a pasted log survives as far as it can. This turn's own request, not the
        // newest "user" message: that can be one of our notes about failed checks.
        let request = prompt::cut(&self.goal, window);
        let todos: String = self
            .todos()
            .iter()
            .map(|t| format!("\n- [{}] {}", t.status, t.text))
            .collect();
        let packet = format!(
            "Your earlier conversation was replaced by this handoff. Files on disk are the truth: read before you edit.\n\n\
             {summary}\n\n## Task list{todos}\n\n## Current request\n{request}"
        );
        self.recovery("rebuilt the context from a summary")?;
        self.reset_context(&packet)?;
        if self.context_size() >= limit {
            if !self.own.is_empty() {
                return Err(too_long(tier, &self.own));
            }
            // Summarising again would cost the same and change nothing.
            return Err(Error::Config(format!(
                "{} is too small for this project: instructions and tools alone take about {} of its {} tokens. Pick a model with a larger context",
                tier.spec, self.overhead, caps.context_window
            )));
        }
        Ok(())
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

    async fn summarise(
        &mut self,
        current: &Tier,
        max_bytes: usize,
        cancel: &CancellationToken,
    ) -> Result<String> {
        let tier = match self.config.roles.contains_key(&Role::Compact) {
            true => {
                let ready = cancel.run_until_cancelled(self.router.for_role(Role::Compact));
                let (spec, backend) = ready.await.ok_or(Error::Cancelled)??;
                Tier { spec, backend }
            }
            false => Tier {
                spec: current.spec.clone(),
                backend: current.backend.clone(),
            },
        };
        let request = Request {
            system: vec![context::COMPACT_PROMPT.into()],
            messages: vec![Message::user(context::transcript(
                &self.messages,
                max_bytes,
            ))],
            tools: Vec::new(),
            // Room for models that reason before they write.
            max_tokens: tier.backend.capabilities().max_output.min(8_000),
            ..Request::default()
        };
        let quiet = LiveSink::null();
        let mut patience = self.patience();
        let (reply, stop) = loop {
            let mut reply = Reply::default();
            let asked = request.clone();
            match self.ask(&tier, asked, &quiet, cancel, &mut reply).await {
                Ok(stop) => break (reply, stop),
                // What came is no summary, and another one would cost the same.
                Err(
                    error @ Error::Backend {
                        kind: BackendErrorKind::Malformed,
                        ..
                    },
                ) => return Err(error),
                Err(error) => self.wait_out(error, &mut patience, cancel).await?,
            }
        };
        if stop != StopReason::EndTurn || reply.text.trim().is_empty() {
            return Err(Error::backend(
                tier.backend.provider(),
                BackendErrorKind::Malformed,
                "the summary was empty or cut off",
            ));
        }
        Ok(reply.text)
    }

    /// The files of the request at hand stay: nobody can work on it without them.
    fn reset_context(&mut self, packet: &str) -> Result<()> {
        let own = self.own.clone();
        let mut text = packet.to_owned();
        if !own.is_empty() {
            text += &format!("\n\n[With it: {}]", media::names(&own));
        }
        self.session
            .append("context_reset", json!({"packet": text, "attachments": own}))?;
        self.messages = vec![Message::User {
            text,
            attachments: own,
        }];
        self.measured = None;
        self.renew_instructions();
        // The packet is new to every agent, whatever it knew of the messages before.
        self.agents_seen.clear();
        if let Ok(mut state) = self.state.lock() {
            state.seen.clear();
        }
        Ok(())
    }
}

/// The tokens for a prompt, next to an answer.
pub(super) fn window(caps: &Capabilities) -> usize {
    let room = caps.max_output.min(REPLY_ROOM);
    caps.context_window.saturating_sub(room).max(4_000) as usize
}

/// Goal, failed diffs and the evidence that rejected them. Never the transcript: it anchors the next model.
fn escalation_packet(goal: &str, attempts: &[Attempt]) -> String {
    let mut packet = format!(
        "{goal}\n\nEarlier attempts at this failed their checks. The working tree still contains the latest one. \
         Judge it fresh: keep, change or replace it.\n"
    );
    // The latest attempts matter most and each diff contains the ones before it.
    for (index, attempt) in attempts
        .iter()
        .enumerate()
        .skip(attempts.len().saturating_sub(2))
    {
        packet.push_str(&format!(
            "\n## Attempt {}\n```diff\n{}\n```\n{}\n",
            index + 1,
            prompt::cut(&attempt.diff, 12_000),
            prompt::cut(&attempt.failure, 6_000)
        ));
    }
    packet
}

pub(super) async fn stream_reply(
    backend: &Arc<dyn ModelBackend>,
    request: Request,
    live: &LiveSink,
    cancel: &CancellationToken,
    reply: &mut Reply,
) -> Result<StopReason> {
    let provider = backend.provider().to_string();
    let mut stream = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(Error::Cancelled),
        stream = backend.stream(request) => stream?,
    };
    loop {
        let event = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(Error::Cancelled),
            event = stream.next() => event,
        };
        match event {
            None => {
                return Err(Error::backend(
                    &provider,
                    BackendErrorKind::Transport,
                    "the reply stopped early",
                ));
            }
            Some(event) => match event? {
                BackendEvent::Text(text) => {
                    reply.text.push_str(&text);
                    live.send(LiveEvent::Text { text });
                }
                BackendEvent::Thinking(text) => live.send(LiveEvent::Thinking { text }),
                BackendEvent::ToolCall(call) => reply.calls.push(call),
                BackendEvent::Native(native) => reply.native = Some(native),
                BackendEvent::Usage(usage) => reply.usage = usage,
                BackendEvent::Stop(stop) => {
                    if reply.text.trim().is_empty()
                        && reply.calls.is_empty()
                        && matches!(stop, StopReason::EndTurn | StopReason::ToolUse)
                    {
                        return Err(Error::backend(
                            &provider,
                            BackendErrorKind::Malformed,
                            "the reply was empty",
                        ));
                    }
                    return Ok(stop);
                }
            },
        }
    }
}

/// Spots a model going round in circles.
#[derive(Default)]
struct Repeats {
    last: String,
    count: usize,
}

impl Repeats {
    /// How many times in a row this exact step gave this exact result.
    fn record(&mut self, calls: &[ToolCall], results: &[ToolResult]) -> usize {
        let mut key: String = calls
            .iter()
            .map(|c| format!("{}{}", c.name, c.arguments))
            .collect();
        key.extend(results.iter().map(|r| r.content.as_str()));
        // The words can be the same for a picture that is not.
        let pictures = results.iter().flat_map(|r| &r.attachments);
        key.extend(pictures.map(|picture| picture.file.as_str()));
        if key != self.last {
            self.last = key;
            self.count = 0;
        }
        self.count += 1;
        self.count
    }
}

pub(super) fn room_for_reply(caps: &Capabilities, measured: usize, estimated: usize) -> u32 {
    /// For what our own count leaves out.
    const MARGIN: u32 = 1_024;
    /// Our estimate runs low on dense text such as code. As in opencode's
    /// `packages/core/src/session/model-request.ts`.
    const ESTIMATE_ERROR_PERCENT: usize = 15;
    let error = estimated
        .saturating_mul(ESTIMATE_ERROR_PERCENT)
        .div_ceil(100);
    let used = measured.saturating_add(estimated).saturating_add(error);
    let used = u32::try_from(used).unwrap_or(u32::MAX);
    caps.max_output
        .min(
            caps.context_window
                .saturating_sub(used)
                .saturating_sub(MARGIN),
        )
        .max(MIN_ANSWER)
}

#[cfg(test)]
mod tests {
    use super::super::synthetic;
    use super::*;

    #[test]
    fn repeats_count_only_identical_steps() {
        let calls = [ToolCall {
            id: "1".into(),
            name: "ls".into(),
            arguments: json!({}),
        }];
        let mut repeats = Repeats::default();
        let mut run =
            |text: &str| repeats.record(&calls, &[synthetic("1", Outcome::Success, text)]);
        assert_eq!(
            [
                run("same"),
                run("same"),
                run("same"),
                run("new"),
                run("same")
            ],
            [1, 2, 3, 1, 1]
        );
    }

    #[test]
    fn another_picture_under_the_same_words_is_no_repeat() {
        let shown = |file: &str| {
            let mut result = synthetic("1", Outcome::Success, "[Picture shot.png, 9x9]");
            result.attachments.push(Attachment {
                file: file.into(),
                ..Attachment::default()
            });
            [result]
        };
        let mut repeats = Repeats::default();
        let counts = ["a.png", "a.png", "b.png"].map(|file| repeats.record(&[], &shown(file)));
        assert_eq!(counts, [1, 2, 1]);
    }

    #[test]
    fn a_reply_never_asks_for_more_than_fits() {
        let caps = Capabilities {
            context_window: 100_000,
            max_output: 64_000,
            local: false,
        };
        assert_eq!(room_for_reply(&caps, 10_000, 0), 64_000);
        assert_eq!(room_for_reply(&caps, 80_000, 0), 18_976);
        assert_eq!(room_for_reply(&caps, 200_000, 0), 1_024);
    }

    #[test]
    fn only_what_is_estimated_of_the_prompt_gets_a_margin() {
        let caps = Capabilities {
            context_window: 100_000,
            max_output: 64_000,
            local: false,
        };
        assert_eq!(room_for_reply(&caps, 0, 80_000), 6_976);
        assert_eq!(room_for_reply(&caps, 40_000, 20_000), 35_976);
        assert_eq!(room_for_reply(&caps, 0, usize::MAX), 1_024);
    }
}
