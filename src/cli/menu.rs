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
}

impl Item {
    pub fn new(label: impl Into<String>, note: impl Into<String>) -> Self {
        Self {
            label: plain(&label.into()),
            note: plain(&note.into()),
            ..Self::default()
        }
    }
}

#[derive(Default)]
pub struct Menu {
    pub items: Vec<Item>,
    filter: String,
    /// Position among the items the filter leaves.
    at: usize,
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
            let text = format!("{} {}", item.label, item.note).to_lowercase();
            words.iter().all(|word| text.contains(word))
        };
        let all = self.items.iter().enumerate();
        all.filter(|(_, item)| fits(item)).map(|(i, _)| i).collect()
    }

    pub fn key(&mut self, key: &KeyEvent) -> Answer {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let count = self.shown().len();
        match key.code {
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

    /// At most `most` items around the highlighted one, with a line saying how many more there are.
    pub fn rows(&self, paint: Paint, most: usize) -> Vec<String> {
        let shown = self.shown();
        if shown.is_empty() {
            return vec![paint.dim("  nothing matches")];
        }
        let from = (self.at + 1).saturating_sub(most);
        let visible = shown.iter().enumerate().skip(from).take(most);
        let wide = visible
            .clone()
            .map(|(_, i)| text::width(&self.items[*i].label));
        let wide = wide.max().unwrap_or(0);
        let mut rows: Vec<String> = visible
            .map(|(place, i)| self.row(&self.items[*i], place == self.at, wide, paint))
            .collect();
        let hidden = shown.len() - rows.len();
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
}
