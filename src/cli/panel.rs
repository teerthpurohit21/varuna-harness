//! A question in the place of the input box: what it is about, and choices to go through with the arrow
//! keys. It knows nothing of who asked, or of the terminal.

use std::ops::Range;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::edge::{BETWEEN, Edge, SIDES, framed};
use super::input::{Input, Typed};
use super::line::Lines;
use super::page::{Page, Pane, Place};
use super::text::{self, Fit, Row};
use super::ui::{Paint, plain};

/// Rows of the line the user types in.
const MAX_LINE: usize = 4;
/// Blank columns between two buttons.
const GAP: usize = 1;
/// The most rows a list of choices takes from a panel of this height: half of it.
const LIST_SHARE: usize = 2;
const SECRET: &str = "••••••••";
/// Columns before the words: the bar and a blank.
pub const LEFT: usize = SIDES / 2;

pub struct Panel {
    title: String,
    /// Who asks.
    from: String,
    body: Page,
    choices: Vec<Choice>,
    /// Below each other with numbers, instead of as buttons.
    listed: bool,
    at: Option<usize>,
    /// Letters of the word for a choice, so far.
    typed: String,
    line: Option<Entry>,
    /// The choice that Escape stands for. Without one it goes back.
    escape: Option<usize>,
    /// Something to say for a moment, in place of the keys.
    pub hint: Option<String>,
}

#[derive(Default)]
pub struct Choice {
    label: String,
    /// What can be typed for it.
    words: Vec<String>,
    /// It needs words of the user's own, asked for with this.
    asks: Option<Ask>,
}

#[derive(Clone, Copy)]
struct Ask {
    label: &'static str,
    /// Nothing typed is an answer too.
    empty: bool,
}

/// The line for words of the user's own.
struct Entry {
    label: String,
    input: Input,
    hidden: bool,
    empty: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Reply {
    Picked(usize),
    Said(String),
    Back,
}

/// How the panel looks now, and what stands where in it.
pub struct Drawn {
    pub rows: Vec<Row>,
    pub cursor: Option<(usize, usize)>,
    /// Rows and columns of each choice.
    pub buttons: Vec<(usize, Range<usize>, Range<usize>)>,
    /// Rows of what the question is about.
    pub body: Range<usize>,
    /// There is more of it than these rows show.
    pub long: bool,
    /// There is no room for any of it, so nobody can have read it.
    pub unseen: bool,
}

impl Choice {
    /// `words` can be typed for it, parted by blanks.
    pub fn new(label: &str, words: &str) -> Self {
        Self {
            label: plain(label),
            words: words.split_whitespace().map(String::from).collect(),
            asks: None,
        }
    }

    /// Picking it opens a line. Sending that empty is an answer too.
    pub fn or_say(mut self, label: &'static str) -> Self {
        self.asks = Some(Ask { label, empty: true });
        self
    }

    /// Picking it opens a line that has to be filled in.
    pub fn say(mut self, label: &'static str) -> Self {
        self.asks = Some(Ask {
            label,
            empty: false,
        });
        self
    }
}

impl Panel {
    pub fn new(title: &str, choices: Vec<Choice>) -> Self {
        Self {
            title: title.into(),
            from: String::new(),
            body: Page::default(),
            at: (!choices.is_empty()).then_some(0),
            choices,
            listed: false,
            typed: String::new(),
            line: None,
            escape: None,
            hint: None,
        }
    }

    /// Choices from outside, one below the other with a number each.
    pub fn list(title: &str, options: &[String]) -> Self {
        let choices = options.iter().enumerate();
        let mut choices: Vec<Choice> = choices
            .map(|(n, option)| Choice::new(option, &(n + 1).to_string()))
            .collect();
        let own = Choice::new("something else", &(choices.len() + 1).to_string());
        choices.push(own.say("your own answer"));
        Self {
            listed: true,
            ..Self::new(title, choices)
        }
    }

    /// Only a line, with nothing to choose from. `hidden` is for keys and passwords.
    pub fn line(title: &str, label: &str, hidden: bool) -> Self {
        Self {
            line: Some(Entry {
                label: label.into(),
                input: Input::default(),
                hidden,
                empty: false,
            }),
            ..Self::new(title, Vec::new())
        }
    }

    pub fn from(mut self, who: &str) -> Self {
        self.from = plain(who);
        self
    }

    pub fn about(mut self, lines: Lines) -> Self {
        self.body.add(lines);
        self.body.go_to_start();
        self
    }

    /// Which choice is selected at first, if any.
    pub fn at(mut self, at: Option<usize>) -> Self {
        self.at = at;
        self
    }

    /// Escape stands for this choice.
    pub fn escaping_to(mut self, at: usize) -> Self {
        self.escape = Some(at);
        self
    }

