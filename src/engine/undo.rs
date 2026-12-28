//! Undo by whole turns. It follows the session's own events, so it also works after a restart or a crash.

use std::path::PathBuf;

use serde_json::json;

use super::text;
use crate::permissions::checkpoint;
use crate::session::{Event, Session};
use crate::workspace::Workspace;
use crate::{Error, Result};

pub(super) const NOTE: &str =
    "[I undid your last changes. Files are back to how they were before them.]";

#[derive(Debug)]
pub struct Undone {
    pub changed: Vec<PathBuf>,
    /// Could not be saved, so still as the last turn left them.
    pub not_restored: Vec<PathBuf>,
}

impl std::fmt::Display for Undone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.changed.len();
        write!(
            f,
            "{count} file{} put back.",
            if count == 1 { "" } else { "s" }
        )?;
        if self.not_restored.is_empty() {
            return Ok(());
        }
        let names: Vec<_> = self
            .not_restored
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        write!(
            f,
            "\nNot covered by undo, because they are unreadable, a repository of their own or too large: {}",
            names.join(", ")
        )
    }
}

struct Change {
    before: String,
    /// Missing when the process died during the turn.
    after: Option<String>,
}

/// Turns that changed files and were not undone yet, oldest first.
fn undoable(events: &[Event]) -> Vec<Change> {
    let mut done: Vec<Change> = Vec::new();
    let mut open: Option<String> = None;
    let cut_off = |before| Change {
        before,
        after: None,
    };
    for event in events {
        let get = |key| text(&event.payload, key);
        match event.kind.as_str() {
            // A turn that is still open when the next one begins never ended. `model` is what the
            // first turn after a restart writes, before anything in it can fail.
            "checkpoint" | "model" => {
                done.extend(open.take().map(cut_off));
                open = get("id");
            }
            "turn_changed" => {
                open = None;
                done.extend(get("before").map(|before| Change {
                    before,
                    after: get("after"),
                }));
            }
            "turn_ended" | "error" => open = None,
            "undo" => {
                done.extend(open.take().map(cut_off));
                // Back to before one of these turns undoes that turn and every later one. After any
                // other checkpoint their order no longer holds.
                let target = get("checkpoint").unwrap_or_default();
                let at = done.iter().rposition(|c| c.before.starts_with(&target));
                done.truncate(at.unwrap_or(0));
            }
            _ => {}
        }
    }
    done.extend(open.map(cut_off));
    done
}

/// Put files back to before the last turn that changed them, or to a chosen checkpoint.
pub async fn undo(
    workspace: &Workspace,
    session: &mut Session,
    id: Option<&str>,
) -> Result<Undone> {
    let target = match id {
        Some(id) => id.to_string(),
        None => last(workspace, undoable(session.events())).await?,
    };
    let changed = checkpoint::restore(workspace, &target).await?;
    let not_restored = checkpoint::uncovered(workspace, &target).await?;
    session.append(
        "undo",
        json!({"checkpoint": target, "files": changed, "chosen": id.is_some()}),
    )?;
    session.append("user_message", json!({"text": NOTE, "source": "undo"}))?;
    Ok(Undone {
        changed,
        not_restored,
    })
}

/// Where the newest of these turns began. Restoring brings back whole files, so it is refused when it
/// would also throw away what the user did since.
async fn last(workspace: &Workspace, mut turns: Vec<Change>) -> Result<String> {
    while let Some(Change { before, after }) = turns.pop() {
        let now = checkpoint::create(workspace, "before undo", "unknown").await?;
        let known = after.as_ref().unwrap_or(&before);
        let edited = checkpoint::changed(workspace, known, &now.id).await?;
        if edited.is_empty() {
            if after.is_some() {
                return Ok(before);
            }
            // Cut off before it changed anything, so there is an older one to undo.
            continue;
        }
        let count = match edited.len() {
            1 => "A file".into(),
            n => format!("{n} files"),
        };
        let why = match after {
            Some(_) => "changed after that turn, so undo would lose those edits",
            None => {
                "changed since that turn began. It was cut off, so nothing shows which changes are yours"
            }
        };
        let names: Vec<String> = edited
            .iter()
            .take(if after.is_some() { 5 } else { 20 })
            .map(|p| workspace.relative(p).display().to_string())
            .collect();
        return Err(Error::Other(format!(
            "{count} {why}: {}{}. To go back anyway: undo {}",
            names.join(", "),
            if names.len() < edited.len() {
                " and more"
            } else {
                ""
            },
            before.get(..12).unwrap_or(&before)
        )));
    }
    Err(Error::Other(
        "nothing to undo in this session. `varuna undo --list` shows every checkpoint".into(),
    ))
}
