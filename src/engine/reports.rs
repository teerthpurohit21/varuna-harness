//! What agents say and do while they work, and what the user is told meanwhile, as events of the session. It
//! is the agents' own account, and only `shown` reads it, to draw the chat again: no check, permission, cost or undo may rest on it.

use std::collections::BTreeMap;

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::spoken::Spoken;
use crate::Result;
use crate::protocol::{LiveEvent, LiveSink};
use crate::session::Session;

/// The payload is the event as it was sent to whoever showed the chat.
pub(super) const REPORT: &str = "agent_report";

pub(super) struct Reports {
    sender: UnboundedSender<LiveEvent>,
    arrived: UnboundedReceiver<LiveEvent>,
    /// What the agent says that leads the turn.
    pub lead: Spoken,
    /// What each other agent has said since its last step.
    said: BTreeMap<String, String>,
}

impl Default for Reports {
    fn default() -> Self {
        let (sender, arrived) = unbounded_channel();
        Self {
            sender,
            arrived,
            lead: Spoken::default(),
            said: BTreeMap::new(),
        }
    }
}

impl Reports {
    /// The same sink, for somebody whose work is written down here too.
    pub fn listen(&self, live: &LiveSink) -> LiveSink {
        live.kept_by(&self.sender)
    }

    /// The same for the engine itself, which puts its own steps into the session.
    pub fn listen_for_notices(&self, live: &LiveSink) -> LiveSink {
        live.notices_kept_by(&self.sender)
    }

    /// Waits for the next one. Dropping this loses none.
    pub async fn next(&mut self) -> Option<LiveEvent> {
        self.arrived.recv().await
    }

    pub fn write(&mut self, event: &LiveEvent, session: &mut Session) -> Result<()> {
        match event {
            LiveEvent::Text { text } => self.lead.add(text),
            LiveEvent::Agent { agent, event } if matches!(**event, LiveEvent::Text { .. }) => {
                if let LiveEvent::Text { text } = &**event {
                    self.said.entry(agent.clone()).or_default().push_str(text);
                }
            }
            // The size of the conversation. Whatever is being said goes on.
            LiveEvent::Context { .. } => {
                session.append(REPORT, serde_json::to_value(event)?)?;
            }
            event if stays(event) => {
                // It was said before this step.
                match event.member() {
                    Some(agent) => {
                        let said = self.said.remove(agent).unwrap_or_default();
                        save_words(Some(agent), said, session)?;
                    }
                    None => save_words(None, self.lead.unshown(), session)?,
                }
                session.append(REPORT, serde_json::to_value(event)?)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Everything that has arrived so far.
    pub fn catch_up(&mut self, session: &mut Session) -> Result<()> {
        while let Ok(event) = self.arrived.try_recv() {
            self.write(&event, session)?;
        }
        Ok(())
    }

    /// The same when the work has ended, so nothing more follows on what was said last.
    pub fn close(&mut self, session: &mut Session) -> Result<()> {
        self.catch_up(session)?;
        save_words(None, self.lead.unshown(), session)?;
        for (agent, said) in std::mem::take(&mut self.said) {
            save_words(Some(&agent), said, session)?;
        }
        Ok(())
    }
}

fn save_words(agent: Option<&str>, text: String, session: &mut Session) -> Result<()> {
    if text.trim().is_empty() {
        return Ok(());
    }
    let mut event = LiveEvent::Text { text };
    if let Some(agent) = agent {
        event = LiveEvent::Agent {
            agent: agent.into(),
            event: Box::new(event),
        };
    }
    session.append(REPORT, serde_json::to_value(&event)?)?;
    Ok(())
}

/// Whether it is a step in the conversation. The others only move while the work runs, are counted
/// elsewhere, or are in the session already.
fn stays(event: &LiveEvent) -> bool {
    match event {
        LiveEvent::Agent { event, .. } => stays(event),
        LiveEvent::ToolStart { .. }
        | LiveEvent::ToolEnd { .. }
        | LiveEvent::Answer { .. }
        | LiveEvent::Task { .. }
        | LiveEvent::Routing { .. }
        | LiveEvent::Verify { .. }
        | LiveEvent::Recovery { .. }
        | LiveEvent::Notice { .. }
        | LiveEvent::Error { .. } => true,
        LiveEvent::Text { .. }
        | LiveEvent::Thinking { .. }
        | LiveEvent::ToolOutput { .. }
        | LiveEvent::Usage { .. }
        | LiveEvent::Context { .. }
        | LiveEvent::Checking { .. }
        | LiveEvent::Waiting { .. }
        | LiveEvent::Message { .. }
        | LiveEvent::TurnEnd => false,
    }
}
