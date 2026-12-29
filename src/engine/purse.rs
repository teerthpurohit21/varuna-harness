//! What a turn may cost. The helpers it starts pay from the same purse, so all of them keep to one limit.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::protocol::LiveSink;
use crate::session::CostRecord;

#[derive(Clone, Default)]
pub(super) struct Purse(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    /// In dollars. 0 means no limit.
    limit: f64,
    spent: f64,
    /// Models without a known price that the user knows about.
    unpriced: HashSet<String>,
    /// What helpers used, until the turn's own session has it.
    owed: Vec<CostRecord>,
}

impl Purse {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Every turn of the user starts with the whole limit.
    pub fn refill(&self, limit: f64) {
        let mut state = self.state();
        (state.limit, state.spent) = (limit, 0.0);
    }

    /// Whether the turn has cost more than it may.
    pub fn is_empty(&self) -> bool {
        let state = self.state();
        state.limit > 0.0 && state.spent > state.limit
    }

    /// What the turn may still cost. `None` when there is no limit.
    pub fn left(&self) -> Option<f64> {
        let state = self.state();
        (state.limit > 0.0).then(|| (state.limit - state.spent).max(0.0))
    }

    /// A limit does not need exact decimals. The session keeps those.
    pub fn pay(&self, cost: &CostRecord, live: &LiveSink) {
        let usd = cost.cost_usd.as_ref().and_then(|usd| usd.parse().ok());
        let mut state = self.state();
        state.spent += usd.unwrap_or(0.0);
        if cost.billing == "unknown"
            && state.limit > 0.0
            && state.unpriced.insert(cost.backend.clone())
        {
            live.notice(format!(
                "What {} costs is not known, so max_turn_usd cannot hold for it.",
                cost.backend
            ));
        }
    }

    pub fn owe(&self, cost: CostRecord) {
        self.state().owed.push(cost);
    }

    pub fn take_owed(&self) -> Vec<CostRecord> {
        std::mem::take(&mut self.state().owed)
    }
}