    pub fn hidden(&self) -> bool {
        self.line.as_ref().is_some_and(|line| line.hidden)
    }

    pub fn key(&mut self, key: &KeyEvent) -> Option<Reply> {
        if self.line.is_some() {
            return self.writing(key);
        }
        let control = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => match self.escape {
                Some(at) => return self.pick(at),
                None => return Some(Reply::Back),
            },
            KeyCode::Enter => return self.at.and_then(|at| self.pick(at)),
            KeyCode::Left | KeyCode::BackTab if !self.listed => self.step(false),
            KeyCode::Right | KeyCode::Tab if !self.listed => self.step(true),
            KeyCode::Up | KeyCode::BackTab if self.listed => self.step(false),
            KeyCode::Down | KeyCode::Tab if self.listed => self.step(true),
            KeyCode::Backspace => {
                self.typed.pop();
            }
            KeyCode::Char(letter) if !control => self.letter(letter),
            _ => {}
        }
        None
    }

    /// Something else that was typed or pasted is words of the user's own, if they are wanted.
    pub fn paste(&mut self, text: &str) {
        if self.line.is_none() {
            let typed = std::mem::take(&mut self.typed);
            self.open_line(&typed);
        }
        if let Some(line) = &mut self.line {
            line.input.paste(text);
        }
    }

    pub fn pick(&mut self, at: usize) -> Option<Reply> {
        let choice = self.choices.get(at)?;
        let Some(ask) = choice.asks else {
            return Some(Reply::Picked(at));
        };
        self.at = Some(at);
        self.typed.clear();
        self.line = Some(Entry {
            label: ask.label.into(),
            input: Input::default(),
            hidden: false,
            empty: ask.empty,
        });
        None
    }

    fn step(&mut self, on: bool) {
        self.typed.clear();
        let count = self.choices.len();
        self.at = match self.at {
            None => Some(0),
            Some(at) if on => Some((at + 1) % count.max(1)),
            Some(at) => Some(at.checked_sub(1).unwrap_or(count.saturating_sub(1))),
        };
    }

    /// `n` selects "Reject", and so does the rest of `no`. Any other letter begins a sentence.
    fn letter(&mut self, letter: char) {
        let typed = format!("{}{}", self.typed, letter.to_lowercase());
        let whole = |choice: &Choice| choice.words.contains(&typed);
        let begun = |choice: &Choice| choice.words.iter().any(|word| word.starts_with(&typed));
        let found = self.choices.iter().position(whole);
        if let Some(at) = found.or_else(|| self.choices.iter().position(begun)) {
            self.at = Some(at);
            self.typed = typed;
            return;
        }
        let text = format!("{}{letter}", std::mem::take(&mut self.typed));
        self.open_line(&text);
    }

    /// The line of the choice that has one, begun with this text.
    fn open_line(&mut self, text: &str) {
        if let Some(at) = self.choices.iter().position(|choice| choice.asks.is_some()) {
            self.pick(at);
            if let Some(line) = &mut self.line {
                line.input.paste(text);
            }
        }
    }

    fn writing(&mut self, key: &KeyEvent) -> Option<Reply> {
        let line = self.line.as_mut()?;
        if key.code == KeyCode::Esc {
            if self.choices.is_empty() {
                return Some(Reply::Back);
            }
            self.line = None;
            return None;
        }
        let blank = line.input.text().trim().is_empty();
        match line.input.key(key) {
            Typed::Send(text) => Some(Reply::Said(text)),
            _ if blank && line.empty && key.code == KeyCode::Enter && key.modifiers.is_empty() => {
                Some(Reply::Said(String::new()))
            }
            _ => None,
        }
    }

    /// How far a key moves what the question is about, in a panel that shows `height` rows of it.
    pub fn moves(&self, key: &KeyEvent, height: usize) -> Option<isize> {
        let page = isize::try_from(height.saturating_sub(1).max(1)).unwrap_or(1);
        let arrows = self.line.is_none() && !self.listed;
        match key.code {
            KeyCode::PageUp => Some(-page),
            KeyCode::PageDown => Some(page),
            KeyCode::Up if arrows => Some(-1),
            KeyCode::Down if arrows => Some(1),
            KeyCode::Home if arrows => Some(isize::MIN),
            KeyCode::End if arrows => Some(isize::MAX),
            _ => None,
        }
    }

    /// Go back and forth in what the question is about, as it was drawn last.
    pub fn scroll(&mut self, by: isize, paint: Paint, wide: usize, height: usize) {
        self.body.scroll(by, &pane(paint, wide, height));
    }

    pub fn body(&mut self) -> &mut Page {
        &mut self.body
    }

