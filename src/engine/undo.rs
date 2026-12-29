//! Going back in a conversation: a message of the user and all that came of it, in the chat and in the
//! files, and forward again. The history keeps everything; `session::back` says what of it counts.
//!
//! What a user can do here is modelled on opencode (MIT, `licenses/opencode.txt`):
//! `packages/core/src/session/revert.ts` and `packages/tui/src/routes/session/index.tsx`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::text;
use crate::permissions::take_back::{Change, TakenBack, Why, short, take_back};
use crate::permissions::{checkpoint, held, is_secret};
use crate::session::back::{CAME_AGAIN, WENT_BACK};
use crate::session::{Event, Session};
use crate::workspace::Workspace;
use crate::{Error, Result};

/// The conversation after files were put back to a checkpoint that the user chose.
const NOTE: &str =
    "[I put the files back to an earlier state. Read a file again before you rely on it.]";
/// How many names a line gives before it only counts.
const MAX_NAMES: usize = 20;

/// A turn could not save how the files were.
pub(super) const NO_CHECKPOINT: &str = "no_checkpoint";

/// What came of `undo` and `redo`.
#[derive(Debug, Default)]
pub struct Undone {
    way: Way,
    /// What the user had written, to be changed and sent again. Only after going back to it.
    pub message: Option<Earlier>,
    /// How many messages went or came.
    pub messages: usize,
    pub changed: Vec<PathBuf>,
    pub left: Vec<(PathBuf, Why)>,
    /// A message whose files nobody knows, because they could not be saved before it.
    unknown: bool,
    /// The same for files that no checkpoint has.
    unseen: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Way {
    #[default]
    Back,
    /// The same, and the files stay as they are.
    ChatOnly,
    Again,
    /// To a checkpoint, with the conversation as it is.
    Files,
}

impl Undone {
    /// For the user. `undo` is what they write here to undo something.
    pub fn told(&self, undo: &str) -> String {
        let count = |n: usize, what: &str| match n {
            1 => format!("1 {what}"),
            n => format!("{n} {what}s"),
        };
        let files = count(self.changed.len(), "file");
        let messages = count(self.messages, "message");
        let mut said = match (self.way, self.changed.len()) {
            (Way::Files, _) => format!("{files} put back."),
            (Way::ChatOnly, _) => format!("{messages} taken back. The files stay as they are."),
            (Way::Back, 0) => format!("{messages} taken back."),
            (Way::Back, _) => format!("{messages} taken back, {files} put back."),
            (Way::Again, 0) => format!("{messages} brought back."),
            (Way::Again, _) => format!("{messages} brought back, {files} changed again."),
        };
        if self.unseen {
            said += "\nNobody knows whether files that git ignores were changed as well. Those stay as they are.";
        }
        if self.unknown {
            said += "\nThere was no undo point, so nobody knows which files were changed. They stay as they are.";
        }
        let mut reasons: Vec<&Why> = self.left.iter().map(|(_, why)| why).collect();
        reasons.sort();
        reasons.dedup();
        for why in reasons {
            let left = self.left.iter().filter(|(_, other)| other == why);
            let mut names: Vec<_> = left.map(|(path, _)| path.display().to_string()).collect();
            names.sort();
            let more = names.len().saturating_sub(MAX_NAMES);
            names.truncate(MAX_NAMES);
            let mut list = names.join(", ");
            if more > 0 {
                list += &format!(" and {more} more");
            }
            said += &match why {
                Why::ChangedSince => {
                    format!("\nChanged by you or another program since, so that stays: {list}")
                }
                Why::CutOff(before) => format!(
                    "\nThe work was cut off, so nobody knows whether these changes are yours. They stay: {list}\n\
                     To take them back too: {undo} {}",
                    short(before)
                ),
                Why::NotSaved => format!(
                    "\nNot covered by undo, because they were unreadable or too large: {list}"
                ),
                Why::NoCopy => format!(
                    "\nNot put back, because git ignores them and there is no copy from before: {list}"
                ),
                Why::TooLarge => format!(
                    "\nNot put back, because they are or were over 2 MB and not in git, and Varuna saves no such files: {list}"
                ),
                Why::Secret => format!(
                    "\nNot put back, because they may hold secrets, and Varuna saves none of those: {list}"
                ),
                Why::Repository => format!(
                    "\nNot put back, because they are in a repository of their own, and Varuna does not save that: {list}"
                ),
            };
        }
        said
    }
}

/// A message of the user, and what was done for it.
struct Turn {
    message: Earlier,
    /// The message as the model gets it.
    text: Option<String>,
    /// Where going back to it begins. The yes to a plan goes with the message that carries it out.
    from: u64,
    /// It is part of the conversation. One that failed at once was dropped from it.
    counts: bool,
    changes: Vec<Change>,
    /// What it changed that no checkpoint has, and why not.
    uncovered: Vec<(PathBuf, Why)>,
    /// It may have changed files that were not saved before.
    unknown: bool,
    /// The same for files that no checkpoint has.
    unseen: bool,
}

/// A message to go back to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Earlier {
    /// Its number in the session.
    pub at: u64,
    pub said: String,
    pub when: chrono::DateTime<chrono::Utc>,
    /// Files changed because of it.
    pub changed: bool,
}

