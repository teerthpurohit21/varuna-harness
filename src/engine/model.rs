//! Turns driven by Varuna's own loop: one model call per step, recovery and escalation kept apart.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::{Engine, MAX_REPEATS, Stop, TurnOutcome, context, dedupe, describe, escalates, prompt};
use crate::config::Mode;
use crate::protocol::*;
use crate::session::CostRecord;
use crate::verify::{Evidence, Status, verdict};
use crate::{BackendErrorKind, Error, Result, backends};

/// Same-backend retries for a rate limit, a dropped connection or a garbled reply.
const MAX_RETRIES: u32 = 4;
const MAX_WAIT: Duration = Duration::from_secs(60);
/// First wait before a retry; it doubles each time.
const RETRY_STEP: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 1_000 });
/// Start freeing context at this share of the window.
const FULL_PERCENT: usize = 80;
/// Kept free for the reply. Some models allow far more output than any step needs.
const REPLY_ROOM: u32 = 32_768;
const MAX_CONTINUES: u32 = 3;

struct Reply {
    text: String,
    calls: Vec<ToolCall>,
    native: Option<Native>,
    usage: Usage,
    stop: StopReason,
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
        let role = if self.policy.mode == Mode::Plan {
            Role::Plan
        } else {
            Role::Edit
        };
        self.push_user(input, "user")?;
        // Reading a key can wait for the user to unlock the keyring.
        let ready = cancel.run_until_cancelled(self.router.for_role(role));
        let (spec, backend) = ready.await.ok_or(Error::Cancelled)??;
        self.route(role, &spec, "default")?;
        let mut tier = Tier { spec, backend };

        let mut wrote = BTreeSet::new();
        let mut attempts: Vec<Attempt> = Vec::new();
        let mut escalated = false;
        let mut continues = 0;
        let mut repeats = Repeats::default();

        let spent = |engine: &Self| {
            engine
                .session
                .total_cost_usd()
                .parse::<f64>()
                .unwrap_or_default()
        };
        let budget = spent(self) + self.config.max_turn_usd;

