//! Turns driven by Varuna's own loop: one model call per step, recovery and escalation kept apart.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::{Engine, MAX_REPEATS, Stop, TurnOutcome, context, dedupe, describe, escalates, prompt, synthetic};
use crate::config::Mode;
use crate::protocol::*;
use crate::session::CostRecord;
use crate::verify::{Evidence, Status, verdict};
use crate::{BackendErrorKind, Error, Result, backends};

/// Same-backend retries for a rate limit, a dropped connection or a garbled reply.
const MAX_RETRIES: u32 = 4;
const MAX_WAIT: Duration = Duration::from_secs(60);
/// Start freeing context at this share of the window.
const FULL_PERCENT: usize = 75;
const MAX_CONTINUES: u32 = 3;

struct Reply {
    text: String,
    calls: Vec<ToolCall>,
    native: Option<Native>,
    usage: Usage,
    stop: StopReason,
}

/// The model in use for this turn.
struct Tier {
    spec: String,
    backend: Arc<dyn ModelBackend>,
}

/// One rejected try. This, not the transcript, is what a stronger model receives.
struct Attempt {
    diff: String,
    failure: String,
}

impl Engine {
    pub(super) async fn model_turn(&mut self, input: &str, cancel: &CancellationToken) -> Result<TurnOutcome> {
        let role = if self.policy.mode == Mode::Plan { Role::Plan } else { Role::Edit };
        let (spec, backend) = self.router.for_role(role).await?;
        self.push_user(input, "user")?;
        self.route(role, &spec, "default")?;
        let mut tier = Tier { spec, backend };

        let mut wrote = BTreeSet::new();
        let mut attempts: Vec<Attempt> = Vec::new();
        let mut escalated = false;
        let mut continues = 0;
        let mut repeats = Repeats::default();

        for _ in 0..self.config.max_steps {
            let reply = self.call_model(&mut tier, role, cancel).await?;
            let Reply { text, calls, native, stop, .. } = reply;
            self.session.append("assistant_message", json!({"text": text, "calls": calls, "native": native}))?;
            self.messages.push(Message::Assistant { text: text.clone(), calls: calls.clone(), native });

            if !calls.is_empty() {
                let answers = self.run_calls(&calls, input, cancel).await?;
                let step_wrote = dedupe(answers.iter().flat_map(|a| a.wrote.clone()));
                let mut results: Vec<ToolResult> = answers.into_iter().map(|a| a.result).collect();
                if !step_wrote.is_empty() && !cancel.is_cancelled() {
                    let evidence = self.check_edit(&step_wrote, cancel).await;
                    self.attach(&mut results, &evidence)?;
                }
                wrote.extend(step_wrote);
                let stuck = repeats.record(&calls, &mut results);
                self.messages.push(Message::Tool { results });
                if cancel.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                if stuck {
                    return self.finish(Stop::NoProgress, text, Status::Inconclusive).await;
                }
                continue;
            }

            if stop == StopReason::MaxTokens && continues < MAX_CONTINUES {
                continues += 1;
                self.recovery("output was cut off; asking the model to continue")?;
                self.push_user("Your reply was cut off. Continue exactly where you stopped.", "recovery")?;
                continue;
            }

            // The model says it is done. Its word is not evidence.
            let mut changed = self.changed_this_turn().await;
            changed = dedupe(changed.into_iter().chain(wrote.iter().cloned()));
            if (changed.is_empty() && !self.unsnapshotted) || self.policy.mode == Mode::Plan {
                return self.finish(Stop::Done, text, Status::Skipped).await;
            }
            let mut evidence = Vec::new();
            // Files changed by shell commands or delegated agents have not been checked yet.
            let unseen = dedupe(changed.iter().filter(|p| !wrote.contains(*p)).cloned());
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
                return self.finish(Stop::Done, text, checks).await;
            }

            attempts.push(Attempt { diff: self.turn_diff().await, failure: note.clone() });
            let diff = self.session.put_blob(attempts.last().map_or("", |a| a.diff.as_str()).as_bytes())?;
            self.session.append("attempt_failed", json!({"goal": input, "backend": tier.spec, "diff_blob": diff, "evidence": evidence}))?;
            if attempts.len() < self.config.escalate_after.max(1) as usize || (escalated && attempts.len() < 2 * self.config.escalate_after.max(1) as usize) {
                self.push_user(&format!("The checks failed after your change. Fix the cause. If a failure existed before your change, say so and stop.\n\n{note}"), "verify")?;
                continue;
            }
            let stronger = if escalated || !escalates(&evidence) { None } else { self.router.escalation(&tier.spec).await };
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
        self.finish(Stop::StepLimit, String::new(), Status::Inconclusive).await
    }

