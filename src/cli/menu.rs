//! One list to pick from. Every choice in the chat uses it: models, sign-ins, sessions, completions.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::text;
use super::ui::{Paint, plain};

#[derive(Debug, Clone, Default)]
pub struct Item {
    pub label: String,
    pub note: String,
    /// Values the left and right keys go through, such as effort levels.
    pub dial: Vec<String>,
    pub turned: usize,
    /// The heading it stands under. Items with the same one follow each other.
    group: &'static str,
    /// Other words that find it.
    terms: String,
    /// Not in the list until something is typed.
    only_found: bool,
}

impl Item {
    pub fn new(label: impl Into<String>, note: impl Into<String>) -> Self {
        Self {
            label: plain(&label.into()),
            note: plain(&note.into()),
            ..Self::default()
        }
    }

    pub fn under(mut self, heading: &'static str) -> Self {
        self.group = heading;
        self
    }

    pub fn found_by(mut self, terms: impl Into<String>) -> Self {
        self.terms = terms.into();
        self
    }

    /// For what would make the list too long to look through.
    pub fn only_found(mut self) -> Self {
        self.only_found = true;
        self
    }
}

#[derive(Default)]
pub struct Menu {
    pub items: Vec<Item>,
    filter: String,
    /// Position among the items the filter leaves.
    at: usize,
    /// A sentence typed here is kept for the box.
    has_messages: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    Picked(usize),
    Closed,
    Open,
}

impl Menu {
    pub fn new(items: Vec<Item>, start: usize) -> Self {
        Self {
            items,
            at: start,
            ..Self::default()
        }
    }

    /// As if the user had typed this.
    pub fn searching(mut self, words: &str) -> Self {
        self.filter = plain(words);
        self.at = 0;
        self
    }

    /// Whoever sees this list may not know yet that it takes no messages.
    pub fn with_messages(mut self) -> Self {
        self.has_messages = true;
        self
    }

    /// What is typed is a sentence that finds nothing, so it was meant for the box.
    pub fn is_message(&self) -> bool {
        let words = self.filter.split_whitespace().count();
        self.has_messages && words > 1 && self.shown().is_empty()
    }

