//! How a question reaches the user, whoever has it: our own loop, a model of a team, or another
//! vendor's agent that stops before a change. The same rules answer first, and the same person after them.
//!
//! That a yes for good also settles the questions that still wait, and that a no can carry what to do
//! instead, comes from `reply` in opencode's `packages/core/src/permission.ts` (MIT).

use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::{Approval, Approver, Decision, Lasts, Policy, Replaced, Saved, Wish};
use crate::protocol::{LiveSink, ToolCall};
use crate::tools::Subject;
use crate::workspace::Workspace;

/// What somebody wants to do, in Varuna's own terms. Whoever connects another agent translates into this.
pub struct Request<'a> {
    /// As a call of ours, because that is what the user is shown.
    pub call: &'a ToolCall,
    /// What it would touch, for the rules.
    pub subjects: &'a [Subject],
    /// What else it would do that the call does not show.
    pub more: &'a str,
    /// Why, in its own words. They are no fact.
    pub says: &'a str,
}

#[derive(Clone)]
pub struct Consent {
    pub policy: Policy,
    /// Where the one who asks works.
    pub workspace: Workspace,
    /// Named in the question when several work at once.
    pub who: Option<String>,
    pub approver: Arc<dyn Approver>,
    /// Where "always" is kept. `None` where nothing is.
    pub saved: Option<Saved>,
    /// Shared by everyone who can ask in one chat: a question waits until the one before it is answered.
    pub turn: Arc<tokio::sync::Mutex<()>>,
    /// Every question and its answer, for the session of the chat.
    pub records: UnboundedSender<Value>,
    pub live: LiveSink,
}

impl std::fmt::Debug for Consent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut shown = f.debug_struct("Consent");
        shown.field("who", &self.who).finish_non_exhaustive()
    }
}

impl Consent {
    /// The second is where every question and its answer arrives.
    pub fn new(
        policy: Policy,
        workspace: Workspace,
        approver: Arc<dyn Approver>,
        saved: Option<Saved>,
        live: LiveSink,
    ) -> (Self, UnboundedReceiver<Value>) {
        let (records, decided) = unbounded_channel();
        let consent = Self {
            policy,
            workspace,
            who: None,
            approver,
            saved,
            turn: Arc::default(),
            records,
            live,
        };
        (consent, decided)
    }

