//! The mouse in the chat. The wheel goes back and forth, a click opens or picks, and dragging selects
//! text and copies it as it was written, not as it was broken into rows.

use std::time::Duration;

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

use super::chat::{Chat, Did, Seat};
use super::page::{Page, Pane, Place};
use super::text::{self, Row};
use super::{clipboard, panel};
use crate::protocol::Attachment;

/// Rows for one step of the wheel.
const WHEEL: isize = 3;

/// Text that is being selected. The page stands still meanwhile, whatever arrives.
pub struct Drag {
    /// It is in what a question is about, and not in the conversation.
    pub in_panel: bool,
    from: (Place, usize),
    to: (Place, usize),
    /// Where the button went down, and where the mouse is now: column and row of the window.
    start: (usize, usize),
    now: (usize, usize),
    /// The page followed its end before.
    followed: bool,
}

impl Drag {
    fn moved(&self) -> bool {
        self.now != self.start
    }

    fn ends(&self) -> ((Place, usize), (Place, usize)) {
        (self.from.min(self.to), self.from.max(self.to))
    }

    /// Show which part of a row is selected.
    pub fn mark(&self, place: Place, row: &mut Row) {
        let (from, to) = self.ends();
        if !self.moved() || place < from.0 || place > to.0 {
            return;
        }
        let wide = text::width(&row.text);
        let start = if place == from.0 { from.1 } else { 0 };
        let end = if place == to.0 { to.1 + 1 } else { wide };
        // Rows of a panel have their frame before the words, which `lead` counts.
        let start = start.max(row.lead);
        if start < end {
            row.text = text::inverted(&row.text, start, end.min(wide));
        }
    }
}

impl Chat {
    pub(super) fn mouse(&mut self, event: &MouseEvent) -> Option<Did> {
        let at = (usize::from(event.column), usize::from(event.row));
        match event.kind {
            MouseEventKind::ScrollUp => self.wheel(at, -WHEEL),
            MouseEventKind::ScrollDown => self.wheel(at, WHEEL),
            MouseEventKind::Down(MouseButton::Left) => self.press(at),
            MouseEventKind::Drag(MouseButton::Left) => self.drag_to(at),
            MouseEventKind::Up(MouseButton::Left) => {
                let Some(drag) = self.drag.take() else {
                    return self.click(at);
                };
                self.let_go(&drag);
                if !drag.moved() {
                    return self.click(at);
                }
            }
            _ => {}
        }
        None
    }

    fn wheel(&mut self, (_, row): (usize, usize), by: isize) {
        let place = &self.areas.panel;
        match &mut self.seat {
            Seat::Asked(asked) if place.rows.contains(&row) => {
                if place.long {
                    let height = place.body.len();
                    asked.panel.scroll(by, self.paint, place.wide, height);
                }
            }
            _ => self.scroll(by),
        }
        // The text moved under a mouse that stands still.
        if let Some(now) = self.drag.as_ref().map(|drag| drag.now) {
            self.drag_to(now);
        }
    }

    fn press(&mut self, at: (usize, usize)) {
        let in_panel = self.areas.panel.body.contains(&at.1);
        if !in_panel && !self.areas.page.contains(&at.1) {
            return;
        }
        let followed = self.on_text(in_panel, |page, pane| {
            let followed = page.follows();
            page.stay(pane);
            followed
        });
        let place = self.place(in_panel, at);
        self.drag = place.map(|place| Drag {
            in_panel,
            from: place,
            to: place,
            start: at,
            now: at,
            followed: followed.unwrap_or(false),
        });
    }

    fn drag_to(&mut self, at: (usize, usize)) {
        let Some(in_panel) = self.drag.as_ref().map(|drag| drag.in_panel) else {
            return;
        };
        let place = self.place(in_panel, at);
        if let Some(drag) = &mut self.drag {
            drag.now = at;
            drag.to = place.unwrap_or(drag.to);
        }
    }

    /// Go on in the direction of a mouse that is held beyond the edge.
    pub(super) fn drag_on(&mut self) {
        let Some(drag) = &self.drag else { return };
        let (in_panel, now, start) = (drag.in_panel, drag.now, drag.start);
        let (top, end) = self.rows_of(in_panel);
        // Nothing is above the first row of the window, so that one counts as beyond.
        let by = if now.1 < top.max(1) && now.1 != start.1 {
            -1
        } else if now.1 >= end {
            1
        } else {
            return;
        };
        self.on_text(in_panel, |page, pane| {
            page.scroll(by, pane);
            page.stay(pane);
        });
        self.drag_to(now);
    }