/// What the user wrote, without what a hook or a skill added.
pub fn typed(message: &Event) -> Option<String> {
    text(&message.payload, "typed").or_else(|| text(&message.payload, "text"))
}

/// All that can be taken back, from the first message to the last.
fn turns(events: &[&Event]) -> Vec<Turn> {
    let mut turns: Vec<Turn> = Vec::new();
    // The checkpoint of a turn that has not ended.
    let mut open: Option<String> = None;
    let mut approved = None;
    let cut_off = |turns: &mut Vec<Turn>, before: Option<String>| {
        if let (Some(turn), Some(before)) = (turns.last_mut(), before) {
            turn.unseen = true;
            turn.changes.push(Change {
                before,
                after: None,
            });
        }
    };
    for event in events {
        let get = |key| text(&event.payload, key);
        let yes = std::mem::take(&mut approved);
        match event.kind.as_str() {
            super::PLAN_APPROVED => approved = Some(event.sequence),
            // Written between the two when the model is another one.
            "model" => approved = yes,
            "user_message" if get("source").as_deref() == Some("user") => {
                // A turn that is still open when the next one begins never ended.
                cut_off(&mut turns, open.take());
                turns.push(Turn {
                    message: Earlier {
                        at: event.sequence,
                        said: typed(event).unwrap_or_default(),
                        when: event.recorded_at,
                        changed: false,
                    },
                    text: get("text"),
                    from: yes.unwrap_or(event.sequence),
                    counts: true,
                    changes: Vec::new(),
                    uncovered: Vec::new(),
                    unknown: false,
                    unseen: false,
                });
            }
            // Also written for a question of Varuna's own.
            "message_dropped" => {
                // Several can go one after the other, the last one first.
                let last = turns.iter_mut().rfind(|turn| turn.counts);
                if let Some(turn) = last.filter(|turn| turn.text == get("text")) {
                    turn.counts = false;
                }
            }
            // The same one, with more in it. Only an open one can still go by it.
            "checkpoint" if get("instead_of").is_some() => {
                if open == get("instead_of") {
                    open = get("id");
                }
            }
            "checkpoint" => {
                cut_off(&mut turns, open.take());
                open = get("id");
            }
            "turn_changed" => {
                open = None;
                if let (Some(turn), Some(before)) = (turns.last_mut(), get("before")) {
                    match paths(&event.payload["uncovered"]) {
                        Ok(uncovered) => {
                            // Older versions do not say.
                            let large = paths(&event.payload["too_large"]).unwrap_or_default();
                            let with_reason =
                                uncovered
                                    .into_iter()
                                    .map(|path| match large.contains(&path) {
                                        true => (path, Why::TooLarge),
                                        false => (path, Why::NoCopy),
                                    });
                            turn.uncovered.extend(with_reason);
                        }
                        // Of an older version, which did not look for them.
                        Err(_) => turn.unseen = true,
                    }
                    turn.unseen |= event.payload["unseen"] == true;
                    let after = get("after");
                    // The same snapshot twice says that nothing was changed.
                    if after.as_ref() != Some(&before) {
                        turn.changes.push(Change { before, after });
                    }
                }
            }
            NO_CHECKPOINT => turns
                .iter_mut()
                .rev()
                .take(1)
                .for_each(|t| t.unknown = true),
            "turn_ended" | "error" => open = None,
            _ => {}
        }
    }
    cut_off(&mut turns, open);
    let has_changed = |turn: &Turn| !turn.changes.is_empty() || !turn.uncovered.is_empty();
    turns.retain(|turn| turn.counts || has_changed(turn));
    for turn in &mut turns {
        turn.message.changed = !turn.changes.is_empty();
    }
    turns
}