        for _ in 0..self.config.max_steps {
            if self.config.max_turn_usd > 0.0 && spent(self) > budget {
                self.live.notice(format!(
                    "This turn passed ${}. Raise max_turn_usd to allow more.",
                    self.config.max_turn_usd
                ));
                return self
                    .finish(Stop::Budget, String::new(), Status::Inconclusive)
                    .await;
            }
            let Reply {
                text,
                mut calls,
                mut native,
                stop,
                ..
            } = self.call_model(&mut tier, role, cancel).await?;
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
                let answers = self.run_calls(&calls, input, cancel).await?;
                let step_wrote = dedupe(answers.iter().flat_map(|a| a.wrote.clone()));
                let mut results: Vec<ToolResult> = answers.into_iter().map(|a| a.result).collect();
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
            // The model says it is done. Its word is not evidence.
            let mut changed = self.changed_this_turn().await;
            changed = dedupe(changed.into_iter().chain(wrote.iter().cloned()));
            if (changed.is_empty() && !self.unsnapshotted) || self.policy.mode == Mode::Plan {
                return self.finish(done, text, Status::Skipped).await;
            }
            let mut evidence = Vec::new();
            // Files changed by shell commands or delegated agents have not been checked yet.
            let unseen = dedupe(changed.iter().filter(|p| !wrote.contains(*p)).cloned());
            if !unseen.is_empty() && !self.ran_commands {
                let names: Vec<String> = unseen
                    .iter()
                    .take(5)
                    .map(|p| self.workspace.relative(p).display().to_string())
                    .collect();
                self.live.notice(format!("Also changed during this turn, but not by this session: {}. Undo would put them back too.", names.join(", ")));
            }
            if !unseen.is_empty() {
                evidence.extend(self.check_edit(&unseen, cancel).await);
            }
            evidence.extend(self.check_tests(&changed, cancel).await);
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let note = describe(&evidence);
            self.record_checks(None, &note, &evidence)?;
            let checks = verdict(&evidence);
            if checks != Status::Failed {
                return self.finish(done, text, checks).await;
            }

            attempts.push(Attempt {
                diff: self.turn_diff().await,
                failure: note.clone(),
            });
            let diff = self
                .session
                .put_blob(attempts.last().map_or("", |a| a.diff.as_str()).as_bytes())?;
            self.session.append("attempt_failed", json!({"goal": input, "backend": tier.spec, "diff_blob": diff, "evidence": evidence}))?;
            if attempts.len() < self.config.escalate_after.max(1) as usize
                || (escalated && attempts.len() < 2 * self.config.escalate_after.max(1) as usize)
            {
                self.push_user(&format!("The checks failed after your change. Fix the cause. If a failure existed before your change, say so and stop.\n\n{note}"), "verify")?;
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
            let packet = escalation_packet(input, &attempts);
            self.session.append("escalated", json!({"from": tier.spec, "to": spec, "attempts": attempts.len(), "spent_usd": self.session.total_cost_usd()}))?;
            self.reset_context(&packet)?;
            self.route(Role::Escalate, &spec, "verify_failure")?;
            tier = Tier { spec, backend };
            escalated = true;
        }
        self.finish(Stop::StepLimit, String::new(), Status::Inconclusive)
            .await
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

    /// The recovery ladder. Nothing here ever picks a stronger model.
    async fn call_model(
        &mut self,
        tier: &mut Tier,
        role: Role,
        cancel: &CancellationToken,
    ) -> Result<Reply> {
        self.free_context(tier, false, cancel).await?;
        let mut retries = 0;
        let mut compactions = 0;
        loop {
            let started = Instant::now();
            let request = self.request(&tier.backend, role);
            let mut shown = String::new();
            let error =
                match stream_reply(&tier.backend, request, &self.live, cancel, &mut shown).await {
                    Ok(mut reply) => {
                        self.unique_ids(&mut reply.calls);
                        self.bill(tier, reply.usage, started.elapsed())?;
                        let Usage {
                            input_tokens,
                            cache_read_tokens,
                            cache_write_tokens,
                            ..
                        } = reply.usage;
                        let size = (input_tokens + cache_read_tokens + cache_write_tokens) as usize;
                        self.measured = (size > 0).then_some((self.messages.len(), size));
                        self.live.send(LiveEvent::Context {
                            used: self.context_size() as u64,
                            window: tier.backend.capabilities().context_window.into(),
                        });
                        return Ok(reply);
                    }
                    Err(error) => error,
                };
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
            let Error::Backend {
                kind, retry_after, ..
            } = &error
            else {
                return Err(error);
            };
            let (kind, retry_after) = (*kind, *retry_after);
            match kind {
                BackendErrorKind::Auth => return Err(Error::Credential(error.to_string())),
                BackendErrorKind::InvalidRequest => return Err(error),
                BackendErrorKind::ContextOverflow if compactions < 2 => {
                    compactions += 1;
                    self.recovery("the conversation is too long for the model; making room")?;
                    self.free_context(tier, true, cancel).await?;
                }
                BackendErrorKind::RateLimit | BackendErrorKind::Transport | BackendErrorKind::Timeout | BackendErrorKind::Malformed
                    // A quota that resets much later is not worth waiting for.
                    if retries < MAX_RETRIES && retry_after.is_none_or(|wait| wait <= MAX_WAIT) =>
                {
                    let wait = retry_after.unwrap_or(RETRY_STEP * (1 << retries));
                    retries += 1;
                    self.recovery(&format!("{error}; trying again in {}s", wait.as_secs()))?;
                    tokio::select! {
                        () = cancel.cancelled() => return Err(Error::Cancelled),
                        () = tokio::time::sleep(wait) => {}
                    }
                }
                _ => {
                    let other = cancel.run_until_cancelled(self.router.fallback(&tier.spec));
                    let Some((spec, backend)) = other.await.ok_or(Error::Cancelled)? else { return Err(error) };
                    self.recovery(&format!("{error}; switching provider"))?;
                    self.route(role, &spec, "availability")?;
                    *tier = Tier { spec, backend };
                    retries = 0;
                }
            }
        }
    }

    fn request(&self, backend: &Arc<dyn ModelBackend>, role: Role) -> Request {
        let note = match (role, self.policy.plan_pending) {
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
        Request {
            system: self.prompt.with_note(note),
            messages: self.messages.clone(),
            tools: registry.specs(),
            max_tokens: room_for_reply(&backend.capabilities(), self.context_size()),
        }
    }

    /// Tokens the next request will carry: measured where the provider told us, estimated for the rest.
    fn context_size(&self) -> usize {
        match self.measured {
            Some((count, size)) if count <= self.messages.len() => {
                size + context::estimate(&self.messages[count..])
            }
            _ => self.overhead + context::estimate(&self.messages),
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

    fn bill(&mut self, tier: &Tier, usage: Usage, elapsed: Duration) -> Result<()> {
        let backend = &tier.backend;
        if let Some(text) = backend.notice() {
            self.live.notice(text);
        }
        let on_plan = backend.on_plan();
        let cost_usd = (!on_plan)
            .then(|| backends::price_usd(backend.provider(), backend.model(), &usage))
            .flatten();
        let billing = match (backend.capabilities().local, &cost_usd) {
            _ if on_plan => "subscription",
            (true, _) => "local",
            (_, Some(_)) => "metered",
            _ => "unknown",
        };
        self.session.record_cost(&CostRecord {
            backend: tier.spec.clone(),
            usage,
            latency_ms: elapsed.as_millis() as u64,
            cost_usd: cost_usd.clone(),
            billing: billing.into(),
        })?;
        self.live.send(LiveEvent::Usage { usage, cost_usd });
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
        let window = caps
            .context_window
            .saturating_sub(caps.max_output.min(REPLY_ROOM))
            .max(4_000) as usize;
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
            messages: vec![Message::User {
                text: context::transcript(&self.messages, max_bytes),
            }],
            tools: Vec::new(),
            // Room for models that reason before they write.
            max_tokens: tier.backend.capabilities().max_output.min(8_000),
        };
        let started = Instant::now();
        let reply = stream_reply(
            &tier.backend,
            request,
            &LiveSink::null(),
            cancel,
            &mut String::new(),
        )
        .await?;
        self.bill(&tier, reply.usage, started.elapsed())?;
        if reply.stop != StopReason::EndTurn || reply.text.trim().is_empty() {
            return Err(Error::backend(
                tier.backend.provider(),
                BackendErrorKind::Malformed,
                "the summary was empty or cut off",
            ));
        }
        Ok(reply.text)
    }

    fn reset_context(&mut self, packet: &str) -> Result<()> {
        self.session
            .append("context_reset", json!({"packet": packet}))?;
        self.messages = vec![Message::User {
            text: packet.into(),
        }];
        self.measured = None;
        if let Ok(mut state) = self.state.lock() {
            state.seen.clear();
        }
        Ok(())
    }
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

async fn stream_reply(
    backend: &Arc<dyn ModelBackend>,
    request: Request,
    live: &LiveSink,
    cancel: &CancellationToken,
    shown: &mut String,
) -> Result<Reply> {
    let provider = backend.provider().to_string();
    let mut reply = Reply {
        text: String::new(),
        calls: Vec::new(),
        native: None,
        usage: Usage::default(),
        stop: StopReason::EndTurn,
    };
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
                    shown.push_str(&text);
                    live.send(LiveEvent::Text { text });
                }
                BackendEvent::Thinking(text) => live.send(LiveEvent::Thinking { text }),
                BackendEvent::ToolCall(call) => reply.calls.push(call),
                BackendEvent::Native(native) => reply.native = Some(native),
                BackendEvent::Usage(usage) => reply.usage = usage,
                BackendEvent::Stop(stop) => {
                    if shown.trim().is_empty()
                        && reply.calls.is_empty()
                        && matches!(stop, StopReason::EndTurn | StopReason::ToolUse)
                    {
                        return Err(Error::backend(
                            &provider,
                            BackendErrorKind::Malformed,
                            "the reply was empty",
                        ));
                    }
                    return Ok(Reply {
                        text: std::mem::take(shown),
                        stop,
                        ..reply
                    });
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
        if key != self.last {
            self.last = key;
            self.count = 0;
        }
        self.count += 1;
        self.count
    }
}

fn room_for_reply(caps: &Capabilities, used: usize) -> u32 {
    const MARGIN: u32 = 1_024;
    let used = u32::try_from(used).unwrap_or(u32::MAX);
    caps.max_output
        .min(
            caps.context_window
                .saturating_sub(used)
                .saturating_sub(MARGIN),
        )
        .max(MARGIN)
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
    fn a_reply_never_asks_for_more_than_fits() {
        let caps = Capabilities {
            context_window: 100_000,
            max_output: 64_000,
            parallel_calls: true,
            prompt_cache: false,
            vision: false,
            local: false,
        };
        assert_eq!(room_for_reply(&caps, 10_000), 64_000);
        assert_eq!(room_for_reply(&caps, 80_000), 18_976);
        assert_eq!(room_for_reply(&caps, 200_000), 1_024);
    }
}