    /// The whole list again, without what was typed.
    pub fn take_message(&mut self) -> String {
        self.at = 0;
        std::mem::take(&mut self.filter)
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// Add items that arrived late, leaving the highlight on the same one.
    pub fn insert(&mut self, at: usize, items: Vec<Item>) {
        let current = self.current();
        let added = items.len();
        self.items.splice(at..at, items);
        if let Some(current) = current {
            let current = if current >= at {
                current + added
            } else {
                current
            };
            self.at = self.shown().iter().position(|i| *i == current).unwrap_or(0);
        }
    }

    /// Highlight the item with this label, unless the user is searching.
    pub fn point_at(&mut self, label: &str) {
        let at = self.items.iter().position(|item| item.label == label);
        if let (Some(at), true) = (at, self.filter.is_empty()) {
            self.at = at;
        }
    }

    /// The highlighted item.
    pub fn current(&self) -> Option<usize> {
        self.shown().get(self.at).copied()
    }

    fn shown(&self) -> Vec<usize> {
        let words: Vec<String> = self
            .filter
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        let fits = |item: &Item| {
            let text = format!("{} {} {}", item.label, item.note, item.terms).to_lowercase();
            (!item.only_found || !words.is_empty()) && words.iter().all(|word| text.contains(word))
        };
        let all = self.items.iter().enumerate();
        all.filter(|(_, item)| fits(item)).map(|(i, _)| i).collect()
    }

    pub fn key(&mut self, key: &KeyEvent) -> Answer {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let count = self.shown().len();
        match key.code {
            KeyCode::Esc if !self.filter.is_empty() => {
                self.filter.clear();
                self.at = 0;
            }
            KeyCode::Esc => return Answer::Closed,
            KeyCode::Char('c' | 'd') if control => return Answer::Closed,
            KeyCode::Enter => return self.current().map_or(Answer::Open, Answer::Picked),
            KeyCode::Up => self.at = self.at.checked_sub(1).unwrap_or(count.max(1) - 1),
            KeyCode::Down => self.at = if self.at + 1 < count { self.at + 1 } else { 0 },
            KeyCode::Left => self.turn(false),
            KeyCode::Right => self.turn(true),
            KeyCode::Backspace => {
                self.filter.pop();
                self.at = 0;
            }
            KeyCode::Char(c) if !control => {
                self.filter.push(c);
                self.at = 0;
            }
            _ => {}
        }
        Answer::Open
    }

    fn turn(&mut self, up: bool) {
        let Some(item) = self.current().and_then(|i| self.items.get_mut(i)) else {
            return;
        };
        let last = item.dial.len().saturating_sub(1);
        item.turned = if up {
            (item.turned + 1).min(last)
        } else {
            item.turned.saturating_sub(1)
        };
    }

    /// At most `most` rows around the highlighted item, with a line saying how many more items there are.
    pub fn rows(&self, paint: Paint, most: usize) -> Vec<String> {
        let shown = self.shown();
        if shown.is_empty() {
            let line = match self.is_message() {
                true => "  nothing matches, enter keeps it as your message",
                false => "  nothing matches",
            };
            return vec![paint.dim(line)];
        }
        // Items by their place, and the headings between them.
        let mut lines: Vec<(Option<usize>, &Item)> = Vec::new();
        let mut group = "";
        for (place, i) in shown.iter().enumerate() {
            let item = &self.items[*i];
            if item.group != group {
                group = item.group;
                lines.push((None, item));
            }
            lines.push((Some(place), item));
        }
        let current = lines.iter().position(|(place, _)| *place == Some(self.at));
        let from = (current.unwrap_or(0) + 1).saturating_sub(most);
        let visible = lines.get(from..).unwrap_or_default();
        let visible = &visible[..visible.len().min(most)];
        // A heading with nothing below it says nothing.
        let visible = match visible {
            [rest @ .., (None, _)] if !rest.is_empty() => rest,
            all => all,
        };
        let items = visible.iter().filter(|(place, _)| place.is_some());
        let hidden = shown.len() - items.clone().count();
        let wide = items.map(|(_, item)| text::width(&item.label)).max();
        let mut rows: Vec<String> = visible
            .iter()
            .map(|(place, item)| match place {
                Some(place) => self.row(item, *place == self.at, wide.unwrap_or(0), paint),
                None => paint.dim(item.group),
            })
            .collect();
        if hidden > 0 {
            rows.push(paint.dim(&format!("  {hidden} more, type to search")));
        }
        rows
    }

    fn row(&self, item: &Item, current: bool, wide: usize, paint: Paint) -> String {
        let label = text::pad(&item.label, wide);
        let (mark, label) = if current {
            (paint.accent("›"), paint.accent(&label))
        } else {
            (" ".into(), label)
        };
        let dial = match item.dial.get(item.turned) {
            Some(value) if current => format!("  {}", paint.accent(&format!("‹ {value} ›"))),
            _ => String::new(),
        };
        format!("{mark} {label}{dial}  {}", paint.dim(&item.note))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu(labels: &[&str]) -> Menu {
        Menu::new(labels.iter().map(|l| Item::new(*l, "")).collect(), 0)
    }

    fn press(menu: &mut Menu, code: KeyCode) -> Answer {
        menu.key(&KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn typing_narrows_the_list_and_enter_picks_the_original_item() {
        let mut menu = menu(&["claude:opus", "codex", "claude:haiku"]);
        "hai".chars().for_each(|c| {
            press(&mut menu, KeyCode::Char(c));
        });
        assert_eq!(press(&mut menu, KeyCode::Enter), Answer::Picked(2));
    }

    #[test]
    fn arrows_go_round_and_escape_closes() {
        let mut menu = menu(&["a", "b", "c"]);
        press(&mut menu, KeyCode::Up);
        assert_eq!(menu.current(), Some(2));
        press(&mut menu, KeyCode::Down);
        assert_eq!(menu.current(), Some(0));
        assert_eq!(press(&mut menu, KeyCode::Esc), Answer::Closed);
    }

    #[test]
    fn escape_leaves_the_search_before_it_leaves_the_list() {
        let mut menu = menu(&["alpha", "beta"]).searching("bet");
        assert_eq!(press(&mut menu, KeyCode::Esc), Answer::Open);
        assert_eq!((menu.filter(), menu.rows(Paint::none(), 9).len()), ("", 2));
        assert_eq!(press(&mut menu, KeyCode::Esc), Answer::Closed);
    }

    #[test]
    fn nothing_can_be_picked_when_nothing_matches() {
        let mut menu = menu(&["a"]);
        press(&mut menu, KeyCode::Char('z'));
        assert_eq!(press(&mut menu, KeyCode::Enter), Answer::Open);
        press(&mut menu, KeyCode::Up);
        press(&mut menu, KeyCode::Right);
        assert_eq!(menu.rows(Paint::none(), 5), ["  nothing matches"]);
    }

    #[test]
    fn left_and_right_turn_the_dial_of_one_item() {
        let mut menu = menu(&["a", "b"]);
        menu.items[0].dial = ["low", "high"].map(String::from).into();
        for code in [KeyCode::Right, KeyCode::Right] {
            press(&mut menu, code);
        }
        assert_eq!(menu.rows(Paint::none(), 5)[0], "› a  ‹ high ›  ");
        press(&mut menu, KeyCode::Down);
        press(&mut menu, KeyCode::Right);
        assert_eq!(menu.items[1].turned, 0);
    }

    #[test]
    fn late_items_do_not_move_the_highlight() {
        let mut menu = menu(&["a", "b"]);
        press(&mut menu, KeyCode::Down);
        menu.insert(1, vec![Item::new("x", ""), Item::new("y", "")]);
        assert_eq!(menu.items[menu.current().unwrap()].label, "b");
    }

    #[test]
    fn a_long_list_scrolls_with_the_highlight() {
        let mut menu = menu(&["a", "b", "c", "d"]);
        press(&mut menu, KeyCode::Up);
        let rows = menu.rows(Paint::none(), 2);
        assert_eq!(rows, ["  c  ", "› d  ", "  2 more, type to search"]);
    }

    fn grouped() -> Menu {
        let items = [("a", "Now"), ("b", "Now"), ("c", "Later")];
        let items = items.map(|(label, group)| Item::new(label, "").under(group));
        Menu::new(items.into(), 0)
    }

    #[test]
    fn a_heading_stands_above_its_group_and_cannot_be_picked() {
        let mut menu = grouped();
        let rows = menu.rows(Paint::none(), 9);
        assert_eq!(rows, ["Now", "› a  ", "  b  ", "Later", "  c  "]);
        press(&mut menu, KeyCode::Down);
        press(&mut menu, KeyCode::Down);
        assert_eq!(press(&mut menu, KeyCode::Enter), Answer::Picked(2));
    }

    #[test]
    fn headings_take_room_but_none_stands_alone_at_the_end() {
        let mut menu = grouped();
        let last = "  1 more, type to search";
        assert_eq!(menu.rows(Paint::none(), 4), ["Now", "› a  ", "  b  ", last]);
        press(&mut menu, KeyCode::Up);
        let rows = menu.rows(Paint::none(), 2);
        assert_eq!(rows, ["Later", "› c  ", "  2 more, type to search"]);
        assert_eq!(menu.rows(Paint::none(), 1)[0], "› c  ");
    }

    #[test]
    fn some_items_are_only_found_by_searching_also_by_other_words() {
        let hidden = Item::new("Groq", "").found_by("key").only_found();
        let mut menu = Menu::new(vec![Item::new("API key", ""), hidden], 0);
        assert_eq!(menu.rows(Paint::none(), 5), ["› API key  "]);
        press(&mut menu, KeyCode::Char('k'));
        assert_eq!(menu.rows(Paint::none(), 5).len(), 2);
        "ey gro".chars().for_each(|c| {
            press(&mut menu, KeyCode::Char(c));
        });
        assert_eq!(press(&mut menu, KeyCode::Enter), Answer::Picked(1));
    }
}