    /// Read before every message, because another chat may have changed the list, and a pull may have
    /// ended the trust in this project.
    pub fn load_saved(&self) {
        let Some(saved) = &self.saved else {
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

    /// For somebody who works beside others, on a copy of these files.
    pub fn for_helper(&self, copy: &Path, live: &LiveSink) -> crate::Result<Self> {
        Ok(Self {
            who: live.agent().map(String::from),
            workspace: self.workspace.copied_to(copy)?,
            live: live.clone(),
            ..self.clone()
        })
    }

    /// `Err` says why it may not. Dropping this takes the question back.
    pub async fn decide(&self, request: &Request<'_>) -> Result<(), String> {
        if self.reason_to_ask(request)?.is_none() {
            return Ok(());
        }
        let _turn = self.turn.lock().await;
        // The answer to somebody else's question may cover this one too.
        let Some(reason) = self.reason_to_ask(request)? else {
            return Ok(());
        };
        let call = request.call;
        let reason = self.named(call, &reason);
        let (name, subjects) = (&call.name, request.subjects);
        // What a run that nobody watches says is how to allow it before the next one.
        let rule = match self.approver.attended() {
            true => self.policy.useful_rule(name, subjects, &self.workspace),
            false => self.policy.useful_setting(name, subjects, &self.workspace),
        };
        let rule = rule.unwrap_or_default();
        let replaces = match (name.as_str(), subjects) {
            ("write", [Subject::Write(path), ..]) => Replaced::at(path).await,
            _ => None,
        };
        let wish = Wish {
            who: self.who.clone(),
            call: call.clone(),
            reason,
            more: request.more.into(),
            says: request.says.into(),
            lasts: self.lasts(self.is_for_later(&rule, call, request.subjects)),
            rule,
            replaces,
        };
        let told = wish.told();
        let approval = self.approver.approve(wish).await;
        let for_later = matches!(approval, Approval::Always(_));
        match approval {
            Approval::Once => self.record(call, "approved_once", &told),
            Approval::Session(rule) | Approval::Always(rule) => {
                self.record(call, "approved_session", &rule);
                self.allow(&rule, call, request.subjects, for_later);
            }
            Approval::Deny(why) => {
                self.record(call, "denied_by_user", &why);
                return Err(why);
            }
        }
        Ok(())
    }

    /// A question of a model that has nothing to do with permission. `None` when nobody can answer.
    pub async fn question(&self, text: &str, options: &[String]) -> Option<String> {
        let _turn = self.turn.lock().await;
        let who = self.who.as_deref();
        self.approver.question(who, text, options).await
    }

    /// How long an "always" can hold. `for_later` when later chats would not ask about it again.
    pub fn lasts(&self, for_later: bool) -> Lasts {
        match &self.saved {
            Some(saved) if for_later && self.approver.lasts() => match saved.counts() {
                true => Lasts::ForGood,
                false => Lasts::OnceTrusted(saved.clone()),
            },
            _ => Lasts::ThisChat,
        }
    }

    /// Whether this rule would answer the same call in a later chat.
    pub fn is_for_later(&self, rule: &str, call: &ToolCall, subjects: &[Subject]) -> bool {
        let later = self.policy.in_a_later_chat(rule);
        self.asked_again(&later, call, subjects).is_none()
    }

    /// `None` when a rule allows it, and an error when one refuses it.
    fn reason_to_ask(&self, request: &Request) -> Result<Option<String>, String> {
        let Request { call, subjects, .. } = request;
        match self.policy.decide(&call.name, subjects, &self.workspace) {
            Decision::Allow => Ok(None),
            Decision::Ask(reason) => Ok(Some(reason)),
            Decision::Deny(why) => {
                self.record(call, "deny", &why);
                Err(why)
            }
        }
    }

    /// `bash: run x` becomes `claude wants to run x`.
    fn named(&self, call: &ToolCall, reason: &str) -> String {
        let Some(who) = &self.who else {
            return reason.to_owned();
        };
        let tool = format!("{}: ", call.name);
        format!(
            "{who} wants to {}",
            reason.strip_prefix(&tool).unwrap_or(reason)
        )
    }

    fn allow(&self, rule: &str, call: &ToolCall, subjects: &[Subject], for_later: bool) {
        self.policy.allow_for_session(rule.to_owned());
        match self.asked_again(&self.policy, call, subjects) {
            Some(why) => self.live.notice(format!(
                "This is asked every time, also in this chat: {why}"
            )),
            None if for_later => self.keep(rule, call, subjects),
            None => {}
        }
    }

    /// For later chats too. What they would ask about all the same is not kept, and said.
    pub fn keep(&self, rule: &str, call: &ToolCall, subjects: &[Subject]) {
        let Some(saved) = &self.saved else {
            return;
        };
        let later = self.policy.in_a_later_chat(rule);
        if let Some(why) = self.asked_again(&later, call, subjects) {
            self.live
                .notice(format!("A later chat asks about this again: {why}"));
        } else if let Err(error) = saved.add(rule) {
            self.live.notice(format!(
                "{rule} is allowed only until this chat ends, because it could not be saved: {error}"
            ));
        }
    }

    fn asked_again(
        &self,
        policy: &Policy,
        call: &ToolCall,
        subjects: &[Subject],
    ) -> Option<String> {
        match policy.decide(&call.name, subjects, &self.workspace) {
            Decision::Allow => None,
            Decision::Ask(why) | Decision::Deny(why) => Some(why),
        }
    }

    /// Writes down what was decided. Everything that is asked and answered ends here.
    pub fn record(&self, call: &ToolCall, decision: &str, reason: &str) {
        let mut record = json!({"call_id": call.id, "decision": decision, "reason": reason});
        if let Some(who) = &self.who {
            record["agent"] = json!(who);
        }
        // The chat is gone only when nobody needs this any more.
        let _ = self.records.send(record);
    }
}

#[cfg(test)]
#[path = "consent_tests.rs"]
mod tests;
