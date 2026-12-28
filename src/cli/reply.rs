//! The words of a reply, set among the steps: where a blank line belongs, and where the speaker's mark.

use super::line::{Line, Lines};
use super::markdown::Markdown;
use super::ui::Paint;

/// Everything in the chat keeps this much room on the left, for the marks.
pub const MARGIN: &str = "  ";

#[derive(Clone)]
pub struct Reply {
    markdown: Markdown,
    /// The next words begin a new part of the reply, which gets the speaker's mark.
    fresh: bool,
    /// The last line was an empty one.
    spaced: bool,
    after: After,
}

/// What was shown last, to know where a blank line belongs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum After {
    Words,
    Work,
    /// The sections of a team, which stand apart from everything.
    Team,
}

impl Default for Reply {
    fn default() -> Self {
        Self {
            markdown: Markdown::default(),
            fresh: true,
            spaced: true,
            after: After::Words,
        }
    }
}

impl Reply {
    /// A new turn. The lines above it are still there.
    pub fn begin(&mut self) {
        *self = Self {
            spaced: self.spaced,
            ..Self::default()
        };
    }

    /// The lines of a finished answer. `mark` stands before the first one.
    pub fn whole(text: &str, mark: &str, paint: Paint) -> Lines {
        let mut reply = Self::default();
        let lines = text.trim().lines();
        let mut out: Lines = lines
            .flat_map(|line| reply.line(line, mark, paint))
            .collect();
        out.extend(reply.close(mark, paint));
        out
    }

    /// `mark` stands for whoever speaks.
    pub fn line(&mut self, line: &str, mark: &str, paint: Paint) -> Lines {
        let lines = self.markdown.line(line.trim_end(), paint);
        self.placed(lines, mark)
    }

    /// The end of a part of the reply.
    pub fn close(&mut self, mark: &str, paint: Paint) -> Lines {
        let lines = self.markdown.close(paint);
        self.placed(lines, mark)
    }

    /// What is still being written, as it will look when it is finished.
    pub fn unfinished(&self, line: &str, mark: &str, paint: Paint) -> Lines {
        let lines = self.markdown.clone().unfinished(line.trim_end(), paint);
        self.clone().placed(lines, mark)
    }

    /// Something about the work follows. Whether a blank line goes before it.
    pub fn work(&mut self) -> bool {
        let gap = match self.after {
            After::Words => !self.spaced,
            After::Work => false,
            After::Team => true,
        };
        self.step(After::Work);
        gap
    }

    /// The answer or the section of an agent follows. Whether a blank line goes before it.
    pub fn apart(&mut self) -> bool {
        let gap = !self.spaced;
        self.step(After::Team);
        gap
    }

    /// Something was shown that came from elsewhere, or as it was written. Whether a blank line was due.
    pub fn shown(&mut self, spaced: bool) -> bool {
        let due = self.after != After::Words && !self.spaced;
        self.after = After::Words;
        self.spaced = spaced;
        due
    }

    fn step(&mut self, after: After) {
        self.after = after;
        self.spaced = false;
        self.fresh = true;
    }

    fn placed(&mut self, lines: Lines, mark: &str) -> Lines {
        let mut out = Lines::new();
        for line in lines {
            if line.is_blank() {
                if !self.spaced || self.markdown.in_code() {
                    out.push(Line::blank());
                }
                self.spaced = true;
                self.after = After::Words;
                continue;
            }
            if self.after != After::Words && !self.spaced {
                out.push(Line::blank());
            }
            self.after = After::Words;
            self.spaced = false;
            let first = if std::mem::take(&mut self.fresh) {
                mark
            } else {
                MARGIN
            };
            out.push(line.behind(first, MARGIN));
        }
        out
    }
}
