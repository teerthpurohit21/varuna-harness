//! Lines in a part of the window, which the reader can go back and forth in. They are broken into rows
//! only when they are shown, so a new window size changes nothing here.

use std::ops::Range;

use super::line::{Line, Lines};
use super::text::{self, Fit, Joint, Row};
use super::ui::Paint;

/// Older lines are let go. The session has all of them, and `--resume` shows them again.
const MAX_LINES: usize = 50_000;

#[derive(Default)]
pub struct Page {
    entries: Vec<Entry>,
    /// The first row in view, while the reader looks back. `None` follows the end.
    top: Option<Place>,
}

enum Entry {
    Line(Line),
    /// What an agent of a team is writing now, or only its name when it has finished. The lines of its
    /// answer are the entries after it.
    Agent {
        at: usize,
        answer: usize,
        /// Something stands right above it.
        gap: bool,
    },
}

/// A row of the page, whatever the width of the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Place {
    entry: usize,
    row: usize,
}

impl Place {
    /// The number of the line, from 0.
    pub fn line(self) -> usize {
        self.entry
    }
}

/// The part of the window that shows a page.
#[derive(Clone, Copy)]
pub struct Pane<'a> {
    pub paint: Paint,
    pub fit: Fit,
    pub height: usize,
    /// Lines that are still being written, after those of the page.
    pub open: &'a [Line],
    /// The rows of one agent of a team.
    pub agent: &'a dyn Fn(usize) -> Vec<Row>,
}

/// What is in view.
pub struct Sight {
    pub rows: Vec<(Place, Row)>,
    /// Lines below it.
    pub below: usize,
}

impl Page {
    /// Returns how many old lines were let go for them.
    pub fn add(&mut self, lines: Lines) -> usize {
        self.entries.extend(lines.into_iter().map(Entry::Line));
        let old = self.entries.len().saturating_sub(MAX_LINES);
        if old > 0 {
            self.entries.drain(..old);
            if let Some(top) = &mut self.top {
                top.entry = top.entry.saturating_sub(old);
            }
        }
        old
    }

    /// The place of an agent that has joined.
    pub fn add_agent(&mut self, at: usize) {
        let gap = match self.entries.last() {
            Some(Entry::Line(line)) => !line.ends_open(),
            Some(Entry::Agent { .. }) => true,
            None => false,
        };
        self.entries.push(Entry::Agent { at, answer: 0, gap });
    }

    /// Put the answer of an agent under its name, in place of an earlier one.
    pub fn answer(&mut self, agent: usize, lines: Lines) {
        let named = self
            .entries
            .iter_mut()
            .enumerate()
            .find_map(|(place, entry)| match entry {
                Entry::Agent { at, answer, .. } if *at == agent => {
                    Some((place, std::mem::replace(answer, lines.len())))
                }
                _ => None,
            });
        match named {
            Some((place, old)) => self.replace(place + 1..place + 1 + old, lines),
            None => {
                self.add(lines);
            }
        }
    }

    /// Other lines in place of some. Whatever is read below them stays in view.
    pub fn replace(&mut self, old: Range<usize>, lines: Lines) {
        let until = old.end.min(self.entries.len());
        let from = old.start.min(until);
        let more = lines.len();
        let lines = lines.into_iter().map(Entry::Line);
        self.entries.splice(from..until, lines);
        if let Some(top) = &mut self.top
            && top.entry >= until
        {
            top.entry = top.entry + more - (until - from);
        }
    }

