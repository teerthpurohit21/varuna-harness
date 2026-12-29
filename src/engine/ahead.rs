//! A summary that is written while the work goes on, before the conversation is too long, so that nobody
//! waits for it later. When and how is modelled on opencode's `packages/core/src/session/compaction.ts`
//! (Copyright (c) 2025 opencode, MIT, see `licenses/opencode.txt`).
//!
//! It covers everything before the last answer, which is what the provider has just read and can take
//! from its cache. It is kept until it is needed: using it at once would make every request after it dear.

use std::time::{Duration, Instant};

use futures::FutureExt;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::Engine;
use super::context::{self, Kept};
use super::model::Tier;
use super::patience::Patience;
use super::size::{Density, Room};
use super::summary::{Bill, Writing, price};
use crate::protocol::*;
use crate::session::CostRecord;
use crate::{BackendErrorKind, Error, Result, backends};

/// A provider keeps what it has read for five minutes. Later the whole conversation is paid for again.
const CACHED: Duration = Duration::from_secs(270);
/// After so many that came to nothing the next one is written when it is needed.
const MAX_FAILED: u32 = 2;

#[derive(Default)]
pub(super) struct Ahead {
    run: Option<Run>,
    /// Since the conversation was last shortened.
    failed: u32,
}

struct Run {
    /// It covers so many messages from the beginning.
    covers: usize,
    tier: Tier,
    bill: Bill,
    /// The session has its cost.
    charged: bool,
    task: JoinHandle<Result<String>>,
    wrote: Option<Result<String>>,
}

impl Drop for Run {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Run {
    async fn end(&mut self) -> &Result<String> {
        if self.wrote.is_none() {
            let ended = (&mut self.task).await;
            let crashed = |crash| Err(Error::Other(format!("the summary crashed: {crash}")));
            self.wrote = Some(ended.unwrap_or_else(crashed));
        }
        self.wrote.get_or_insert(Err(Error::Cancelled))
    }

    fn has_ended(&self) -> bool {
        self.wrote.is_some() || self.task.is_finished()
    }

    fn has_failed(&mut self) -> bool {
        self.has_ended() && self.end().now_or_never().is_some_and(Result::is_err)
    }
}

impl Engine {
    /// After an answer: begin a summary if the conversation is on its way to the limit. `used` is what the
    /// request took that was sent at `sent`, and `is_last` that nothing follows it in this turn.
    pub(super) async fn look_ahead(
        &mut self,
        tier: &Tier,
        role: Role,
        used: Usage,
        sent: Instant,
        is_last: bool,
        cancel: &CancellationToken,
    ) {
        let room = Room::of(&tier.backend.capabilities());
        let from = self.measured.and_then(|m| room.ahead_from(m.began));
        // One that is alone with a task has no next turn.
        let no_use = self.helper || is_last && !self.consent.approver.attended();
        if no_use || from.is_none_or(|from| self.context_size() < from) || sent.elapsed() > CACHED {
            return;
        }
        let density = self.density();
        if let Some(run) = &mut self.ahead.run {
            if run.has_failed() {
                self.ahead.failed += 1;
            } else if self.follows(&room, density).is_some() {
                return;
            }
            // The next thing that is written to the session says what is wrong with it.
            let _ = self.stop_ahead();
        }
        if self.ahead.failed >= MAX_FAILED {
            return;
        }
        // Whatever stops it, the summary is written later, when it is needed. That says why, too.
        let Ok(writing) = self.writing(tier, role, density, "", cancel).await else {
            return;
        };
        if self.is_affordable(&writing, used) {
            self.ahead.run = Some(Run {
                covers: self.messages.len(),
                tier: writing.tier.clone(),
                bill: writing.bill.clone(),
                charged: false,
                task: tokio::spawn(write(writing, self.live.clone())),
                wrote: None,
            });
        }
    }

    /// Whether what it costs at the most is left of the limit for one turn.
    fn is_affordable(&self, writing: &Writing, used: Usage) -> bool {
        let Some(left) = self.purse.left() else {
            return true;
        };
        let known = self.measured.map_or(0, |measured| measured.tokens) as u64;
        let most = match &writing.whole {
            Some((request, tokens)) => {
                // Only a provider that has just read from its cache does so again.
                let cached = if used.cache_read_tokens > 0 { known } else { 0 };
                Usage {
                    input_tokens: (*tokens as u64).saturating_sub(cached),
                    cache_read_tokens: cached,
                    output_tokens: request.max_tokens.into(),
                    ..Usage::default()
                }
            }
            None => {
                let caps = writing.tier.backend.capabilities();
                Usage {
                    input_tokens: known.min(caps.context_window.into()),
                    output_tokens: caps.max_output.into(),
                    ..Usage::default()
                }
            }
        };
        let tier = &writing.tier;
        let cost =
            backends::request_cost(&tier.spec, tier.backend.as_ref(), most, Duration::default());
        match cost.cost_usd.and_then(|usd| usd.parse::<f64>().ok()) {
            Some(usd) => usd <= left,
            None => matches!(cost.billing.as_str(), "subscription" | "local"),
        }
    }