    /// The button is up again: copy what was selected, and let the page go on.
    fn let_go(&mut self, drag: &Drag) {
        let (from, to) = drag.ends();
        let text = self.on_text(drag.in_panel, |page, pane| {
            let to = (to.0, to.1 + 1);
            let text = drag.moved().then(|| page.copy(from, to, pane));
            if drag.followed {
                page.go_to_end();
            }
            text
        });
        let text = text.flatten().filter(|text| !text.trim().is_empty());
        if let Some(text) = text {
            self.copy(text);
        }
    }

    pub(super) fn copy(&mut self, text: String) {
        self.screen.copy(&text);
        self.copying = Some(tokio::spawn(async move { clipboard::copy(&text).await }));
    }

    fn click(&mut self, (column, row): (usize, usize)) -> Option<Did> {
        if self.areas.jump == Some(row) {
            self.with_page(|page, _| page.go_to_end());
            return None;
        }
        if self.areas.roster.contains(&row) {
            self.open_agent(self.areas.first_agent + row - self.areas.roster.start);
            return None;
        }
        if self.areas.todos.contains(&row) {
            self.fold_todos();
            return None;
        }
        if let Some(file) = self.file_under(row) {
            self.open_file(&file);
            return None;
        }
        if self.areas.page.contains(&row) && self.opened.is_none() {
            let place = self.place(false, (column, row));
            let agent = place.and_then(|(place, _)| self.page.agent_at(place));
            if let Some(at) = agent.filter(|_| row < self.areas.page.end) {
                self.open_agent(at);
            }
            return None;
        }
        let button = self.areas.panel.buttons.iter();
        let mut button = button
            .filter(|(_, rows, columns)| rows.contains(&row) && columns.contains(&column))
            .map(|(at, ..)| *at);
        let at = button.next()?;
        match std::mem::replace(&mut self.seat, Seat::Typing) {
            Seat::Asked(mut asked) => {
                // A click aimed at what stood here before answers nothing either. The mouse is no
                // sign of someone typing, so only the time on screen counts.
                let settled = asked.settled(Duration::MAX);
                let reply = settled.then(|| asked.panel.pick(at)).flatten();
                self.replied(asked, reply)
            }
            other => {
                self.seat = other;
                None
            }
        }
    }

    /// The file that this row of the window is about. The empty rows below the last line are about none.
    fn file_under(&mut self, row: usize) -> Option<Attachment> {
        let row = row.checked_sub(self.page_top())?;
        self.with_page(|page, pane| {
            let place = page.sight(pane).rows.get(row)?.0;
            page.file_at(place).cloned()
        })
    }

    /// The rows that show the text a selection is in.
    fn rows_of(&self, in_panel: bool) -> (usize, usize) {
        match in_panel {
            true => (self.areas.panel.body.start, self.areas.panel.body.end),
            false => (self.page_top(), self.areas.page.end),
        }
    }

    /// Do something with the text a selection is in. `None` when it has gone.
    fn on_text<T>(&mut self, in_panel: bool, act: impl FnOnce(&mut Page, &Pane) -> T) -> Option<T> {
        if !in_panel {
            return Some(self.with_page(act));
        }
        let place = &self.areas.panel;
        let pane = panel::pane(self.paint, place.wide, place.body.len());
        match &mut self.seat {
            Seat::Asked(asked) => Some(act(asked.panel.body(), &pane)),
            _ => None,
        }
    }

    /// What is under the mouse, or nearest to it.
    fn place(&mut self, in_panel: bool, (column, row): (usize, usize)) -> Option<(Place, usize)> {
        let (top, _) = self.rows_of(in_panel);
        let left = if in_panel { panel::LEFT } else { 0 };
        self.on_text(in_panel, |page, pane| {
            let rows = page.sight(pane).rows;
            let at = row.saturating_sub(top).min(rows.len().checked_sub(1)?);
            Some((rows[at].0, column.saturating_sub(left)))
        })
        .flatten()
    }
}

#[cfg(test)]
#[path = "mouse_tests.rs"]
mod tests;
