//! A question in the place of the input box: what it is about, and choices to go through with the arrow
//! keys. It knows nothing of who asked, or of the terminal.

use std::ops::Range;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::edge::{BETWEEN, Edge, SIDES, framed};
use super::input::{Input, Typed};
use super::line::Lines;
use super::page::{Page, Pane};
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
    /// What is selected as long as the user has not selected anything, once all of it can have been read.
    first: Option<usize>,
    /// The user has selected something.
    selected: bool,
    /// How many rows of what the question is about were in view, from the first on and without a gap.
    seen: usize,
    /// That was all of them.
    read: bool,
    /// An answer came before that, and the next part was shown in its place.
    held: bool,
    /// Such an answer has just brought the last part.
    rest_came: bool,
    /// How it was drawn last: the colours, and the columns and rows it had.
    drawn: Option<(Paint, usize, usize)>,
    /// How many rows are above each line of it, for the room it had last.
    starts: Option<(usize, Vec<usize>)>,
    /// Letters of the word for a choice, so far.
    typed: String,
    /// Something was typed that is no answer. From then on letters select nothing: a sentence such as
    /// "no, any other day" has a yes in it somewhere.
    astray: bool,
    /// What is typed belongs into the box, until the user turns to the question.
    elsewhere: bool,
    /// The beginning of that, for as long as the chat has not taken it.
    stray: String,
    /// Letters that came before the question could have been read.
    early: String,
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
            at: None,
            first: (!choices.is_empty()).then_some(0),
            selected: false,
            seen: 0,
            read: false,
            held: false,
            rest_came: false,
            drawn: None,
            starts: None,
            choices,
            listed: false,
            typed: String::new(),
            astray: false,
            elsewhere: false,
            stray: String::new(),
            early: String::new(),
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
        self.body = Page::of(lines);
        self.starts = None;
        self
    }

    /// Which choice is selected at first, if any. Until all of it was in view, the one that says no is.
    pub fn at(mut self, at: Option<usize>) -> Self {
        self.first = at;
        self
    }

    /// Escape stands for this choice.
    pub fn escaping_to(mut self, at: usize) -> Self {
        self.escape = Some(at);
        self
    }

    /// Whether the keys go into a line of this question.
    pub fn is_writing(&self) -> bool {
        self.line.is_some()
    }

    pub fn hidden(&self) -> bool {
        self.line.as_ref().is_some_and(|line| line.hidden)
    }

    pub fn key(&mut self, key: &KeyEvent) -> Option<Reply> {
        if self.line.is_some() {
            self.elsewhere = false;
            return self.writing(key);
        }
        self.early.clear();
        let held = std::mem::take(&mut self.held);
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
            KeyCode::Char(letter) if !control => self.letter(letter, held),
            _ => {}
        }
        None
    }

    /// Something else that was typed or pasted is words of the user's own, if they are wanted.
    pub fn paste(&mut self, text: &str) {
        match &mut self.line {
            Some(line) => drop(line.input.paste(text)),
            None => {
                let typed = std::mem::take(&mut self.typed);
                self.words(&(typed + text));
            }
        }
    }

    pub fn pick(&mut self, at: usize) -> Option<Reply> {
        self.elsewhere = false;
        let choice = self.choices.get(at)?;
        let Some(ask) = choice.asks else {
            if self.is_early(at) {
                self.typed.clear();
                self.go_on();
                return None;
            }
            return Some(Reply::Picked(at));
        };
        self.select(Some(at));
        self.typed.clear();
        self.line = Some(Entry {
            label: ask.label.into(),
            input: Input::default(),
            hidden: false,
            empty: ask.empty,
        });
        None
    }

    /// Whether this choice would let something happen that was not all in view yet. A no and words of the
    /// user's own do not.
    fn is_early(&self, at: usize) -> bool {
        let own = |choice: &Choice| choice.asks.is_some();
        let is_no = [self.escape, self.refusal()].contains(&Some(at));
        !(self.read || is_no || self.choices.get(at).is_some_and(own))
    }

    /// Show the next part that was not in view yet.
    fn go_on(&mut self) {
        self.held = true;
        let Some((paint, wide, height)) = self.drawn else {
            return;
        };
        // The last row that is known stays, to read on from.
        let known = usize::from(height > 1);
        let from = self.seen.saturating_sub(known);
        self.body.go_to_start();
        let by = isize::try_from(from).unwrap_or(isize::MAX);
        self.body.scroll(by, &pane(paint, wide, height));
    }

    /// Whether an answer that came too early has brought the last part since this was asked last.
    pub fn rest_came(&mut self) -> bool {
        std::mem::take(&mut self.rest_came)
    }

    fn select(&mut self, at: Option<usize>) {
        self.at = at;
        self.selected = true;
    }

    /// The choice that says no.
    fn refusal(&self) -> Option<usize> {
        let says_no = |choice: &Choice| choice.words.iter().any(|word| word == "no");
        self.choices.iter().position(says_no)
    }

    fn step(&mut self, on: bool) {
        self.attend();
        let count = self.choices.len();
        self.select(match self.at {
            None => Some(0),
            Some(at) if on => Some((at + 1) % count.max(1)),
            Some(at) => Some(at.checked_sub(1).unwrap_or(count.saturating_sub(1))),
        });
    }

    /// The choice with this word, or with one that begins so.
    fn named(&self, typed: &str) -> Option<usize> {
        let whole = |choice: &Choice| choice.words.iter().any(|word| word == typed);
        let begun = |choice: &Choice| choice.words.iter().any(|word| word.starts_with(typed));
        let found = self.choices.iter().position(whole);
        found.or_else(|| self.choices.iter().position(begun))
    }

    /// `n` selects "Reject", and so does the rest of `no`. Any other letter begins a sentence. `held` when
    /// the one before it only went on to the next part, and may be pressed again for that.
    fn letter(&mut self, letter: char, held: bool) {
        if self.astray {
            return;
        }
        let letter_alone = letter.to_lowercase().to_string();
        let mut typed = format!("{}{letter_alone}", self.typed);
        let mut found = self.named(&typed);
        if found.is_none() && held {
            typed = letter_alone;
            found = self.named(&typed);
        }
        if let Some(at) = found {
            self.select(Some(at));
            self.held = self.is_early(at);
            // The rest of a word is no answer of its own.
            if self.held && typed.chars().count() == 1 {
                self.go_on();
            }
            self.typed = typed;
            return;
        }
        let text = format!("{}{letter}", std::mem::take(&mut self.typed));
        self.words(&text);
    }

    /// The beginning of words that are none of the answers. They go into the line that says no with a
    /// reason, or that is for an answer of the user's own. Anywhere else they only are no yes: a line for
    /// wishes would start work with "no, not today".
    fn words(&mut self, text: &str) {
        let refusal = self.refusal();
        let line = self.choices.iter().position(|choice| choice.asks.is_some());
        if let Some(at) = line.filter(|_| self.listed || line == refusal) {
            self.pick(at);
            if let Some(line) = &mut self.line {
                line.input.paste(text);
            }
            return;
        }
        self.select(refusal);
        self.astray = true;
        if self.is_message(text) {
            self.elsewhere = true;
            self.stray.push_str(text);
        }
    }

    /// Somebody who begins like this does not mean the question. "no, any other day" is about it, and a key
    /// that is held down is about nothing.
    fn is_message(&self, text: &str) -> bool {
        let first = text.split(|c: char| !c.is_alphanumeric()).next();
        let first = first.unwrap_or_default().to_lowercase();
        let answers = self.choices.iter().flat_map(|choice| &choice.words);
        let held = first.chars().count() > 1 && first.chars().all(|c| first.starts_with(c));
        !held && !answers.into_iter().any(|word| *word == first)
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

    /// What was typed for the box and has not been put there yet.
    pub fn stray(&mut self) -> String {
        std::mem::take(&mut self.stray)
    }

    /// The user is writing a message, although this question is open.
    pub fn hears_a_message(&self) -> bool {
        self.elsewhere
    }

    /// The user was in the middle of a message as this question came, and may go on with it.
    pub fn let_write(&mut self) {
        self.elsewhere = true;
    }

    /// From now on the keys are for the question again. What it has selected stays.
    pub fn attend(&mut self) {
        self.typed.clear();
        self.astray = false;
        self.elsewhere = false;
    }

    /// A letter that came before the question could have been read answers nothing. Returns the words for the
    /// box once it is clear that they are no hasty answer.
    pub fn too_early(&mut self, letter: char) -> Option<String> {
        if self.line.is_some() {
            return None;
        }
        self.early.push(letter);
        let begins = self.named(&self.early.to_lowercase()).is_some();
        if begins || !self.is_message(&self.early) {
            return None;
        }
        self.elsewhere = true;
        self.select(self.refusal());
        Some(std::mem::take(&mut self.early))
    }

    /// Go back and forth in what the question is about, as it was drawn last.
    pub fn scroll(&mut self, by: isize, paint: Paint, wide: usize, height: usize) {
        self.held = false;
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
        let share = (inner / LIST_SHARE).max(1);
        // What is selected does not change how many rows the choices take.
        let left = inner.saturating_sub(self.foot(paint, room, share).rows.len());
        let blank = usize::from(!self.body.is_empty() && left > 2);
        let starts = match self.starts.take() {
            Some((known, starts)) if known == room => starts,
            old => {
                let starts = self.body.starts(&pane(paint, wide, 0));
                // The lines that were in view take another number of rows now.
                let lines =
                    |(_, old): (_, Vec<usize>)| old.iter().filter(|n| **n <= self.seen).count();
                let lines = old.map_or(0, lines).saturating_sub(1);
                self.seen = starts.get(lines).copied().unwrap_or(0);
                starts
            }
        };
        let all = starts.last().copied().unwrap_or(0);
        let long = all > left - blank;
        // Where only one row is left, it shows the thing itself.
        let told = long && left - blank > 1;
        let height = left - blank - usize::from(told);
        let unseen = all > 0 && (height == 0 || room < text::WIDEST);
        if !long {
            self.body.go_to_start();
        }
        let sight = self.body.sight(&pane(paint, wide, height));
        let mut inside: Vec<Row> = sight.rows.iter().map(|(_, row)| row.clone()).collect();
        let body = 1..1 + inside.len();
        let first = sight
            .rows
            .first()
            .map_or(0, |(place, _)| place.above(&starts));
        let last = first + inside.len();
        self.starts = Some((room, starts));
        self.drawn = Some((paint, wide, height));
        if !unseen && first <= self.seen {
            self.seen = self.seen.max(last);
        }
        if !self.read && !unseen && self.seen == all {
            self.read = true;
            self.rest_came = self.held;
        }
        if !self.selected {
            self.at = match self.read {
                true => self.first,
                false => self.first.and_then(|_| self.refusal()),
            };
        }
        let mut foot = self.foot(paint, room, share);
        if unseen {
            let text = paint.yellow("make the window larger to read it");
            foot = Foot::default();
            foot.rows.push(Row::new(text::cut(&text, room)));
        }
        let place = format!("{} to {last} of {all}", first + 1);
        if told {
            let rest = (first > 0, last < all);
            inside.push(Row::new(self.position(paint, &place, rest, room)));
        }
        inside.extend((blank > 0).then(Row::default));
        let down = 1 + inside.len();
        inside.extend(foot.rows);
        let tint = |text: &str| paint.yellow(text);
        // A low window has no row for it, and must say all the same that there is more.
        let place = (long && !told).then(|| match height {
            1 => format!("row {last} of {all}"),
            _ => format!("rows {place}"),
        });
        let edges = [self.head(paint, room), self.hints(paint, long, place)];
        let texts: Vec<String> = inside.iter().map(|row| row.text.clone()).collect();
        let framed = framed(&texts, wide, edges, paint, &tint);
        let mut rows: Vec<Row> = framed.into_iter().map(Row::new).collect();
        for (row, inner) in rows.iter_mut().skip(1).zip(&inside) {
            row.lead = LEFT + inner.lead;
        }
        Drawn {
            rows,
            cursor: foot
                .cursor
                .filter(|_| !self.elsewhere)
                .map(|(row, column)| (down + row, LEFT + column)),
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

    /// Which part of a long text is in view. `rest`: whether there is more above it, and below it.
    fn position(&self, paint: Paint, place: &str, rest: (bool, bool), room: usize) -> String {
        let keys = match (self.listed || self.line.is_some(), rest) {
            (true, (true, true)) => "pgup/pgdn",
            (true, (true, false)) => "pgup",
            (true, _) => "pgdn",
            (false, (true, true)) => "↑/↓",
            (false, (true, false)) => "↑",
            (false, _) => "↓",
        };
        let text = format!("rows {place}, {keys} shows the rest");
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

    /// `place` is said first, when it is not said elsewhere.
    fn hints(&self, paint: Paint, long: bool, place: Option<String>) -> Edge {
        if let Some(hint) = &self.hint {
            return Edge {
                left: vec![paint.yellow(hint)],
                ..Edge::default()
            };
        }
        if self.held {
            let (what, next) = match self.read {
                true => ("that was the rest", "now you can answer"),
                false => ("first read all of it", "the same key goes on"),
            };
            let place = place.map(|text| paint.yellow(&text));
            let left = [Some(paint.yellow(what)), Some(next.into()), place];
            return Edge {
                left: left.into_iter().flatten().collect(),
                ..Edge::default()
            };
        }
        let asks = |at| {
            self.choices
                .get(at)
                .is_some_and(|c: &Choice| c.asks.is_some())
        };
        let keys = match (&self.line, self.listed) {
            (Some(_), _) if self.choices.is_empty() => "enter sends   esc goes back",
            (Some(_), _) => "enter sends   esc back to the choices",
            (None, true) => "↑/↓ select   enter confirm   esc no answer",
            (None, false) if self.escape.is_some_and(asks) => {
                "←/→ select   enter confirm   esc reject"
            }
            (None, false) if self.escape.is_some() => "←/→ select   enter confirm   esc says no",
            (None, false) => "←/→ select   enter confirm   esc back",
        };
        let more = if long && self.line.is_none() && !self.listed {
            "   ↑/↓ scroll"
        } else {
            ""
        };
        // The first ones stay when there is no room for all.
        let keys = format!("{keys}{more}");
        let astray = self.astray.then(|| "that is not an answer".to_owned());
        let first = place.or(astray).map(|text| paint.yellow(&text));
        if self.elsewhere {
            let waits = paint.yellow("your message waits in the box");
            let back = paint.keys("enter goes to the question");
            return Edge {
                left: [waits, back].into_iter().chain(first).collect(),
                ..Edge::default()
            };
        }
        let parts = keys.split("   ").map(|key| paint.keys(key));
        Edge {
            left: first.into_iter().chain(parts).collect(),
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