    /// At most `most` rows, all `wide` columns wide. What the question is about gets whatever the rest
    /// leaves, and can be scrolled.
    pub fn draw(&mut self, paint: Paint, wide: usize, most: usize) -> Drawn {
        let room = wide.saturating_sub(SIDES).max(1);
        let inner = most.saturating_sub(2);
        let mut foot = self.foot(paint, room, (inner / LIST_SHARE).max(1));
        let left = inner.saturating_sub(foot.rows.len());
        let blank = usize::from(!self.body.is_empty() && left > 2);
        let long = self.body.taller(&pane(paint, wide, left - blank));
        // Where only one row is left, it shows the thing itself.
        let told = long && left - blank > 1;
        let height = left - blank - usize::from(told);
        let unseen = height == 0 && !self.body.is_empty();
        if unseen {
            let text = paint.yellow("make the window higher to read it");
            foot = Foot::default();
            foot.rows.push(Row::new(text::cut(&text, room)));
        }
        if !long {
            self.body.go_to_start();
        }
        let sight = self.body.sight(&pane(paint, wide, height));
        let mut inside: Vec<Row> = sight.rows.iter().map(|(_, row)| row.clone()).collect();
        let body = 1..1 + inside.len();
        if let (true, Some((first, _)), Some((last, _))) =
            (told, sight.rows.first(), sight.rows.last())
        {
            inside.push(Row::new(self.position(paint, *first, *last, room)));
        }
        inside.extend((blank > 0).then(Row::default));
        let down = 1 + inside.len();
        inside.extend(foot.rows);
        let tint = |text: &str| paint.yellow(text);
        let edges = [self.head(paint, room), self.hints(paint, long)];
        let texts: Vec<String> = inside.iter().map(|row| row.text.clone()).collect();
        let framed = framed(&texts, wide, edges, paint, &tint);
        let mut rows: Vec<Row> = framed.into_iter().map(Row::new).collect();
        for (row, inner) in rows.iter_mut().skip(1).zip(&inside) {
            row.lead = LEFT + inner.lead;
        }
        Drawn {
            rows,
            cursor: foot.cursor.map(|(row, column)| (down + row, LEFT + column)),
            buttons: foot
                .buttons
                .into_iter()
                .map(|(at, rows, columns)| {
                    (
                        at,
                        down + rows.start..down + rows.end,
                        LEFT + columns.start..LEFT + columns.end,
                    )
                })
                .collect(),
            body,
            long,
            unseen,
        }
    }

    /// Which part of a long text is in view.
    fn position(&self, paint: Paint, first: Place, last: Place, room: usize) -> String {
        let all = self.body.len();
        let (first, last) = (first.line() + 1, last.line() + 1);
        let keys = match self.listed || self.line.is_some() {
            true => "pgup/pgdn",
            false => "↑/↓",
        };
        let text = format!("lines {first} to {last} of {all}, {keys} shows the rest");
        text::cut(&paint.yellow(&text), room)
    }

    /// The title, and who asks. Who asks is what a narrow window keeps.
    fn head(&self, paint: Paint, room: usize) -> Edge {
        let title = paint.bold(&paint.yellow(&self.title));
        let mut left = vec![title];
        if !self.from.is_empty() {
            let from = format!("from {}", paint.agent(&self.from, &self.from));
            let both = text::width(&left[0]) + text::width(BETWEEN) + text::width(&from);
            if both + SIDES > room {
                left.clear();
            }
            left.push(from);
        }
        Edge {
            left,
            ..Edge::default()
        }
    }

    fn hints(&self, paint: Paint, long: bool) -> Edge {
        if let Some(hint) = &self.hint {
            return Edge {
                left: vec![paint.yellow(hint)],
                ..Edge::default()
            };
        }
        let keys = match (&self.line, self.listed) {
            (Some(_), _) if self.choices.is_empty() => "enter sends   esc goes back",
            (Some(_), _) => "enter sends   esc back to the choices",
            (None, true) => "↑/↓ select   enter confirm   esc no answer",
            (None, false) if self.escape.is_some() => "←/→ select   enter confirm   esc reject",
            (None, false) => "←/→ select   enter confirm   esc back",
        };
        let more = if long && self.line.is_none() && !self.listed {
            "   ↑/↓ scroll"
        } else {
            ""
        };
        // The first ones stay when there is no room for all.
        let keys = format!("{keys}{more}");
        let parts = keys.split("   ").map(|key| paint.keys(key));
        Edge {
            left: parts.collect(),
            ..Edge::default()
        }
    }

    fn foot(&self, paint: Paint, room: usize, most: usize) -> Foot {
        match &self.line {
            Some(line) => line.foot(paint, room, most),
            None if self.listed => self.listing(paint, room, most),
            None => self.buttons(paint, room, most),
        }
    }

