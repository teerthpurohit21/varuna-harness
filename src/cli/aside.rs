//! `/btw` in the chat: a question beside the work. Its answer opens in the place of the box, can be copied,
//! and is gone when it is closed. After opencode, `packages/cli-rs/crates/tui/src/plugins/btw.rs`.

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::chat::{Chat, Seat};
use super::line::{Line, Lines};
use super::markdown::Markdown;
use super::panel::{Choice, Panel};
use super::question::Asked;
use super::reply::MARGIN;
use super::text;
use super::ui::{Paint, one_line, plain};
use crate::{Error, Result};

const NAMES: [&str; 2] = ["/btw", "/side"];
/// The place of `copy` among the choices.
pub(super) const COPY: usize = 1;

/// A question that has no answer yet.
pub(super) struct Beside {
    question: String,
    work: JoinHandle<Result<String>>,
    cancel: CancellationToken,
}

/// A question with its answer. The last one can be looked at again.
#[derive(Clone)]
pub(super) struct Answered {
    question: String,
    answer: String,
}

impl Drop for Beside {
    fn drop(&mut self) {
        self.cancel.cancel();
        // With it goes the program of an agent.
        self.work.abort();
    }
}

fn asked(message: &str) -> Option<&str> {
    let rest = NAMES.iter().find_map(|name| message.strip_prefix(name))?;
    let is_other = |c: char| !c.is_whitespace();
    (!rest.starts_with(is_other)).then(|| rest.trim())
}

/// What came of the question that waits. Safe to drop at any time.
pub(super) async fn answered(beside: &mut Option<Beside>) -> Result<Answered> {
    let Some(waiting) = beside else {
        return std::future::pending().await;
    };
    let answer = (&mut waiting.work).await;
    let question = std::mem::take(&mut waiting.question);
    *beside = None;
    let answer = answer.map_err(|error| Error::Other(format!("/btw stopped: {error}")))??;
    Ok(Answered { question, answer })
}

impl Chat {
    /// Whether this message was one, and is dealt with.
    pub(super) fn ask_beside(&mut self, message: &str) -> bool {
        let (Some(question), Some(aside)) = (asked(message), self.aside.clone()) else {
            return false;
        };
        if self.beside.is_some() {
            self.input.set(message);
            self.hint("the last side question has no answer yet");
        } else if !question.is_empty() {
            let cancel = CancellationToken::new();
            let (words, stop) = (question.to_owned(), cancel.clone());
            self.beside = Some(Beside {
                question: question.into(),
                work: tokio::spawn(async move { aside.answer(&words, &stop).await }),
                cancel,
            });
        } else if let Some(last) = self.answered.clone() {
            self.show_answer(last);
        } else {
            self.input.set("/btw ");
            self.hint("write the question behind it");
        }
        true
    }

    pub(super) fn answered_beside(&mut self, answered: Result<Answered>) {
        match answered {
            Ok(answered) => {
                self.answered = Some(answered.clone());
                self.show_answer(answered);
            }
            Err(error) => {
                let text = super::repl::refusal(self.paint, &error);
                self.say(&text);
            }
        }
    }

    fn show_answer(&mut self, Answered { question, answer }: Answered) {
        let choices = vec![Choice::new("close", "close"), Choice::new("copy", "copy")];
        let panel = Panel::new("/btw", choices).about(lines(&question, &answer, self.paint));
        let careful = !self.input.is_empty();
        self.popup = None;
        self.seat = Seat::Asked(Box::new(Asked::to_read(panel, answer, careful)));
    }

    /// The question that waits for its answer, for above the box.
    pub(super) fn beside_row(&self, wide: usize) -> Option<String> {
        let question = &self.beside.as_ref()?.question;
        let row = format!("{MARGIN}/btw, no answer yet: {}", one_line(question));
        Some(self.paint.dim(&text::cut(&row, wide)))
    }
}

fn lines(question: &str, answer: &str, paint: Paint) -> Lines {
    let mut lines = vec![Line::words(paint.dim(&one_line(question))), Line::blank()];
    let mut markdown = Markdown::default();
    for line in plain(answer).lines() {
        lines.extend(markdown.line(line, paint));
    }
    lines.extend(markdown.close(paint));
    lines
}

#[cfg(test)]
#[path = "aside_tests.rs"]
mod tests;
