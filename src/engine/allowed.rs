//! What the user has allowed: for the questions of a chat, for the later ones, and for `/permissions`.

use super::Engine;
use super::team::Gate;
use crate::Result;
use crate::permissions::{Consent, Holds};

impl Engine {
    /// To ask on behalf of this chat, by the rules as they are now.
    pub(super) fn consent(&self) -> Consent {
        Consent {
            policy: self.policy.clone(),
            live: self.reports.listen(&self.live),
            ..self.consent.clone()
        }
    }

    /// Read before every message, because another chat may have changed the list, and a pull may have
    /// ended the trust in this project.
    pub(super) fn load_saved(&self) {
        let Some(saved) = &self.consent.saved else {
            return;
        };
        let rules = match saved.rules() {
            Ok(rules) if saved.counts() => rules,
            Ok(_) => Vec::new(),
            Err(error) => {
                self.live
                    .notice(format!("Nothing you allowed for good counts now: {error}"));
                Vec::new()
            }
        };
        self.policy.set_saved(rules);
    }

    /// Into the session with what was asked, answered and done by others since the last time.
    pub(super) fn record_decided(&mut self) -> Result<()> {
        while let Ok(decided) = self.decided.try_recv() {
            self.session.append("permission", decided)?;
        }
        self.reports.catch_up(&mut self.session)
    }
}

/// Copies share what the user allowed, so one can be kept for `/permissions` while a turn has the engine.
impl Gate {
    /// What the user answered "always" to.
    pub fn allowed(&self) -> Result<Vec<(String, Holds)>> {
        let mut allowed = Vec::new();
        if let Some(saved) = &self.consent.saved {
            let holds = if saved.counts() {
                Holds::ForGood
            } else {
                Holds::NotNow
            };
            allowed.extend(saved.rules()?.into_iter().map(|rule| (rule, holds)));
        }
        let in_this_chat = self.consent.policy.session_rules();
        for rule in in_this_chat.into_iter().chain(self.rules()) {
            // One that is kept but does not count now can still hold in this chat.
            if !allowed
                .iter()
                .any(|(known, holds)| *known == rule && *holds != Holds::NotNow)
            {
                allowed.push((rule, Holds::ThisChat));
            }
        }
        Ok(allowed)
    }

    /// Ask about this again, in this chat and in later ones, and from now on also for agents at work.
    pub fn forget_allowed(&self, rule: &str) -> Result<()> {
        if let Some(saved) = &self.consent.saved {
            saved.remove(rule)?;
        }
        self.consent.policy.forget(rule);
        self.forget(rule);
        Ok(())
    }
}
