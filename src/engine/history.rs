//! What this chat has done to the files, told from the events of its session alone.

use serde_json::Value;

use super::undo::NO_CHECKPOINT;
use crate::session::Event;
use crate::session::back::{CAME_AGAIN, WENT_BACK, in_files, left_some};
use crate::verify::{History, Noted};

/// What was taken back is no part of it, unless it is still in the files.
pub(super) fn of(events: &[Event]) -> History {
    let mut history = History::default();
    let there = in_files(events);
    for (event, is_there) in events.iter().zip(there) {
        let id = |key: &str| event.payload[key].as_str();
        match event.kind.as_str() {
            "checkpoint" | "turn_changed" if !is_there => {}
            "checkpoint" => match id("id").zip(id("instead_of")) {
                Some((id, old)) => history.became(old, id, &noted(&event.payload)),
                None => {
                    if let Some(id) = id("id") {
                        history.began(id, noted(&event.payload));
                    }
                }
            },
            "turn_changed" => match id("after") {
                Some(id) => history.ended(id, noted(&event.payload)),
                None => history.lost(),
            },
            // Nothing can put that back.
            NO_CHECKPOINT => history.lost(),
            // Files that both have changed stay as they are, so the user's part cannot be told apart.
            WENT_BACK | CAME_AGAIN if left_some(event) => history.lost(),
            // To a chosen checkpoint.
            "undo" => {
                if let Some(id) = id("checkpoint")
                    && !history.back_to(id)
                    && events.iter().any(|event| names(event, id))
                {
                    // From a part that was taken back, with what the chat had done there.
                    history.lost();
                }
            }
            _ => {}
        }
    }
    history
}

/// Whether the chat knew the files as they are in this snapshot.
fn names(event: &Event, snapshot: &str) -> bool {
    let key = match event.kind.as_str() {
        "checkpoint" => "id",
        "turn_changed" => "after",
        _ => return false,
    };
    event.payload[key] == snapshot
}

/// Nothing for a session of an older version. The checks are run again then.
fn noted(payload: &Value) -> Noted {
    serde_json::from_value(payload["noted"].clone()).unwrap_or_default()
}