    /// What came after the part that it covers, as it would stay. `None` when that is too much.
    fn follows(&self, room: &Room, density: Density) -> Option<Kept> {
        let run = self.ahead.run.as_ref()?;
        let after = self.messages.get(run.covers..)?;
        let kept = context::all_of(after, density.bytes(room.keep));
        let size = density.tokens(context::kept_bytes(after, &kept));
        (size <= room.follows).then_some(kept)
    }

    /// The summary written ahead and what stays beside it, if there is one that can be used. One that is
    /// still being written is waited for.
    pub(super) async fn written_ahead(
        &mut self,
        room: &Room,
        density: Density,
        cancel: &CancellationToken,
    ) -> Result<Option<(String, Kept)>> {
        let kept = self.follows(room, density);
        let (Some(run), Some(kept)) = (&mut self.ahead.run, kept) else {
            self.stop_ahead()?;
            return Ok(None);
        };
        if !run.has_ended() {
            self.live.send(LiveEvent::Checking {
                what: super::shorten::SHORTENING.into(),
            });
        }
        let ended = cancel.run_until_cancelled(run.end()).await;
        let wrote = ended.ok_or(Error::Cancelled)?.as_ref().ok().cloned();
        self.stop_ahead()?;
        if wrote.is_some() {
            self.tell_shortened(&[]);
        }
        Ok(wrote.map(|summary| (summary, kept)))
    }

    /// Write down what it cost, once it has ended.
    pub(super) fn settle_ahead(&mut self) -> Result<()> {
        match &mut self.ahead.run {
            Some(run) if run.has_ended() && !run.charged => {
                run.charged = true;
                let costs = run.bill.costs(&run.tier);
                self.charge_all(&costs)
            }
            _ => Ok(()),
        }
    }

    /// Nobody waits for it any more. What it used until now is paid for all the same.
    pub(super) fn stop_ahead(&mut self) -> Result<()> {
        self.settle_ahead()?;
        let Some(run) = self.ahead.run.take() else {
            return Ok(());
        };
        if run.charged {
            return Ok(());
        }
        run.task.abort();
        let costs = run.bill.costs(&run.tier);
        if let Some(price) = price(&costs) {
            self.live
                .notice(format!("stopped a summary that was being written, {price}"));
        }
        self.charge_all(&costs)
    }

    /// The same for one that is not done yet. A finished one costs nothing more and may still be of use.
    pub(super) fn stop_unfinished(&mut self) -> Result<()> {
        match &self.ahead.run {
            Some(run) if !run.has_ended() => self.stop_ahead(),
            _ => Ok(()),
        }
    }

    #[cfg(test)]
    pub(super) fn is_ahead(&self) -> bool {
        self.ahead.run.is_some()
    }

    /// And what the user was told about it, which can be between two turns.
    fn charge_all(&mut self, costs: &[CostRecord]) -> Result<()> {
        let charged = costs.iter().try_for_each(|cost| self.charge(cost));
        charged.and(self.reports.catch_up(&mut self.session))
    }

    /// The conversation begins anew, so what is known of it does not count any more.
    pub(super) fn forget_ahead(&mut self) -> Result<()> {
        let stopped = self.stop_ahead();
        self.ahead = Ahead::default();
        stopped
    }
}

impl Drop for Engine {
    /// Nothing goes on without the engine, and what was used is in the session.
    fn drop(&mut self) {
        // Nobody is left who could be told that the session cannot be written.
        let _ = self.stop_ahead();
    }
}

/// Runs beside the work, and says at its end what it was.
async fn write(mut writing: Writing, live: LiveSink) -> Result<String> {
    // Whoever stops it drops it.
    let never = CancellationToken::new();
    let mut patience = Patience::new(CACHED);
    let wrote = loop {
        let error = match writing.write(&never).await {
            Err(error) => error,
            wrote => break wrote,
        };
        let pause = match &error {
            Error::Backend {
                kind: BackendErrorKind::Malformed,
                ..
            } => None,
            Error::Backend {
                kind, retry_after, ..
            } => patience.pause(*kind, *retry_after),
            _ => None,
        };
        match pause {
            Some(pause) => tokio::time::sleep(pause).await,
            None => break Err(error),
        }
    };
    let price = price(&writing.bill.costs(&writing.tier));
    match (&wrote, price) {
        (Ok(_), price) => {
            let price = price.map(|price| format!(", {price}")).unwrap_or_default();
            live.notice(format!(
                "a summary is ready for when the conversation gets too long{price}"
            ));
        }
        (Err(_), Some(price)) => {
            live.notice(format!("a summary written ahead came to nothing, {price}"));
        }
        (Err(_), None) => {}
    }
    wrote
}
