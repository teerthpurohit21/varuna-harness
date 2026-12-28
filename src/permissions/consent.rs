//! How a question reaches the user, whoever has it: our own loop, a model of a team, or another
//! vendor's agent that stops before a change. The same rules answer first, and the same person after them.
//!
//! That a yes for good also settles the questions that still wait, and that a no can carry what to do
//! instead, comes from `reply` in opencode's `packages/core/src/permission.ts` (MIT).

use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;

use super::{Approval, Approver, Decision, Policy, Saved};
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
}

#[derive(Clone)]
pub struct Consent {
    pub policy: Policy,
    /// Where the one who asks works.
    pub workspace: Workspace,
    /// The user's own files, when that is a copy of them.
    pub original: Option<Workspace>,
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
    /// For somebody who works beside others, on a copy of these files.
    pub fn for_helper(&self, who: String, copy: &Path, live: &LiveSink) -> crate::Result<Self> {
        Ok(Self {
            who: Some(who),
            workspace: Workspace::at(copy)?,
            original: Some(self.workspace.clone()),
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
        let reason = self.named(call, &reason) + request.more;
        let place = self.place_of(request.subjects);
        let rule = self
            .policy
            .suggest_rule(&call.name, request.subjects, place);
        match self.approver.approve(call, &reason, &rule).await {
            Approval::Once => self.record(call, "approved_once", &reason),
            Approval::Session(rule) => {
                self.record(call, "approved_session", &rule);
                self.allow(&rule, call, request.subjects);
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
        let text = match &self.who {
            Some(who) => format!("{who} asks: {text}"),
            None => text.to_owned(),
        };
        self.approver.question(&text, options).await
    }

    /// `None` when a rule allows it, and an error when one refuses it.
    fn reason_to_ask(&self, request: &Request) -> Result<Option<String>, String> {
        let Request { call, subjects, .. } = request;
        match self
            .policy
            .decide(&call.name, subjects, self.place_of(subjects))
        {
            Decision::Allow => Ok(None),
            Decision::Ask(reason) => Ok(Some(reason)),
            Decision::Deny(why) => {
                self.record(call, "deny", &why);
                Err(why)
            }
        }
    }

    /// Whose rules hold. A copy is made from the user's files, and the agent in it is often told about
    /// those by their whole path. It may read them like its own.
    fn place_of(&self, subjects: &[Subject]) -> &Workspace {
        let in_original = |original: &&Workspace| {
            subjects.iter().all(|subject| {
                matches!(subject, Subject::Read(path)
                    if original.resolve(path).is_ok() && self.workspace.resolve(path).is_err())
            })
        };
        let original = self.original.as_ref().filter(in_original);
        original.unwrap_or(&self.workspace)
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

    fn allow(&self, rule: &str, call: &ToolCall, subjects: &[Subject]) {
        self.policy.allow_for_session(rule.to_owned());
        match self.asked_again(&self.policy, call, subjects) {
            Some(why) => self.live.notice(format!(
                "This is asked every time, also in this chat: {why}"
            )),
            None => self.keep(rule, call, subjects),
        }
    }

    /// For later chats too, when that is what the user was asked. What they would ask about all the
    /// same is not kept, and said.
    pub fn keep(&self, rule: &str, call: &ToolCall, subjects: &[Subject]) {
        let Some(saved) = self.saved.as_ref().filter(|_| self.approver.lasts()) else {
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
        match policy.decide(&call.name, subjects, self.place_of(subjects)) {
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
