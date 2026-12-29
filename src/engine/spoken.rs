//! What an agent says while the user speaks in between. Its answer comes only at its end, but what it said
//! before the user's words belongs before them, also in a chat that is opened again.

/// The words of one run of an agent.
#[derive(Default)]
pub(super) struct Spoken {
    text: String,
    /// How much of it is in the conversation already.
    saved: usize,
    /// How much of it is written down with the steps, to show the chat again.
    shown: usize,
}

impl Spoken {
    pub fn add(&mut self, text: &str) {
        self.text += text;
    }

    /// What it has said since the last time.
    pub fn part(&mut self) -> Option<String> {
        let part = self.text.get(self.saved..).unwrap_or_default().trim();
        self.saved = self.text.len();
        (!part.is_empty()).then(|| part.into())
    }

    /// What no step has followed yet, exactly as it came.
    pub fn unshown(&mut self) -> String {
        let words = self.text.get(self.shown..).unwrap_or_default().to_owned();
        self.shown = self.text.len();
        words
    }

    /// The end of what it said, or its answer when it never said that.
    pub fn end(&mut self, answer: &str) -> String {
        let words = self.unshown();
        match words.trim().is_empty() {
            true if !self.text.contains(answer.trim()) => answer.into(),
            _ => words,
        }
    }

    /// Its answer without what is in the conversation already. `None` when nothing is left.
    pub fn rest(&self, answer: &str) -> Option<String> {
        let text = &self.text;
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

    /// The parts before and after the user's words, when the agent gives this answer at its end.
    fn split(before: &str, after: &str, answer: &str) -> (Option<String>, Option<String>) {
        let mut spoken = Spoken::default();
        spoken.add(before);
        let part = spoken.part();
        spoken.add(after);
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

    #[test]
    fn the_end_is_what_no_step_has_followed_and_else_an_answer_that_was_never_said() {
        let mut spoken = Spoken::default();
        spoken.add("I look.\n");
        assert_eq!(spoken.unshown(), "I look.\n");
        assert_eq!(spoken.end("I look."), "", "it stands there already");
        assert_eq!(spoken.end("It is red."), "It is red.");
        spoken.add("\nIt is blue.");
        assert_eq!(spoken.end("I look. It is blue."), "\nIt is blue.");
    }
}
