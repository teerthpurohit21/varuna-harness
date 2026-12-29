//! What the user says while a turn runs. A model reads it between two steps, an agent when its program
//! takes it. It is part of what was asked for from then on, and it moves no limit of the turn.

use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::spoken::Spoken;
use super::{Engine, TurnOutcome, mention, take_back};
use crate::pending::Reader;
use crate::protocol::LiveEvent;
use crate::{Error, Result};

impl Engine {
    /// Opens the user's messages to whoever works in this turn. A command is for the chat, and one that
    /// names an agent starts that agent, so both wait for a turn of their own.
    pub(super) fn reader(&self) -> Reader {
        let root = self.workspace.root().to_path_buf();
        let config = self.config.clone();
        self.pending.read_by(move |text| {
            let named = mention::named(text, &root, &config);
            !text.starts_with('/') && named.is_ok_and(|jobs| jobs.is_empty())
        })
    }

    /// Before a step of a model: what was written since the last one, also added to its `task`.
    pub(super) async fn hear(
        &mut self,
        reader: &Reader,
        task: &mut String,
        cancel: &CancellationToken,
    ) -> Result<()> {
        // Without money the model is not asked again. And its answer about old failures decides whose
        // they are, so nothing else may come in between.
        if self.purse.is_empty() || self.old.is_open() || cancel.is_cancelled() {
            return Ok(());
        }
        while let Some(text) = reader.next() {
            self.said(&text).await?;
            append(task, &text);
        }
        Ok(())
    }

    /// An agent has read this in the middle of what it says.
    pub(super) async fn interrupted(&mut self, spoken: &mut Spoken, text: &str) -> Result<()> {
        self.credit(spoken.edited());
        let part = spoken.part();
        let saved = part.map_or(Ok(()), |part| self.push_answer(&part));
        saved.inspect_err(|_| self.pending.put_back(text))?;
        self.said(text).await
    }

    /// Whoever works has read this. It goes into the conversation here, and what is done from now on can
    /// be taken back without what was done before.
    pub(super) async fn said(&mut self, text: &str) -> Result<()> {
        // At once, because the snapshot below takes a moment.
        self.live.send(LiveEvent::Message {
            text: text.into(),
            events: self.session.events().len() as u64,
        });
        let changes = self.note_changes().await;
        let recorded = changes.and_then(|now| self.push_user(text, "user").map(|()| now));
        let now = recorded.inspect_err(|_| self.pending.put_back(text))?;
        append(&mut self.goal, text);
        self.unanswered.push(text.into());
        match now {
            Some(snapshot) => self.begin_changes(snapshot).await,
            // An agent goes on changing files without asking for a snapshot again.
            None if self.checkpoint.is_some() || self.unsnapshotted => {
                self.ensure_checkpoint(text).await
            }
            None => Ok(()),
        }
    }

    /// After an error, words that got no answer wait again, in front of all that was written later. What
    /// the user stopped stays where it is, like the message that began the turn.
    pub(super) fn give_back(&mut self, outcome: Result<TurnOutcome>) -> Result<TurnOutcome> {
        let mut unanswered = std::mem::take(&mut self.unanswered);
        if matches!(outcome, Ok(_) | Err(Error::Cancelled)) {
            return outcome;
        }
        unanswered.reverse();
        unanswered.retain(|text| take_back(&mut self.messages, text));
        unanswered
            .iter()
            .for_each(|text| self.pending.put_back(text));
        for text in unanswered {
            self.session
                .append("message_dropped", json!({"text": text}))?;
        }
        outcome
    }
}

fn append(request: &mut String, text: &str) {
    request.push_str("\n\n");
    request.push_str(text);
}
