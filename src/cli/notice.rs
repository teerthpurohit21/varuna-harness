//! A message on the desktop, for a user who went to another window. The terminal shows it, so it also
//! arrives on this computer when the chat runs on another one.
//!
//! The limits and the rule that nothing is sent before the terminal has said where the user is come from
//! opencode, `packages/cli-rs/crates/tui/src/features/attention/{notify,focus}.rs`.

use std::ffi::OsString;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use super::ui::plain;

const MAX_TITLE: usize = 80;
const MAX_TEXT: usize = 240;

/// The code a terminal knows for this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Code {
    /// <https://sw.kovidgoyal.net/kitty/desktop-notifications/>
    Kitty,
    /// First in rxvt, now in most terminals.
    Rxvt,
    /// <https://iterm2.com/documentation-escape-codes.html>
    Iterm,
}

/// How messages reach the desktop from here.
#[derive(Debug, Clone, Copy, Default)]
pub struct Desktop {
    /// `None` when this terminal is not known to show any.
    code: Option<Code>,
    /// It passes nothing on that is not wrapped.
    in_tmux: bool,
}

impl Desktop {
    /// `get` reads a variable of the environment.
    // shortcut: a terminal that only says over the wire who it is gets none, ask it (XTVERSION) once
    // crossterm hands such answers on.
    pub fn find(get: impl Fn(&str) -> Option<OsString>) -> Self {
        let is_set = |name: &str| get(name).is_some_and(|value| !value.is_empty());
        let names = ["TERM", "TERM_PROGRAM", "LC_TERMINAL"];
        let mut names = names.iter().filter_map(|name| get(name));
        let code = match () {
            // It passes on this one alone.
            () if is_set("ZELLIJ") => Some(Code::Kitty),
            () => names.find_map(|name| by_name(&name.to_string_lossy())),
        };
        let marks = [
            ("KITTY_WINDOW_ID", Code::Kitty),
            ("GHOSTTY_RESOURCES_DIR", Code::Rxvt),
            ("WEZTERM_PANE", Code::Rxvt),
            ("ITERM_SESSION_ID", Code::Iterm),
            ("WT_SESSION", Code::Rxvt),
            ("KONSOLE_VERSION", Code::Rxvt),
            ("VTE_VERSION", Code::Rxvt),
        ];
        let by_mark = || marks.iter().find(|(name, _)| is_set(name));
        Self {
            code: code.or_else(|| by_mark().map(|(_, code)| *code)),
            in_tmux: is_set("TMUX"),
        }
    }

    /// What to write to the terminal for this message.
    pub fn message(self, title: &str, text: &str) -> Option<String> {
        let title = one_line(title, MAX_TITLE);
        let text = one_line(text, MAX_TEXT);
        let codes = match self.code? {
            Code::Kitty => {
                // The next message of this chat takes the place of its last one.
                let id = std::process::id();
                let [title, text] = [title, text].map(|part| STANDARD.encode(part));
                vec![
                    format!("\x1b]99;i=varuna-{id}:d=0:e=1:o=unfocused;{title}\x1b\\"),
                    format!("\x1b]99;i=varuna-{id}:p=body:e=1:o=unfocused;{text}\x1b\\"),
                ]
            }
            Code::Rxvt => {
                let [title, text] = [title, text].map(|part| part.replace(';', ","));
                vec![format!("\x1b]777;notify;{title};{text}\x07")]
            }
            // The title comes first and is ours: one that began with a digit would be an order to some.
            Code::Iterm => vec![format!("\x1b]9;{title}: {text}\x07")],
        };
        let wrapped = codes.into_iter().map(|code| match self.in_tmux {
            true => format!("\x1bPtmux;{}\x1b\\", code.replace('\x1b', "\x1b\x1b")),
            false => code,
        });
        Some(wrapped.collect())
    }
}