    /// Whether what follows needs no blank line before it.
    pub fn ends_blank(&self) -> bool {
        match self.entries.last() {
            Some(Entry::Line(line)) => line.is_blank(),
            Some(Entry::Agent { .. }) => false,
            None => true,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn follows(&self) -> bool {
        self.top.is_none()
    }

    pub fn go_to_end(&mut self) {
        self.top = None;
    }

    pub fn go_to_start(&mut self) {
        self.top = Some(Place { entry: 0, row: 0 });
    }

    /// Stay here whatever arrives, until `go_to_end` or `settle`.
    pub fn stay(&mut self, pane: &Pane) {
        self.top = self.sight(pane).rows.first().map(|(place, _)| *place);
    }

    /// Follow the end again if it is in view.
    pub fn settle(&mut self, pane: &Pane) {
        if self.top.is_some() && self.sight(pane).below == 0 {
            self.top = None;
        }
    }

    /// Move by some rows, back when `by` is negative.
    pub fn scroll(&mut self, by: isize, pane: &Pane) {
        let Some((mut place, _)) = self.sight(pane).rows.first().cloned() else {
            return;
        };
        for _ in 0..by.unsigned_abs() {
            let moved = if by < 0 {
                self.before(place, pane)
            } else {
                self.after(place, pane)
            };
            match moved {
                Some(next) => place = next,
                None => break,
            }
        }
        self.top = Some(place);
        self.settle(pane);
    }

    /// Whether the pane cannot show all of it.
    pub fn taller(&self, pane: &Pane) -> bool {
        let mut left = pane.height;
        (0..self.total(pane)).any(|entry| {
            let rows = self.rows(entry, pane).len();
            let over = rows > left;
            left = left.saturating_sub(rows);
            over
        })
    }

    /// The rows that fill the pane, or all of them if there are fewer.
    pub fn sight(&self, pane: &Pane) -> Sight {
        if let Some(top) = self.top {
            let sight = self.from(top, pane);
            if sight.rows.len() == pane.height {
                return sight;
            }
        }
        let mut rows = Vec::new();
        for entry in (0..self.total(pane)).rev() {
            let own = self.rows(entry, pane).into_iter().enumerate().rev();
            rows.extend(own.map(|(row, text)| (Place { entry, row }, text)));
            if rows.len() >= pane.height {
                break;
            }
        }
        rows.truncate(pane.height);
        rows.reverse();
        Sight { rows, below: 0 }
    }

    fn from(&self, top: Place, pane: &Pane) -> Sight {
        let total = self.total(pane);
        let mut rows = Vec::new();
        for entry in top.entry..total {
            let own = self.rows(entry, pane);
            // It may have fewer rows than before, in a wider window.
            let skip = if entry == top.entry {
                top.row.min(own.len().saturating_sub(1))
            } else {
                0
            };
            for (row, text) in own.iter().enumerate().skip(skip) {
                if rows.len() == pane.height {
                    // The rest of a line that is cut by the lower edge counts as one.
                    let below = total - entry;
                    return Sight { rows, below };
                }
                rows.push((Place { entry, row }, text.clone()));
            }
        }
        Sight { rows, below: 0 }
    }

    /// The text from one place to another, as it was before it was broken into rows.
    pub fn copy(&self, from: (Place, usize), to: (Place, usize), pane: &Pane) -> String {
        let mut out = String::new();
        let mut place = Some(from.0);
        while let Some(now) = place.filter(|now| *now <= to.0) {
            let row = self.rows(now.entry, pane).into_iter().nth(now.row);
            let Some(row) = row else { break };
            let start = if now == from.0 { from.1 } else { 0 };
            let end = if now == to.0 { to.1 } else { usize::MAX };
            out += &text::slice(&row.text, start.max(row.lead), end);
            if now != to.0 {
                match row.joint {
                    Joint::End => {
                        out.truncate(out.trim_end_matches(' ').len());
                        out.push('\n');
                    }
                    Joint::Blank => out.push(' '),
                    Joint::Word | Joint::Edge => {}
                }
            }
            place = self.after(now, pane);
        }
        out.truncate(out.trim_end().len());
        out
    }

    /// Which agent's part of the page this is.
    pub fn agent_at(&self, place: Place) -> Option<usize> {
        match self.entries.get(place.entry) {
            Some(Entry::Agent { at, .. }) => Some(*at),
            _ => None,
        }
    }

    fn total(&self, pane: &Pane) -> usize {
        self.entries.len() + pane.open.len()
    }

    fn rows(&self, entry: usize, pane: &Pane) -> Vec<Row> {
        match self.entries.get(entry) {
            Some(Entry::Line(line)) => line.rows(pane.paint, pane.fit),
            Some(Entry::Agent { at, gap, .. }) => {
                let gap = gap.then(Row::default);
                gap.into_iter().chain((pane.agent)(*at)).collect()
            }
            None => {
                let open = pane.open.get(entry - self.entries.len());
                open.map_or_else(Vec::new, |line| line.rows(pane.paint, pane.fit))
            }
        }
    }

    fn before(&self, place: Place, pane: &Pane) -> Option<Place> {
        if place.row > 0 {
            return Some(Place {
                row: place.row - 1,
                ..place
            });
        }
        let earlier = (0..place.entry).rev();
        let mut earlier = earlier.map(|entry| (entry, self.rows(entry, pane).len()));
        let (entry, rows) = earlier.find(|(_, rows)| *rows > 0)?;
        Some(Place {
            entry,
            row: rows - 1,
        })
    }

    fn after(&self, place: Place, pane: &Pane) -> Option<Place> {
        if place.row + 1 < self.rows(place.entry, pane).len() {
            return Some(Place {
                row: place.row + 1,
                ..place
            });
        }
        let mut later = place.entry + 1..self.total(pane);
        let entry = later.find(|entry| !self.rows(*entry, pane).is_empty())?;
        Some(Place { entry, row: 0 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Window {
        width: usize,
        height: usize,
        open: Vec<Line>,
        agent: Vec<&'static str>,
    }

    impl Window {
        fn new(width: usize, height: usize) -> Self {
            Self {
                width,
                height,
                open: Vec::new(),
                agent: Vec::new(),
            }
        }

        fn with<T>(&self, look: impl FnOnce(&Pane) -> T) -> T {
            let agent = |_| self.agent.iter().map(|row| Row::new(*row)).collect();
            look(&Pane {
                paint: Paint::none(),
                fit: Fit {
                    room: self.width,
                    edge: Some(self.width + 1),
                },
                height: self.height,
                open: &self.open,
                agent: &agent,
            })
        }

        fn show(&self, page: &Page) -> Vec<String> {
            let rows = self.with(|pane| page.sight(pane).rows);
            rows.into_iter().map(|(_, row)| row.text).collect()
        }

        fn below(&self, page: &Page) -> usize {
            self.with(|pane| page.sight(pane).below)
        }

        fn scroll(&self, page: &mut Page, by: isize) {
            self.with(|pane| page.scroll(by, pane));
        }
    }

    fn page(lines: std::ops::Range<usize>) -> Page {
        let mut page = Page::default();
        page.add(lines.map(|n| Line::words(format!("line {n}"))).collect());
        page
    }

    #[test]
    fn the_end_is_in_view_until_the_reader_goes_back() {
        let mut page = page(0..9);
        let window = Window::new(20, 3);
        assert_eq!(window.show(&page), ["line 6", "line 7", "line 8"]);
        window.scroll(&mut page, -2);
        assert_eq!(window.show(&page), ["line 4", "line 5", "line 6"]);
        assert_eq!(window.below(&page), 2);

        page.add(vec![Line::words("new")]);
        assert_eq!(window.show(&page), ["line 4", "line 5", "line 6"]);
        assert_eq!(window.below(&page), 3);
        window.scroll(&mut page, 99);
        assert!(page.follows());
        assert_eq!(window.show(&page), ["line 7", "line 8", "new"]);
    }

    #[test]
    fn going_back_ends_at_the_first_line() {
        let mut page = page(0..5);
        let window = Window::new(20, 3);
        window.scroll(&mut page, -99);
        assert_eq!(window.show(&page), ["line 0", "line 1", "line 2"]);
        // Nothing to go back to, so the end stays in view.
        let mut short = Page::default();
        short.add(vec![Line::words("one")]);
        window.scroll(&mut short, -5);
        assert!(short.follows());
    }

    #[test]
    fn a_new_width_keeps_the_line_that_was_read() {
        let mut page = Page::default();
        page.add(vec![Line::words("one two three four five six"); 9]);
        page.add(vec![Line::words("last")]);
        let narrow = Window::new(9, 4);
        narrow.scroll(&mut page, -6);
        let before = narrow.show(&page);
        let wide = Window::new(40, 4);
        assert_eq!(wide.show(&page)[0], "one two three four five six");
        assert_eq!(narrow.show(&page), before);
    }

    #[test]
    fn what_is_being_written_can_be_scrolled_like_the_rest() {
        let mut page = page(0..3);
        let mut window = Window::new(20, 2);
        window.open = vec![Line::words("open a"), Line::words("open b")];
        assert_eq!(window.show(&page), ["open a", "open b"]);
        window.scroll(&mut page, -1);
        assert_eq!(window.show(&page), ["line 2", "open a"]);
        // The line is finished, and another one has begun.
        page.add(std::mem::take(&mut window.open));
        window.open = vec![Line::words("open c")];
        assert_eq!(window.show(&page), ["line 2", "open a"]);
    }

    #[test]
    fn an_answer_stands_under_its_name_and_moves_nothing_that_is_read() {
        let mut page = page(0..1);
        let mut window = Window::new(20, 3);
        window.agent = vec!["claude", "writing"];
        page.add_agent(7);
        page.add((1..9).map(|n| Line::words(format!("line {n}"))).collect());
        window.scroll(&mut page, -2);
        let read = window.show(&page);
        assert_eq!(read, ["line 4", "line 5", "line 6"]);

        window.agent = vec!["claude"];
        page.answer(7, vec![Line::words("one"), Line::words("two")]);
        assert_eq!(window.show(&page), read);
        page.answer(7, vec![Line::words("other")]);
        assert_eq!(window.show(&page), read);
        window.scroll(&mut page, -99);
        window.height = 5;
        assert_eq!(
            window.show(&page),
            ["line 0", "", "claude", "other", "line 1"]
        );
    }

    #[test]
    fn copied_text_is_what_was_written() {
        let mut page = Page::default();
        page.add(vec![
            Line::words("one two three").behind("● ", "  "),
            Line::code("a  =  b").behind("  ", "  "),
            Line::words("end").behind("  ", "  "),
        ]);
        let window = Window::new(9, 9);
        let text = window.with(|pane| {
            let rows = page.sight(pane).rows;
            let (first, last) = (rows[0].0, rows[rows.len() - 1].0);
            page.copy((first, 0), (last, 4), pane)
        });
        assert_eq!(text, "one two three\na  =  b\nen");
    }

    #[test]
    fn old_lines_are_let_go_and_the_reader_stays() {
        let mut page = page(0..MAX_LINES);
        let window = Window::new(20, 2);
        window.scroll(&mut page, -3);
        let read = window.show(&page);
        page.add(vec![Line::words("new"); 10]);
        assert_eq!(page.len(), MAX_LINES);
        assert_eq!(window.show(&page), read);
    }
}
