//! Ctrl-P: everything that can be done here, in one list that is searched by typing. After opencode,
//! `packages/tui/src/component/command-palette.tsx`.

use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::chat::{Chat, Did, Seat};
use super::menu::{Item, Menu};
use super::repl::HELP;

/// These say nothing without words behind them.
const WANT_WORDS: [&str; 3] = ["/plan", "/swarm", "/btw"];
/// What has a key and no command.
const PRESSED: [(&str, &str, KeyCode, KeyModifiers); 5] = [
    (
        "change the mode",
        "asks first, edits freely, or plan only: shift-tab",
        KeyCode::BackTab,
        KeyModifiers::SHIFT,
    ),
    (
        "show details",
        "thinking and whole outputs, or not: ctrl-o",
        KeyCode::Char('o'),
        KeyModifiers::CONTROL,
    ),
    (
        "open the list of tasks",
        "or fold it: ctrl-t",
        KeyCode::Char('t'),
        KeyModifiers::CONTROL,
    ),
    (
        "go to the beginning",
        "of the conversation: ctrl-home",
        KeyCode::Home,
        KeyModifiers::CONTROL,
    ),
    (
        "go to the end",
        "of the conversation: ctrl-end",
        KeyCode::End,
        KeyModifiers::CONTROL,
    ),
];

/// What picking a line of the list does.
#[derive(Clone)]
pub(super) enum Action {
    /// As if this had been typed and sent.
    Send(String),
    /// The user goes on writing.
    Write(String),
    Press(KeyCode, KeyModifiers),
}

impl Chat {
    pub(super) fn show_actions(&mut self) {
        let (mut items, mut actions) = (Vec::new(), Vec::new());
        let is_ours = |item: &&Item| HELP.iter().any(|(name, _)| *name == item.label);
        let commands = self.names.iter().filter(|name| name.label.starts_with('/'));
        let (ours, added): (Vec<&Item>, Vec<&Item>) = commands.partition(is_ours);
        for item in ours {
            items.push(item.clone().under("Commands"));
            actions.push(match WANT_WORDS.contains(&item.label.as_str()) {
                true => Action::Write(format!("{} ", item.label)),
                false => Action::Send(item.label.clone()),
            });
        }
        for (what, note, code, modifiers) in PRESSED {
            items.push(Item::new(what, note).under("On the screen"));
            actions.push(Action::Press(code, modifiers));
        }
        for item in added {
            items.push(item.clone().under("Skills and commands of your own"));
            actions.push(Action::Write(format!("{} ", item.label)));
        }
        self.popup = None;
        self.show_menu("What shall happen?", Menu::new(items, 0));
        self.actions = Some(actions);
    }

    /// The line at `at` was picked, or none.
    pub(super) fn act(&mut self, at: Option<usize>) -> Option<Did> {
        self.seat = Seat::Typing;
        let mut actions = self.actions.take()?;
        let at = at.filter(|at| *at < actions.len())?;
        match actions.swap_remove(at) {
            Action::Send(line) => Some(Did::Sent(line)),
            Action::Write(line) => {
                // What was in the box may be just these words.
                let words = self.input.text().to_owned();
                self.input.set(&(line + &words));
                None
            }
            Action::Press(code, modifiers) => {
                self.key(&KeyEvent::new(code, modifiers), Duration::ZERO)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyCode::{Char, Enter, Esc};

    use super::*;
    use crate::cli::chat::tests::{catch_up, chat, hold, press, seen, write};
    use tokio_util::sync::CancellationToken;

    #[tokio::test]
    async fn an_action_is_found_by_its_name_or_by_what_it_does() {
        let (mut chat, keys) = chat();
        chat.names = vec![
            Item::new("/model", "pick who answers"),
            Item::new("/plan", "plan first"),
            Item::new("/tidy", "a skill"),
            Item::new("@codex", "agent"),
        ];
        chat.input.set("add dark mode");
        let open = || hold(&keys, Char('p'), KeyModifiers::CONTROL);
        open();
        catch_up(&mut chat).await;
        let screen = seen(&mut chat);
        assert!(
            screen.contains("/tidy") && !screen.contains("@codex"),
            "{screen}"
        );

        write(&keys, "who answers");
        press(&keys, Enter);
        assert_eq!(catch_up(&mut chat).await, Some(Did::Sent("/model".into())));
        assert_eq!(chat.input.text(), "add dark mode");
        open();
        write(&keys, "mode shift");
        press(&keys, Enter);
        assert_eq!(catch_up(&mut chat).await, Some(Did::NextMode));
        open();
        press(&keys, Esc);
        assert_eq!(catch_up(&mut chat).await, None);
        open();
        write(&keys, "/plan");
        press(&keys, Enter);
        assert_eq!(catch_up(&mut chat).await, None);
        assert_eq!(chat.input.text(), "/plan add dark mode");
    }

    #[tokio::test]
    async fn the_list_stays_open_when_the_work_ends() {
        let (mut chat, keys) = chat();
        chat.show_actions();
        let cancel = CancellationToken::new();
        chat.during(&cancel, std::future::ready(())).await;
        assert!(seen(&mut chat).contains("change the mode"));
        write(&keys, "change the mode");
        press(&keys, Enter);
        assert_eq!(catch_up(&mut chat).await, Some(Did::NextMode));
    }
}
