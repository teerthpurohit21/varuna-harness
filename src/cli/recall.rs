//! A chat that is opened again, drawn from what was saved of it with the same cards as while it ran.

use std::time::Instant;

use super::chat::Chat;
use super::commands::ending;
use super::ui::plain;
use crate::engine::Engine;
use crate::engine::shown::{Shown, shown};
use crate::protocol::LiveEvent;
use crate::session::Event;

/// Show an earlier conversation: all that was said and done in it, and the tasks that remained.
pub(super) fn recall(chat: &mut Chat, engine: &Engine) {
    chat.input.files.bring_back(engine.labelled());
    let now = engine.session.now();
    let moments = shown(&now.events);
    let first = moments.first().map(|moment| moment.at);
    let begun = Instant::now();
    let mut time = begun;
    let mut messages = 0;
    for moment in moments {
        // Every step took as long as it did then. A clock that was set back makes it nothing at worst.
        let since = first.and_then(|first| (moment.at - first).to_std().ok());
        time = begun.checked_add(since.unwrap_or_default()).unwrap_or(time);
        match moment.what {
            Shown::Asked(text, files) => {
                end(chat, time);
                messages = 1;
                chat.echo_with(&text, &files);
                chat.mark(moment.sequence.saturating_sub(1));
                chat.view.begin(time);
            }
            Shown::Answered { agent, call_id } => {
                chat.view.waited(agent.as_deref(), &call_id, time);
            }
            Shown::Live(event) => {
                messages += usize::from(matches!(event, LiveEvent::Message { .. }));
                chat.take_at(&event, time);
                // Saved in one piece, so the next words are another message.
                if matches!(event, LiveEvent::Text { .. }) {
                    let rest = chat.view.close_message();
                    chat.show(rest);
                }
            }
            Shown::Ended(outcome) => {
                end(chat, time);
                let (paint, unchecked) = (chat.paint, chat.view.unchecked());
                let line = |outcome| {
                    ending(
                        paint,
                        &engine.workspace,
                        &outcome,
                        Some(messages),
                        unchecked,
                    )
                };
                if let Some(line) = outcome.and_then(line) {
                    chat.say(&line);
                }
            }
        }
    }
    end(chat, time);
    if !now.open.is_empty() {
        chat.say("");
        let text = "  what followed was taken back, and /redo brings it again";
        chat.say(&chat.paint.dim(text));
    }
    if let Some(warning) = engine.warning() {
        chat.say("");
        chat.say(&chat.paint.yellow(&format!("  {}", plain(&warning))));
    }
}

/// Tokens of the conversation after its last answer, and how many fit.
pub(super) fn context(events: &[&Event]) -> Option<(u64, u64)> {
    let sizes = shown(events).into_iter().rev();
    let mut sizes = sizes.filter_map(|moment| match moment.what {
        Shown::Live(LiveEvent::Context { used, window }) => Some((used, window)),
        _ => None,
    });
    sizes.next()
}

fn end(chat: &mut Chat, time: Instant) {
    let last = chat.view.end(time);
    chat.show(last);
}

#[cfg(test)]
#[path = "recall_tests.rs"]
mod tests;