fn paths(list: &Value) -> serde_json::Result<Vec<PathBuf>> {
    serde_json::from_value(list.clone())
}

/// The messages that the user can go back to, from the first to the last.
pub fn earlier(session: &Session) -> Vec<Earlier> {
    let turns = turns(&session.now().events).into_iter();
    turns.map(|turn| turn.message).collect()
}

/// Take the last message back, or put all files back to a chosen checkpoint.
pub async fn undo(
    workspace: &Workspace,
    session: &mut Session,
    id: Option<&str>,
) -> Result<Undone> {
    if let Some(id) = id {
        return to_checkpoint(workspace, session, id).await;
    }
    let last = earlier(session).pop().ok_or_else(|| {
        Error::Other(
            "there is no message to take back. `varuna undo --list` shows every checkpoint".into(),
        )
    })?;
    back_to(workspace, session, last.at, true).await
}

/// Go back to before the message with this number.
pub async fn back_to(
    workspace: &Workspace,
    session: &mut Session,
    at: u64,
    with_files: bool,
) -> Result<Undone> {
    let mut turns = turns(&session.now().events);
    let place = turns.iter().position(|turn| turn.message.at == at);
    let gone =
        turns.split_off(place.ok_or_else(|| {
            Error::Other("that message is not in the conversation any more".into())
        })?);
    let Some(first) = gone.first() else {
        return Ok(Undone::default());
    };
    let changes = gone.iter().flat_map(|turn| turn.changes.iter().cloned());
    let changes: Vec<Change> = changes.filter(|_| with_files).collect();
    let mut taken = take_back(workspace, &changes, None).await?;
    if with_files {
        let named: BTreeSet<PathBuf> = taken.left.iter().map(|(path, _)| path.clone()).collect();
        let is_named = |path: &Path| path.ancestors().any(|path| named.contains(path));
        let mut reasons: BTreeMap<PathBuf, Why> = BTreeMap::new();
        for (path, why) in gone.iter().flat_map(|turn| turn.uncovered.iter().cloned()) {
            // The first message that changed it says how it was before all of them.
            reasons.entry(path).or_insert(why);
        }
        for (path, why) in &mut taken.left {
            if *why == Why::NotSaved && reasons.get(path) == Some(&Why::TooLarge) {
                *why = Why::TooLarge;
            }
        }
        reasons.retain(|path, _| !is_named(path));
        taken.left.extend(reasons);
    }
    let left = taken.left.iter_mut();
    left.for_each(|(path, why)| tell_apart(workspace, path, why));
    let mut event = files(&taken);
    event["to"] = first.from.into();
    event["message"] = first.message.at.into();
    event["with_files"] = with_files.into();
    session.append(WENT_BACK, event)?;
    Ok(Undone {
        way: if with_files { Way::Back } else { Way::ChatOnly },
        message: Some(first.message.clone()),
        messages: gone.iter().filter(|turn| turn.counts).count().max(1),
        changed: taken.files,
        left: taken.left,
        unknown: with_files && gone.iter().any(|turn| turn.unknown),
        unseen: with_files && gone.iter().any(|turn| turn.unseen),
    })
}

