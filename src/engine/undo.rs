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
    let mut done = Vec::new();
    let mut open: Option<String> = None;
    for event in events {
        let get = |key| text(&event.payload, key);
        match event.kind.as_str() {
            "checkpoint" => open = get("id"),
            "turn_changed" => done.extend(get("before").map(|before| Change {
                before,
                after: get("after"),
            })),
            "turn_ended" | "error" => open = None,
            // Going to a chosen checkpoint skips turns, so the order below it no longer holds.
            "undo" if event.payload["chosen"] == true => done.clear(),
            "undo" => drop(done.pop()),
            _ => {}
        }
    }
    done.extend(open.map(|before| Change {
        before,
        after: None,
    }));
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
        None => {
            let Some(change) = undoable(session.events()).pop() else {
                return Err(Error::Other(
                    "nothing to undo in this session. `varuna undo --list` shows every checkpoint"
                        .into(),
                ));
            };
            if let Some(after) = &change.after {
                refuse_later_edits(workspace, after, &change.before).await?;
            }
            change.before
        }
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

/// Restoring brings back whole files, so it would also throw away what the user did since.
async fn refuse_later_edits(workspace: &Workspace, after: &str, before: &str) -> Result<()> {
    let now = checkpoint::create(workspace, "before undo", "unknown").await?;
    let edited = checkpoint::changed(workspace, after, &now.id).await?;
    if edited.is_empty() {
        return Ok(());
    }
    let names: Vec<String> = edited
        .iter()
        .take(5)
        .map(|p| workspace.relative(p).display().to_string())
        .collect();
    Err(Error::Other(format!(
        "{} changed after that turn, so undo would lose those edits: {}. To go back anyway: undo {}",
        if edited.len() == 1 {
            "A file".into()
        } else {
            format!("{} files", edited.len())
        },
        names.join(", "),
        before.get(..12).unwrap_or(before)
    )))
}