    /// Put the evidence on the last result, where the model reads it next.
    fn attach(&mut self, results: &mut [ToolResult], evidence: &[Evidence]) -> Result<()> {
        if evidence.is_empty() {
            return Ok(());
        }
        let note = describe(evidence);
        let Some(last) = results.iter_mut().rev().find(|r| r.diff.is_some()) else { return Ok(()) };
        last.content.push_str(&format!("\n\n{note}"));
        let id = last.call_id.clone();
        self.record_checks(Some(&id), &note, evidence)
    }

    /// The recovery ladder. Nothing here ever picks a stronger model.
    async fn call_model(&mut self, tier: &mut Tier, role: Role, cancel: &CancellationToken) -> Result<Reply> {
        self.free_context(tier, false, cancel).await?;
        let mut retries = 0;
        let mut compactions = 0;
        loop {
            let started = Instant::now();
            let request = self.request(&tier.backend, role);
            let error = match stream_reply(&tier.backend, request, &self.live, cancel).await {
                Ok(mut reply) => {
                    self.unique_ids(&mut reply.calls);
                    self.bill(tier, reply.usage, started.elapsed())?;
                    return Ok(reply);
                }
                Err(error) => error,
            };
            let Error::Backend { kind, retry_after, .. } = &error else { return Err(error) };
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
                    if retries < MAX_RETRIES =>
                {
                    let wait = retry_after.unwrap_or(Duration::from_secs(1 << retries)).min(MAX_WAIT);
                    retries += 1;
                    self.recovery(&format!("{error}; trying again in {}s", wait.as_secs()))?;
                    tokio::select! {
                        () = cancel.cancelled() => return Err(Error::Cancelled),
                        () = tokio::time::sleep(wait) => {}
                    }
                }
                _ => {
                    let Some((spec, backend)) = self.router.fallback(&tier.spec).await else { return Err(error) };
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
            (Role::Plan, _) => "You are in plan mode: read only. Explore, then reply with a short numbered plan: what changes, in which files, how it will be checked, and any decision the user must make.",
            (_, true) => "No plan is approved yet, so edits are refused. Propose a short plan and stop.",
            _ => "",
        };
        let registry = if role == Role::Plan { self.registry.read_only() } else { self.registry.clone() };
        Request {
            system: self.prompt.with_note(note),
            messages: self.messages.clone(),
            tools: registry.specs(),
            max_tokens: backend.capabilities().max_output,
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
        let cost_usd = backends::price_usd(backend.provider(), backend.model(), &usage);
        let billing = match (backend.capabilities().local, &cost_usd) {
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
    async fn free_context(&mut self, tier: &Tier, force: bool, cancel: &CancellationToken) -> Result<()> {
        let caps = tier.backend.capabilities();
        let window = (caps.context_window as usize).saturating_sub(caps.max_output as usize).max(4_000);
        let limit = window * FULL_PERCENT / 100;
        let used = |engine: &Self| context::estimate(&engine.messages) + engine.prompt.len_chars() / 4;
        if !force && used(self) < limit {
            return Ok(());
        }
        let dropped = context::evict(&mut self.messages);
        if dropped > 0 {
            self.recovery(&format!("dropped {dropped} old tool outputs"))?;
        }
        if used(self) < limit && (dropped > 0 || !force) {
            return Ok(());
        }
        let summary = match self.summarise(tier, window * 2, cancel).await {
            Ok(summary) => summary,
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            // Losing the conversation to a bad summary is worse than carrying part of it as it is.
            Err(error) => {
                self.recovery(&format!("could not summarise ({error}); keeping the latest part of the conversation"))?;
                context::transcript(&self.messages, window)
            }
        };
        // A quarter of the window, so a pasted log survives as far as it can.
        let last_request = self
            .messages
            .iter()
            .rev()
            .find_map(|m| if let Message::User { text } = m { Some(prompt::cut(text, window)) } else { None })
            .unwrap_or_default();
        let todos: String = self.todos().iter().map(|t| format!("\n- [{}] {}", t.status, t.text)).collect();
        let packet = format!(
            "Your earlier conversation was replaced by this handoff. Files on disk are the truth: read before you edit.\n\n\
             {summary}\n\n## Task list{todos}\n\n## Latest request\n{last_request}"
        );
        self.recovery("rebuilt the context from a summary")?;
        self.reset_context(&packet)
    }

    async fn summarise(&mut self, current: &Tier, max_bytes: usize, cancel: &CancellationToken) -> Result<String> {
        let tier = match self.config.roles.contains_key(&Role::Compact) {
            true => {
                let (spec, backend) = self.router.for_role(Role::Compact).await?;
                Tier { spec, backend }
            }
            false => Tier { spec: current.spec.clone(), backend: current.backend.clone() },
        };
        let request = Request {
            system: vec![context::COMPACT_PROMPT.into()],
            messages: vec![Message::User { text: context::transcript(&self.messages, max_bytes) }],
            tools: Vec::new(),
            // Room for models that reason before they write.
            max_tokens: tier.backend.capabilities().max_output.min(8_000),
        };
        let started = Instant::now();
        let reply = stream_reply(&tier.backend, request, &LiveSink::null(), cancel).await?;
        self.bill(&tier, reply.usage, started.elapsed())?;
        if reply.stop != StopReason::EndTurn || reply.text.trim().is_empty() {
            return Err(Error::backend(tier.backend.provider(), BackendErrorKind::Malformed, "the summary was empty or cut off"));
        }
        Ok(reply.text)
    }

    fn reset_context(&mut self, packet: &str) -> Result<()> {
        self.session.append("context_reset", json!({"packet": packet}))?;
        self.messages = vec![Message::User { text: packet.into() }];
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
    for (index, attempt) in attempts.iter().enumerate().skip(attempts.len().saturating_sub(2)) {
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
) -> Result<Reply> {
    let provider = backend.provider().to_string();
    let mut reply =
        Reply { text: String::new(), calls: Vec::new(), native: None, usage: Usage::default(), stop: StopReason::EndTurn };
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
            None => return Err(Error::backend(&provider, BackendErrorKind::Transport, "the reply stopped early")),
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
                    reply.stop = stop;
                    return Ok(reply);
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
    /// Adds a nudge to the results once a step repeats; returns true when the turn should end.
    fn record(&mut self, calls: &[ToolCall], results: &mut [ToolResult]) -> bool {
        let mut key: String = calls.iter().map(|c| format!("{}{}", c.name, c.arguments)).collect();
        key.extend(results.iter().map(|r| r.content.as_str()));
        if key == self.last {
            self.count += 1;
        } else {
            self.last = key;
            self.count = 1;
        }
        if self.count >= MAX_REPEATS
            && let Some(result) = results.last_mut()
        {
            let nudge = format!("{}\n\n[You have made this exact call {} times with the same result. Do something different or explain what blocks you.]", result.content, self.count);
            *result = ToolResult { content: nudge, ..synthetic(&result.call_id, result.outcome, "") };
        }
        self.count >= 2 * MAX_REPEATS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeats_nudge_then_stop() {
        let calls = [ToolCall { id: "1".into(), name: "ls".into(), arguments: json!({}) }];
        let mut repeats = Repeats::default();
        let mut run = || {
            let mut results = vec![synthetic("1", Outcome::Success, "same")];
            let stop = repeats.record(&calls, &mut results);
            (stop, results[0].content.contains("exact call"))
        };
        let seen: Vec<_> = (0..6).map(|_| run()).collect();
        assert_eq!(seen[1], (false, false));
        assert_eq!(seen[2], (false, true));
        assert_eq!(seen[5], (true, true));
    }
}