fn by_name(name: &str) -> Option<Code> {
    let name = name.to_lowercase();
    let known = [
        ("kitty", Code::Kitty),
        ("foot", Code::Kitty),
        ("ghostty", Code::Rxvt),
        ("wezterm", Code::Rxvt),
        ("warp", Code::Rxvt),
        ("rxvt", Code::Rxvt),
        ("contour", Code::Rxvt),
        ("iterm", Code::Iterm),
    ];
    let mut known = known.iter().filter(|(part, _)| name.contains(part));
    known.next().map(|(_, code)| *code)
}

/// The name of a folder or an agent can hold anything, also the end of the code it is put in.
fn one_line(text: &str, most: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    plain(&text)
        .chars()
        .filter(|c| !c.is_control())
        .take(most)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(variables: &[(&str, &str)]) -> Desktop {
        Desktop::find(|name| {
            let found = variables.iter().find(|(known, _)| *known == name);
            found.map(|(_, value)| value.into())
        })
    }

    fn sent(variables: &[(&str, &str)]) -> Option<String> {
        at(variables).message("Varuna in shop", "It is done.")
    }

    #[test]
    fn each_terminal_gets_the_code_it_knows() {
        let begins = |variables: &[(&str, &str)]| {
            let sent = sent(variables).unwrap_or_default();
            sent.split(';').next().unwrap_or_default().to_owned()
        };
        for (name, value, code) in [
            ("TERM", "xterm-kitty", "\x1b]99"),
            ("TERM", "foot-extra", "\x1b]99"),
            ("KITTY_WINDOW_ID", "3", "\x1b]99"),
            ("ZELLIJ", "0", "\x1b]99"),
            ("TERM", "xterm-ghostty", "\x1b]777"),
            ("TERM_PROGRAM", "WezTerm", "\x1b]777"),
            ("TERM_PROGRAM", "WarpTerminal", "\x1b]777"),
            ("WT_SESSION", "a-b", "\x1b]777"),
            ("VTE_VERSION", "7600", "\x1b]777"),
            ("KONSOLE_VERSION", "250400", "\x1b]777"),
            ("TERM_PROGRAM", "iTerm.app", "\x1b]9"),
            ("LC_TERMINAL", "iTerm2", "\x1b]9"),
        ] {
            assert_eq!(begins(&[(name, value)]), code, "{name}={value}");
        }
    }

    #[test]
    fn a_terminal_nobody_knows_gets_nothing() {
        assert_eq!(sent(&[("TERM", "xterm-256color")]), None);
        assert_eq!(sent(&[]), None);
    }

    #[test]
    fn a_terminal_started_in_another_one_counts_as_itself() {
        let inherited = [("TERM_PROGRAM", "iTerm.app"), ("TERM", "xterm-kitty")];
        assert!(sent(&inherited).unwrap().starts_with("\x1b]99;"));
    }

    #[test]
    fn tmux_is_asked_to_pass_it_on() {
        let sent = sent(&[
            ("TERM", "tmux-256color"),
            ("TMUX", "x"),
            ("VTE_VERSION", "7600"),
        ]);
        let wrapped = "\x1bPtmux;\x1b\x1b]777;notify;Varuna in shop;It is done.\x07\x1b\\";
        assert_eq!(sent.unwrap(), wrapped);
    }

    #[test]
    fn a_name_cannot_end_the_code_it_stands_in() {
        let desktop = at(&[("TERM", "rxvt")]);
        let name = "a\x07b\x1b]52;c;eA==\x07\u{9c}c;d\ne";
        let sent = desktop.message(name, &"long ".repeat(100)).unwrap();
        let inside = sent.strip_prefix("\x1b]777;notify;").unwrap();
        let inside = inside.strip_suffix('\x07').unwrap();
        assert!(!inside.chars().any(char::is_control), "{inside:?}");
        assert_eq!(inside.matches(';').count(), 1, "{inside:?}");
        assert!(inside.chars().count() <= MAX_TITLE + 1 + MAX_TEXT);
    }
}
