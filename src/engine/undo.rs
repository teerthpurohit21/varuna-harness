//! Undo by whole turns. It follows the session's own events, so it also works after a restart or a crash.

use std::path::PathBuf;

use serde_json::json;

use super::text;
use crate::permissions::checkpoint;
use crate::session::{Event, Session};
use crate::workspace::Workspace;
use crate::{Error, Result};

pub(super) const NOTE: &str = "[I undid your last changes. Files are back to how they were before them.]";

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
            "turn_changed" => done.extend(get("before").map(|before| Change { before, after: get("after") })),
            "turn_ended" | "error" => open = None,
            // Going to a chosen checkpoint skips turns, so the order below it no longer holds.
            "undo" if event.payload["chosen"] == true => done.clear(),
            "undo" => drop(done.pop()),
            _ => {}
        }
    }
    done.extend(open.map(|before| Change { before, after: None }));
    done
}

/// Put files back to before the last turn that changed them, or to a chosen checkpoint.
pub async fn undo(workspace: &Workspace, session: &mut Session, id: Option<&str>) -> Result<Vec<PathBuf>> {
    let target = match id {
        Some(id) => id.to_string(),
        None => {
            let Some(change) = undoable(session.events()).pop() else {
                return Err(Error::Other("nothing to undo in this session. `varuna undo --list` shows every checkpoint".into()));
            };
            if let Some(after) = &change.after {
                refuse_later_edits(workspace, after, &change.before).await?;
            }
            change.before
        }
    };
    let changed = checkpoint::restore(workspace, &target).await?;
    session.append("undo", json!({"checkpoint": target, "files": changed, "chosen": id.is_some()}))?;
    session.append("user_message", json!({"text": NOTE, "source": "undo"}))?;
    Ok(changed)
}

/// Restoring brings back whole files, so it would also throw away what the user did since.
async fn refuse_later_edits(workspace: &Workspace, after: &str, before: &str) -> Result<()> {
    let now = checkpoint::create(workspace, "before undo", "unknown").await?;
    let edited = checkpoint::changed(workspace, after, &now.id).await?;
    if edited.is_empty() {
        return Ok(());
    }
    let names: Vec<String> = edited.iter().take(5).map(|p| workspace.relative(p).display().to_string()).collect();
    Err(Error::Other(format!(
        "{} changed after that turn, so undo would lose those edits: {}. To go back anyway: undo {}",
        if edited.len() == 1 { "A file".into() } else { format!("{} files", edited.len()) },
        names.join(", "),
        before.get(..12).unwrap_or(before)
    )))
}
