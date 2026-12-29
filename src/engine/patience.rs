//! How long one model call is waited for when the network, a limit or a busy server stops it.
//! The pauses are translated from opencode's `packages/core/src/model-retry.ts` (Copyright (c) 2025
//! opencode, MIT, see `licenses/opencode.txt`).

use std::time::Duration;

use crate::error::spell;
use crate::{BackendErrorKind, Error};

const FIRST: Duration = Duration::from_secs(2);
const LONGEST: Duration = Duration::from_secs(10);
/// No request leaves this computer, so there is nobody to spare.
const LONGEST_OFFLINE: Duration = Duration::from_secs(30);
const TRIES: u32 = 10;
/// Each of these has already taken minutes.
const TIMEOUTS: u32 = 3;
/// Each of these is paid for like a good reply.
const GARBLED: u32 = 4;
/// After this many pauses, or for a longer one, a provider that the user set up takes over.
const SWITCH_AFTER: u32 = 4;
const SWITCH_WAIT: Duration = Duration::from_secs(60);

/// The waits of one model call.
#[derive(Default)]
pub(super) struct Patience {
    limit: Duration,
    waited: Duration,
    tries: u32,
    timeouts: u32,
    offline: u32,
}

/// The limit when `max_wait_secs` is not set. `attended`: somebody sees the wait and can stop it.
pub(super) fn usual(attended: bool) -> Duration {
    Duration::from_secs(if attended { 3_600 } else { 600 })
}

impl Patience {
    pub(super) fn new(limit: Duration) -> Self {
        Self {
            limit,
            ..Self::default()
        }
    }

    /// The next pause before the same model is asked again. `asked` is what the server wants.
    pub(super) fn pause(
        &mut self,
        kind: BackendErrorKind,
        asked: Option<Duration>,
    ) -> Option<Duration> {
        // So that many agents that were stopped together do not all come back together.
        let spread = f64::from(uuid::Uuid::new_v4().as_bytes()[0]) / 255.0;
        let pause = self.next(kind, asked, 0.8 + 0.4 * spread)?;
        self.waited += pause;
        match kind {
            // A lost network has its own count, so the same line may also drop a reply now and then.
            BackendErrorKind::Offline => self.offline += 1,
            BackendErrorKind::Timeout => self.timeouts += 1,
            _ => self.tries += 1,
        }
        Some(pause)
    }

    fn next(
        &self,
        kind: BackendErrorKind,
        asked: Option<Duration>,
        spread: f64,
    ) -> Option<Duration> {
        use BackendErrorKind::*;
        let (count, most, longest) = match kind {
            Offline => (self.offline, u32::MAX, LONGEST_OFFLINE),
            RateLimit | Transport => (self.tries, TRIES, LONGEST),
            Malformed => (self.tries, GARBLED, LONGEST),
            Timeout => (self.timeouts, TIMEOUTS, LONGEST),
            Auth | ContextOverflow | InvalidRequest | NoAccess | Spent | TooDear | Unavailable => {
                return None;
            }
        };
        let left = self.limit.saturating_sub(self.waited);
        let asked = asked.unwrap_or_default();
        if count >= most || left.is_zero() || asked > left {
            return None;
        }
        // It has reached its longest well before the tenth.
        let growing = FIRST * 2_u32.pow(count.min(TRIES));
        let growing = growing.mul_f64(spread).min(longest);
        Some(growing.max(asked).min(left))
    }

    /// Whether to look for another provider before the next pause. Once for each reason to wait, because
    /// looking takes time too.
    pub(super) fn is_long(&self, kind: BackendErrorKind, asked: Option<Duration>) -> bool {
        let count = match kind {
            BackendErrorKind::Offline => self.offline,
            _ => self.tries,
        };
        self.next(kind, asked, 1.0).is_none()
            || asked.is_some_and(|asked| asked > SWITCH_WAIT)
            || count == SWITCH_AFTER
    }

    /// Another provider starts with all its tries. What was waited still counts.
    pub(super) fn switched(&mut self) {
        *self = Self {
            waited: self.waited,
            ..Self::new(self.limit)
        };
    }

    /// How many pauses there were.
    pub(super) fn count(&self) -> u32 {
        self.tries + self.timeouts + self.offline
    }

