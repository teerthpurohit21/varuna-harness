//! A command that the user runs from the chat. Whoever is next reads it, and what it printed.
//! How the model is told of it is as in opencode, `packages/core/src/session/runner/to-llm-message.ts`.

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::pipeline::finished;
use super::{Engine, push_user, synthetic};
use crate::config::Mode;
use crate::permissions::Decision;
use crate::protocol::{LiveEvent, Outcome, ToolCall, ToolResult};
use crate::tools::{Subject, bash};
use crate::vcs::forge::untrusted;
use crate::{Error, Result};

/// Where a message is from that tells of such a command.
pub(super) const OWN: &str = "command";
/// How the ids of such calls begin.
const ID: &str = "own-";

/// Whether the user ran it, who then wants to read what it printed.
pub fn is_own(call: &ToolCall) -> bool {
    call.id.starts_with(ID)
}

impl Engine {
    /// Nobody is asked, because the user wrote it. What Varuna or a rule never allows is refused here too:
    /// the output goes to the provider.
    pub async fn run_own(&mut self, command: &str, cancel: &CancellationToken) -> Result<()> {
        self.close_interrupted()?;
        let subjects = [Subject::Exec(command.into())];
        // To look only, or to plan first, is for the model.
        let mut policy = self.policy.clone().in_mode(Mode::Ask);
        policy.plan_pending = false;
        if let Decision::Deny(why) = policy.decide("bash", &subjects, &self.workspace) {
            return Err(Error::Permission(why));
        }
        let call = ToolCall {
            id: format!("{ID}{}", self.session.events().len()),
            name: "bash".into(),
            arguments: json!({"command": command}),
        };
        self.live.send(LiveEvent::ToolStart { call: call.clone() });
        let result = match bash::run_own(command, &self.tool_ctx(&call, cancel)).await {
            Ok(output) => finished(&call.id, output),
            Err(error) => synthetic(&call.id, Outcome::Error, error.to_string()),
        };
        let text = told(command, &result.content);
        let said = json!({"text": text, "source": OWN, "call": call, "result": result});
        self.live.send(LiveEvent::ToolEnd { result });
        self.session.append("user_message", said)?;
        push_user(&mut self.messages, &text, Vec::new());
        Ok(())
    }
}

fn told(command: &str, printed: &str) -> String {
    let printed = untrusted("the output of the command", printed);
    format!(
        "The user ran this shell command themselves:\n\n```\n{command}\n```\n\nIt printed:\n{printed}"
    )
}

/// The same card again, for whoever opens the chat later.
pub(super) fn shown(payload: &Value) -> Option<[LiveEvent; 2]> {
    let call = serde_json::from_value::<ToolCall>(payload["call"].clone()).ok()?;
    let result = serde_json::from_value::<ToolResult>(payload["result"].clone()).ok()?;
    Some([LiveEvent::ToolStart { call }, LiveEvent::ToolEnd { result }])
}

#[cfg(test)]
#[path = "own_tests.rs"]
mod tests;