/// Cancel the last going back, as long as nothing new was said.
pub async fn redo(workspace: &Workspace, session: &mut Session) -> Result<Undone> {
    let there = count(session);
    let now = session.now();
    let Some(last) = now.open.last() else {
        return Err(Error::Other(
            "there is nothing to bring back. That ends with the next message".into(),
        ));
    };
    let undone = &last.payload;
    let change = text(undone, "before").map(|before| Change {
        before,
        after: text(undone, "after"),
    });
    let only: Vec<PathBuf> = serde_json::from_value(undone["files"].clone())?;
    let changes: Vec<Change> = change.into_iter().collect();
    let mut taken = take_back(workspace, &changes, Some(&only)).await?;
    // Undo has named them already, and they are as they were.
    let is_told = |why: &Why| matches!(why, Why::NotSaved | Why::NoCopy);
    taken.left.retain(|(_, why)| !is_told(why));
    session.append(CAME_AGAIN, files(&taken))?;
    Ok(Undone {
        way: Way::Again,
        messages: count(session).saturating_sub(there).max(1),
        changed: taken.files,
        left: taken.left,
        ..Undone::default()
    })
}

/// The messages in the conversation.
fn count(session: &Session) -> usize {
    let turns = turns(&session.now().events);
    turns.iter().filter(|turn| turn.counts).count()
}

fn files(taken: &TakenBack) -> Value {
    let left: Vec<&PathBuf> = taken.left.iter().map(|(path, _)| path).collect();
    let mut event = json!({"files": taken.files, "left": left});
    if let Some((before, after)) = &taken.around {
        event["before"] = before.as_str().into();
        event["after"] = after.as_str().into();
    }
    event
}

/// All files as they were then, whoever changed them since. The conversation stays, and is told.
async fn to_checkpoint(workspace: &Workspace, session: &mut Session, id: &str) -> Result<Undone> {
    let changed = checkpoint::restore(workspace, id).await?;
    let unsaved = checkpoint::uncovered(workspace, id).await?.into_iter();
    let unheld = held::elsewhere(workspace, id).await?.into_iter();
    session.append(
        "undo",
        json!({"checkpoint": id, "files": changed, "chosen": true}),
    )?;
    session.append("user_message", json!({"text": NOTE, "source": "undo"}))?;
    let unsaved = unsaved.map(|path| (path, Why::NotSaved));
    let unheld = unheld.map(|path| (path, Why::NoCopy));
    let mut left: Vec<(PathBuf, Why)> = unsaved.chain(unheld).collect();
    left.iter_mut()
        .for_each(|(path, why)| tell_apart(workspace, path, why));
    Ok(Undone {
        way: Way::Files,
        changed,
        left,
        ..Undone::default()
    })
}

/// Why nobody has a copy of this file, as far as it can still be seen.
fn tell_apart(workspace: &Workspace, path: &Path, why: &mut Why) {
    let root = workspace.root();
    let is_in_repository = || {
        let folders = path.ancestors().filter(|path| !path.as_os_str().is_empty());
        let mut marks = folders.map(|folder| root.join(folder).join(".git"));
        marks.any(|mark| mark.symlink_metadata().is_ok())
    };
    let is_large = || {
        let meta = root.join(path).symlink_metadata();
        meta.is_ok_and(|meta| meta.is_file() && meta.len() > checkpoint::MAX_UNTRACKED)
    };
    *why = match why {
        Why::ChangedSince | Why::CutOff(_) => return,
        _ if is_secret(path) => Why::Secret,
        _ if is_in_repository() => Why::Repository,
        Why::NotSaved if is_large() => Why::TooLarge,
        _ => return,
    };
}

impl super::Engine {
    /// `undo`, and everything here that goes by the conversation follows.
    pub async fn undo(&mut self, id: Option<&str>) -> Result<Undone> {
        self.close_interrupted()?;
        let undone = undo(&self.workspace, &mut self.session, id).await?;
        self.begin_from(super::past::Past::of(&self.session));
        Ok(undone)
    }

    pub async fn back_to(&mut self, at: u64, with_files: bool) -> Result<Undone> {
        self.close_interrupted()?;
        let undone = back_to(&self.workspace, &mut self.session, at, with_files).await?;
        self.begin_from(super::past::Past::of(&self.session));
        Ok(undone)
    }

    pub async fn redo(&mut self) -> Result<Undone> {
        self.close_interrupted()?;
        let undone = redo(&self.workspace, &mut self.session).await?;
        self.begin_from(super::past::Past::of(&self.session));
        Ok(undone)
    }

    /// The messages that the user can go back to, from the first to the last.
    pub fn earlier(&self) -> Vec<Earlier> {
        earlier(&self.session)
    }
}