    pub(super) fn gave_up(&self, error: Error) -> Error {
        if self.waited.is_zero() {
            return error;
        }
        let limit = match self.waited >= self.limit {
            true => ", the most that max_wait_secs allows",
            false => "",
        };
        error.and(&format!(
            "Gave up after waiting {}{limit}.",
            spell(self.waited)
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use BackendErrorKind::*;

    const HOUR: Duration = Duration::from_secs(3600);

    /// The pauses in seconds until there are no more.
    fn pauses(patience: &mut Patience, kind: BackendErrorKind) -> Vec<f64> {
        std::iter::from_fn(|| patience.pause(kind, None))
            .map(|pause| pause.as_secs_f64())
            .take(500)
            .collect()
    }

    /// Each pause is its share of the growing one: a little less or more, and never above `longest`.
    fn grows(pauses: &[f64], longest: f64) {
        for (n, pause) in pauses.iter().enumerate() {
            let whole = 2.0 * 2_f64.powi(i32::try_from(n).unwrap());
            let least = 0.8 * whole.min(longest);
            let most = (1.2 * whole).min(longest);
            assert!((least..=most).contains(pause), "{n}: {pauses:?}");
        }
    }

    #[test]
    fn a_busy_server_is_asked_ten_more_times() {
        for kind in [RateLimit, Transport] {
            let pauses = pauses(&mut Patience::new(HOUR), kind);
            assert_eq!(pauses.len(), 10, "{kind:?}");
            grows(&pauses, 10.0);
        }
    }

    #[test]
    fn a_lost_network_is_waited_out_up_to_the_limit() {
        let mut patience = Patience::new(HOUR);
        let offline = pauses(&mut patience, Offline);
        let (last, rest) = offline.split_last().unwrap();
        grows(rest, 30.0);
        assert!(*last <= 30.0);
        let total: f64 = offline.iter().sum();
        assert!((total - 3600.0).abs() < 0.001, "{total}");
        assert_eq!(patience.pause(Transport, None), None, "the hour is over");
    }

    #[test]
    fn a_lost_network_does_not_use_up_the_other_tries() {
        let mut patience = Patience::new(HOUR);
        for _ in 0..20 {
            patience.pause(Offline, None).unwrap();
        }
        assert_eq!(pauses(&mut patience, Transport).len(), 10);
    }

    #[test]
    fn what_costs_minutes_or_money_is_tried_less_often() {
        assert_eq!(pauses(&mut Patience::new(HOUR), Timeout).len(), 3);
        assert_eq!(pauses(&mut Patience::new(HOUR), Malformed).len(), 4);
    }

    #[test]
    fn nothing_is_waited_for_that_waiting_cannot_solve() {
        for kind in [Auth, InvalidRequest, ContextOverflow, Unavailable] {
            let soon = Some(Duration::from_secs(1));
            assert_eq!(Patience::new(HOUR).pause(kind, soon), None, "{kind:?}");
        }
    }

    #[test]
    fn the_server_says_how_long_unless_that_is_too_long() {
        let secs = Duration::from_secs;
        let mut patience = Patience::new(secs(100));
        let mut asked = |wait| patience.pause(RateLimit, Some(secs(wait)));
        assert_eq!(asked(70), Some(secs(70)));
        assert_eq!(asked(31), None, "70 of the 100 are gone");
        assert_eq!(asked(29), Some(secs(29)));
        // A server that wants no pause gets one all the same.
        let none = Patience::new(HOUR).pause(RateLimit, Some(Duration::ZERO));
        assert!(none.unwrap() >= Duration::from_millis(1600));
    }

    #[test]
    fn no_patience_at_all_is_possible() {
        assert_eq!(
            pauses(&mut Patience::new(Duration::ZERO), Offline),
            [0.0; 0]
        );
    }

    #[test]
    fn giving_up_says_how_long_it_waited() {
        let mut patience = Patience::new(Duration::from_secs(600));
        let error = || Error::backend("groq", Offline, "no network.");
        assert_eq!(patience.gave_up(error()).to_string(), "groq: no network.");
        pauses(&mut patience, Offline);
        assert_eq!(
            patience.gave_up(error()).to_string(),
            "groq: no network. Gave up after waiting 10 min, the most that max_wait_secs allows."
        );
        let mut patience = Patience::new(HOUR);
        patience.pause(RateLimit, Some(Duration::from_secs(75)));
        assert_eq!(
            patience.gave_up(error()).to_string(),
            "groq: no network. Gave up after waiting 1 min 15 s."
        );
    }
}