    /// Next to each other, or below each other in a narrow window. A low one shows only the selected one.
    fn buttons(&self, paint: Paint, room: usize, most: usize) -> Foot {
        let mut foot = Foot::default();
        let wide = |choice: &Choice| text::width(&choice.label) + 2;
        let all: usize = self.choices.iter().map(|choice| wide(choice) + GAP).sum();
        let stacked = all.saturating_sub(GAP) > room;
        let alone = stacked && self.choices.len() > most;
        let mut row = String::new();
        for (at, choice) in self.choices.iter().enumerate() {
            if alone && at != self.at.unwrap_or(0) {
                continue;
            }
            let from = text::width(&row);
            row += &if self.at == Some(at) {
                paint.bold(&paint.accent(&format!("[{}]", choice.label)))
            } else {
                format!(" {} ", choice.label)
            };
            let n = foot.rows.len();
            foot.buttons.push((at, n..n + 1, from..from + wide(choice)));
            if stacked {
                foot.rows.push(Row::new(std::mem::take(&mut row)));
            } else {
                row += &" ".repeat(GAP);
            }
        }
        if !row.is_empty() {
            foot.rows.push(Row::new(row.trim_end()));
        }
        foot
    }

    /// One below the other. Of a long list the part around the selected one is in view.
    fn listing(&self, paint: Paint, room: usize, most: usize) -> Foot {
        let mut foot = Foot::default();
        for (at, choice) in self.choices.iter().enumerate() {
            let here = self.at == Some(at);
            let number = format!("{}. ", at + 1);
            let hang = 2 + number.len();
            let label = match here {
                true => paint.accent(&format!("{number}{}", choice.label)),
                false => format!("{}{}", paint.dim(&number), choice.label),
            };
            let mark = if here {
                paint.accent("› ")
            } else {
                "  ".into()
            };
            let rows = text::flow(&mark, &" ".repeat(hang), &label, Fit { room, edge: None });
            let n = foot.rows.len();
            foot.buttons.push((at, n..n + rows.len(), 0..room));
            foot.rows.extend(rows);
        }
        let high = foot.rows.len();
        if high <= most {
            return foot;
        }
        let place = self.at.and_then(|at| foot.buttons.get(at));
        let place = place.map_or(0, |(_, rows, _)| rows.start);
        let keep = most.saturating_sub(1).max(1);
        let from = place.saturating_sub(keep / 2).min(high - keep);
        foot.rows = foot.rows.split_off(from);
        foot.rows.truncate(keep);
        foot.buttons.retain_mut(|(_, rows, _)| {
            *rows = rows.start.saturating_sub(from)..rows.end.saturating_sub(from).min(keep);
            rows.start < rows.end
        });
        let more = format!("  {} choices, ↑/↓ shows the others", self.choices.len());
        foot.rows.push(Row::new(paint.dim(&text::cut(&more, room))));
        foot
    }
}

/// The lower part of a panel: the choices, or the line to type in.
#[derive(Default)]
struct Foot {
    rows: Vec<Row>,
    cursor: Option<(usize, usize)>,
    buttons: Vec<(usize, Range<usize>, Range<usize>)>,
}

impl Entry {
    fn foot(&self, paint: Paint, room: usize, most: usize) -> Foot {
        const SIGN: &str = "❯ ";
        let inside = room.saturating_sub(text::width(SIGN) + 1).max(1);
        let (rows, (row, column)) = if self.hidden {
            // The length would help someone looking over the shoulder.
            let shown = match self.input.text() {
                "" => "",
                _ => SECRET,
            };
            (vec![shown.to_owned()], (0, text::width(shown)))
        } else {
            self.input.rows(inside)
        };
        let from = (row + 1).saturating_sub(MAX_LINE);
        let label = text::wrap(&paint.dim(&self.label), room, 0);
        // The line itself is what a low window keeps.
        let fits = !self.label.is_empty() && label.len() < most;
        let above = if fits { label.len() } else { 0 };
        let mut all: Vec<Row> = label.into_iter().take(above).map(Row::new).collect();
        let rows = rows.into_iter().enumerate().skip(from).take(MAX_LINE);
        all.extend(rows.map(|(n, text)| {
            let sign = if n == 0 {
                paint.yellow(SIGN)
            } else {
                "  ".into()
            };
            Row::new(format!("{sign}{text}"))
        }));
        Foot {
            rows: all,
            cursor: Some((above + row - from, text::width(SIGN) + column)),
            buttons: Vec::new(),
        }
    }
}

/// The part of a panel that shows what the question is about.
pub fn pane(paint: Paint, wide: usize, height: usize) -> Pane<'static> {
    Pane {
        paint,
        fit: Fit {
            room: wide.saturating_sub(SIDES).max(1),
            edge: None,
        },
        height,
        open: &[],
        agent: &|_| Vec::new(),
    }
}

#[cfg(test)]
#[path = "panel_tests.rs"]
mod tests;
