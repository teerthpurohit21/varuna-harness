//! What an agent says and changes while the user speaks in between. Its answer comes only at its end, but
//! what it said before the user's words belongs before them, also in a chat that is opened again.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::protocol::{LiveSink, Noted};

/// Listens to one run of an agent.
#[derive(Default)]
pub(super) struct Spoken {
    noted: Arc<Mutex<Noted>>,
    /// How much of it is in the conversation already.
    saved: usize,
}

impl Spoken {
    pub fn listen(&self, live: &LiveSink) -> LiveSink {
        live.noted_in(&self.noted)
    }

    /// What it has said since the last time.
    pub fn part(&mut self) -> Option<String> {
        let text = self.so_far();
        let part = text.get(self.saved..).unwrap_or_default().trim();
        self.saved = text.len();
        (!part.is_empty()).then(|| part.into())
    }

    /// The files that it says it has changed since the last time.
    pub fn edited(&self) -> Vec<String> {
        std::mem::take(&mut self.lock().edited)
    }

    fn so_far(&self) -> String {
        self.lock().text.clone()
    }

    fn lock(&self) -> MutexGuard<'_, Noted> {
        self.noted.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Its answer without what is in the conversation already. `None` when nothing is left.
    pub fn rest(&self, answer: &str) -> Option<String> {
        let text = self.so_far();
        // It can be its last message or all of them, and only the text as it came tells which.
        let before = text.trim_end().strip_suffix(answer.trim());
        if self.saved == 0 || before.is_none_or(|before| before.len() >= self.saved) {
            return Some(answer.into());
        }
        let rest = text.get(self.saved..).unwrap_or_default().trim();
        (!rest.is_empty()).then(|| rest.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::LiveEvent;

    /// The parts before and after the user's words, when the agent gives this answer at its end.
    fn split(before: &str, after: &str, answer: &str) -> (Option<String>, Option<String>) {
        let mut spoken = Spoken::default();
        let live = spoken.listen(&LiveSink::null());
        let say = |text: &str| live.send(LiveEvent::Text { text: text.into() });
        say(before);
        let part = spoken.part();
        say(after);
        (part, spoken.rest(answer))
    }

    fn parts(before: &str, after: &str) -> (Option<String>, Option<String>) {
        (Some(before.into()), Some(after.into()))
    }

    #[test]
    fn an_answer_that_is_the_last_message_is_whole() {
        let split = split("I paint it.\n", "\nIt is blue.\n", "It is blue.");
        assert_eq!(split, parts("I paint it.", "It is blue."));
    }

    #[test]
    fn an_answer_that_is_everything_is_saved_without_its_start() {
        let split = split(
            "I paint it.\n",
            "\nIt is blue.\n",
            "I paint it.\n\nIt is blue.",
        );
        assert_eq!(split, parts("I paint it.", "It is blue."));
    }

    #[test]
    fn a_message_goes_on_after_the_users_words() {
        let split = split("It is", " blue.", "It is blue.");
        assert_eq!(split, parts("It is", "blue."));
    }

    #[test]
    fn an_answer_that_was_never_shown_is_whole() {
        let split = split("It is", " blue.", "It is blue. Error: no money left");
        assert_eq!(split.1.as_deref(), Some("It is blue. Error: no money left"));
    }

    #[test]
    fn nothing_is_said_twice_and_nothing_empty() {
        assert_eq!(
            split("Done.\n", "\n", "Done."),
            (Some("Done.".into()), None)
        );
        assert_eq!(split("\n", "Done.", "Done."), (None, Some("Done.".into())));
        // Without a word in between it is as it always was, also when there is no answer.
        assert_eq!(split("", "", ""), (None, Some(String::new())));
    }
}
