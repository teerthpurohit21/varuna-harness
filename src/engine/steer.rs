//! What the user says while a turn runs. A model reads it between two steps, an agent when its program
//! takes it. It is part of what was asked for from then on, and it moves no limit of the turn.

use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::attached::Brought;
use super::media::{attached_lines, named_in};
use super::model::Tier;
use super::{Engine, TurnOutcome, mention, push_user, take_back};
use crate::pending::Reader;
use crate::protocol::{Attachment, LiveEvent};
use crate::{Error, Result};

/// Words that nobody has answered yet.
pub(super) struct Said {
    typed: String,
    /// As they are in the conversation, with what the files say that went along.
    whole: String,
    files: usize,
}

impl Engine {
    /// Opens the user's messages to whoever works in this turn. A command, for the chat or for the shell, and
    /// one that names an agent and so starts it, wait until the turn is over. So does one with pictures when
    /// an agent works, which reads only text on the way.
    pub(super) fn reader(&self, to_agent: bool) -> Reader {
        let root = self.workspace.root().to_path_buf();
        let config = self.config.clone();
        let files = self.files.clone();
        self.pending.read_by(move |text| {
            let named = mention::named(text, &root, &config);
            !text.starts_with(['/', '!'])
                && named.is_ok_and(|jobs| jobs.is_empty())
                && !(to_agent && !files.named_in(text).is_empty())
        })
    }

    /// Before a step of a model: what was written since the last one, also added to its `task`.
    pub(super) async fn hear(
        &mut self,
        reader: &Reader,
        tier: &Tier,
        task: &mut String,
        cancel: &CancellationToken,
    ) -> Result<()> {
        // Without money the model is not asked again. And its answer about old failures decides whose
        // they are, so nothing else may come in between.
        if self.purse.is_empty() || self.old.is_open() || cancel.is_cancelled() {
            return Ok(());
        }
        self.tell_instructions()?;
        while let Some(text) = reader.next() {
            let brought = self.contents(&text, cancel).await;
            let labelled = self.files.named_in(&text).into_iter().map(|held| held.file);
            let named = brought.media.iter().map(|(_, file)| file.clone());
            let mut all: Vec<Attachment> = labelled.chain(named).collect();
            let has_files = !all.is_empty();
            all.extend(self.own.iter().cloned());
            if let Err(why) = self.fits(tier, &all)
                && has_files
            {
                self.pending.put_back(&text);
                let text = format!("Your last message waits until this is done. {why}");
                self.live.notice(text);
                continue;
            }
            let text = self.said(&text, brought).await?;
            append(task, &text);
        }
        self.hear_commands().await
    }

    /// An agent has read this in the middle of what it says.
    pub(super) async fn interrupted(&mut self, text: &str) -> Result<()> {
        let saved = self.save_words();
        saved.inspect_err(|_| self.pending.put_back(text))?;
        self.said(text, Brought::default()).await.map(drop)
    }

    /// What the agent that leads has said and done so far.
    fn save_words(&mut self) -> Result<()> {
        self.reports.catch_up(&mut self.session)?;
        let Some(part) = self.reports.lead.part() else {
            return Ok(());
        };
        let shown = self.reports.lead.unshown();
        self.push_answer(&part, &shown)
    }

    /// Whoever works has read this. It goes into the conversation here, and what is done from now on can
    /// be taken back without what was done before. Returns it with a line about each picture.
    pub(super) async fn said(&mut self, typed: &str, brought: Brought) -> Result<String> {
        let files = named_in(typed, &self.files, self.session.store());
        let mut attached = files.inspect_err(|_| self.pending.put_back(typed))?;
        attached.extend(brought.media);
        let text = typed.to_owned() + &attached_lines(&attached, None, None);
        let whole = text.clone() + &brought.text;
        let files: Vec<Attachment> = attached.into_iter().map(|(_, file)| file).collect();
        // At once, because the snapshot below takes a moment.
        self.live.send(LiveEvent::Message {
            text: typed.into(),
            events: self.session.events().len() as u64,
            files: files.clone(),
        });
        let changes = self.note_changes().await;
        let mut words = json!({"text": whole, "source": "user", "mid_turn": true});
        if whole != typed {
            words["typed"] = typed.into();
        }
        if !files.is_empty() {
            words["attachments"] = json!(files);
        }
        let recorded = changes.and_then(|now| {
            self.session.append("user_message", words)?;
            Ok(now)
        });
        let now = recorded.inspect_err(|_| self.pending.put_back(typed))?;
        self.own.extend(files.iter().cloned());
        self.unanswered.push(Said {
            typed: typed.into(),
            whole: whole.clone(),
            files: files.len(),
        });
        push_user(&mut self.messages, &whole, files);
        append(&mut self.goal, typed);
        match now {
            Some(snapshot) => self.begin_changes(snapshot).await?,
            // An agent goes on changing files without asking for a snapshot again.
            None if self.checkpoint.is_some() || self.unsnapshotted => {
                self.ensure_checkpoint(typed).await?;
            }
            None => {}
        }
        Ok(text)
    }

    /// After an error, words that got no answer wait again, in front of all that was written later. What
    /// the user stopped stays where it is, like the message that began the turn.
    pub(super) fn give_back(&mut self, outcome: Result<TurnOutcome>) -> Result<TurnOutcome> {
        let mut unanswered = std::mem::take(&mut self.unanswered);
        if matches!(outcome, Ok(_) | Err(Error::Cancelled)) {
            return outcome;
        }
        unanswered.reverse();
        unanswered.retain(|said| take_back(&mut self.messages, &said.whole, said.files));
        unanswered
            .iter()
            .for_each(|said| self.pending.put_back(&said.typed));
        for Said { whole, files, .. } in unanswered {
            let dropped = json!({"text": whole, "attached": files});
            self.session.append("message_dropped", dropped)?;
        }
        outcome
    }
}

fn append(request: &mut String, text: &str) {
    request.push_str("\n\n");
    request.push_str(text);
}
