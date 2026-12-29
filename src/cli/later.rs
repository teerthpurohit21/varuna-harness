//! What the user writes while something runs: the keys for it, and the words that say who reads it when.
//! The keys do what they do in opencode, `packages/tui/src/component/prompt/index.tsx`.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::chat::{Chat, Did};
use super::input::{SHELL, Typed};
use super::reply::MARGIN;
use super::text;
use crate::backends;
use crate::pending::When;

/// Said after ctrl-x, and the next key counts as long as it is there.
const KEEP: &str = "now enter, and it is sent when this is done. e opens your editor";
const EDIT: &str = "now e, and your editor opens with what is here";
/// So many messages are shown while they wait.
const MAX_SHOWN: usize = 3;

impl Chat {
    /// Keys for messages that wait. The outer `None` means that the key was for something else.
    pub(super) fn about_waiting(&mut self, key: &KeyEvent) -> Option<Option<Did>> {
        let keeps = self.told(KEEP);
        let begun = keeps || self.told(EDIT);
        if begun {
            self.hint = None;
        }
        // The agents above the box get the keys first when the user is among them.
        let alone = self.input.is_empty() && self.pointed.is_none();
        match key.code {
            KeyCode::Char('x') if key.modifiers == KeyModifiers::CONTROL => {
                self.hint(if self.busy { KEEP } else { EDIT });
            }
            KeyCode::Char('e') if begun && key.modifiers.is_empty() => {
                self.popup = None;
                return Some(Some(Did::Edit(None)));
            }
            KeyCode::Enter if keeps && self.busy && key.modifiers.is_empty() => {
                self.popup = None;
                let Typed::Send(message) = self.input.key(key) else {
                    return Some(None);
                };
                return Some(Some(Did::Kept(message)));
            }
            KeyCode::Enter if alone && self.busy => {
                self.pending.hurry();
            }
            KeyCode::Enter if alone && self.held => {
                self.held = false;
                return Some(self.pending.take_first().map(Did::Sent));
            }
            KeyCode::Up if alone && !self.pending.is_empty() => {
                if let Some(message) = self.pending.take_back() {
                    self.input.set(&message);
                }
                self.held &= !self.pending.is_empty();
            }
            _ => return None,
        }
        Some(None)
    }

    pub(super) fn waiting_rows(&self, wide: usize) -> Vec<String> {
        let all = self.pending.all();
        let shown = all.iter().take(MAX_SHOWN).map(|(message, when)| {
            let when = match when {
                _ if self.held => "held",
                _ if message.starts_with(['/', SHELL]) => "afterwards",
                When::NextStep => "next step",
                When::Afterwards => "afterwards",
            };
            let line = message.lines().next().unwrap_or_default();
            format!("{MARGIN}{when}: {line}")
        });
        let more = all.len().saturating_sub(MAX_SHOWN);
        let more = (more > 0).then(|| format!("{MARGIN}and {more} more"));
        let rows = shown.chain(more);
        rows.map(|row| self.paint.dim(&text::cut(&row, wide)))
            .collect()
    }

    /// What stands in the empty box.
    pub(super) fn invitation(&self) -> String {
        if self.input.is_for_shell() {
            return "a command, like git status. The model reads what it prints".into();
        }
        let text = match (self.busy, self.pending.is_empty()) {
            (false, _) if self.held => "enter sends what is held, up takes it back",
            (false, _) => "what shall we make?",
            (true, true) => return self.who_reads(),
            (true, false) if self.pending.can_hurry() => {
                "enter sends the first kept one at the next step, up takes back the last"
            }
            (true, false) => "up takes the last one back",
        };
        text.into()
    }

    fn who_reads(&self) -> String {
        let who = self.view.asker(None);
        let waits = |who: &str| backends::agent(who).is_some_and(|agent| !agent.takes_messages());
        if self.pending.is_read() {
            format!("write on, {who} reads it at its next step")
        } else if self.view.team.size() > 0 {
            "a team takes no messages, yours is sent when all are done".into()
        } else if waits(who) {
            format!("{who} takes no messages while it works, yours is sent when it is done")
        } else {
            "write the next message, it is sent when this is done".into()
        }
    }

    /// The two ways to send, while somebody reads between two steps.
    pub(super) fn ways_to_send(&self) -> Option<String> {
        if !self.busy || !self.pending.is_read() {
            return None;
        }
        let paint = self.paint;
        // Both do not fit in 80 columns, and the box says what enter does.
        let first = match self.view.team.size() {
            0 => "enter at the next step",
            _ => "↓ open an agent",
        };
        let keep = paint.accent("ctrl-x enter") + &paint.dim(" afterwards");
        Some(format!("{}   {keep}", paint.keys(first)))
    }
}

#[cfg(test)]
#[path = "later_tests.rs"]
mod tests;
