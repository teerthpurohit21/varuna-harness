//! The lines at the bottom of the terminal that Varuna redraws. Everything above them is ordinary
//! scrollback, which stays after Varuna has gone.

use std::io::Write;

use crossterm::event::{DisableBracketedPaste, PopKeyboardEnhancementFlags};
use crossterm::{execute, terminal};

use super::text;
use crate::Result;

/// The terminal, taken over for one chat. Dropping it gives the terminal back.
pub struct Screen {
    live: Live,
    size: (usize, usize),
    active: bool,
    /// How the terminal was before Varuna. A program that borrowed it may leave it in another state.
    #[cfg(unix)]
    before: Option<libc::termios>,
}

impl Screen {
    pub fn open() -> Result<Self> {
        let mut screen = Self {
            live: Live::default(),
            size: (80, 24),
            active: false,
            #[cfg(unix)]
            before: mode(),
        };
        screen.resume()?;
        Ok(screen)
    }

    /// A screen nobody sees.
    #[cfg(test)]
    pub fn off(columns: usize, rows: usize) -> Self {
        Self {
            live: Live::default(),
            size: (columns, rows),
            active: false,
            #[cfg(unix)]
            before: None,
        }
    }

    /// Columns and rows.
    pub fn size(&self) -> (usize, usize) {
        self.size
    }

    /// Put text into the scrollback and redraw the live lines under it.
    pub fn draw(&mut self, above: &str, lines: &[String], cursor: Option<(usize, usize)>) {
        // Another program has the terminal.
        if !self.active {
            return;
        }
        self.live.draw(above, lines, cursor, self.size);
    }

    /// The user may be looking at another window.
    pub fn bell(&self) {
        if self.active {
            write("\x07");
        }
    }

    pub fn resized(&mut self) {
        let old = self.size;
        self.size = size();
        if old.0 != self.size.0 {
            self.live.resized(self.size.0);
        }
    }

    /// Hand the terminal to another program, such as a vendor's sign-in.
    pub fn pause(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        write(&self.live.frame("", Vec::new(), None));
        restore();
    }

    pub fn resume(&mut self) -> Result<()> {
        #[cfg(unix)]
        if let Some(before) = &self.before {
            // SAFETY: a plain termios call on fd 0 with a struct the kernel filled.
            unsafe { libc::tcsetattr(0, libc::TCSANOW, before) };
        }
        terminal::enable_raw_mode()?;
        keep_line_ends();
        self.active = true;
        self.size = size();
        // On Windows the marks around a paste would arrive as typed keys, see `keys`.
        #[cfg(unix)]
        let _ = execute!(
            std::io::stdout(),
            crossterm::event::EnableBracketedPaste,
            crossterm::event::PushKeyboardEnhancementFlags(
                crossterm::event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
            )
        );
        Ok(())
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        self.pause();
    }
}

/// Whether a chat has the terminal now.
pub fn is_open() -> bool {
    terminal::is_raw_mode_enabled().unwrap_or(false)
}

/// Also called when the program crashes, so it must be safe to call at any time.
pub fn restore() {
    if !is_open() {
        return;
    }
    // The last one is an error on Windows, and nothing after an error is done.
    let _ = execute!(
        std::io::stdout(),
        crossterm::cursor::Show,
        DisableBracketedPaste,
        PopKeyboardEnhancementFlags
    );
    let _ = terminal::disable_raw_mode();
}

pub fn size() -> (usize, usize) {
    match terminal::size() {
        Ok((columns, rows)) if columns > 0 && rows > 0 => (columns.into(), rows.into()),
        _ => (80, 24),
    }
}

fn write(frame: &str) {
    // The message about the crash stands where the live lines were, and must not be erased.
    if std::thread::panicking() {
        return;
    }
    let mut out = std::io::stdout().lock();
    // A terminal that has gone away ends the chat through its hang-up signal.
    let _ = out.write_all(frame.as_bytes());
    let _ = out.flush();
}

/// Raw mode also stops "\n" from starting at the left edge. Turn that back on, so a stray message from a
/// library or a child still reads normally.
fn keep_line_ends() {
    #[cfg(unix)]
    if let Some(mut mode) = mode() {
        mode.c_oflag |= libc::OPOST | libc::ONLCR;
        // SAFETY: a plain termios call on fd 0 with a struct the kernel filled.
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &mode) };
    }
}

#[cfg(unix)]
fn mode() -> Option<libc::termios> {
    // SAFETY: a plain termios call on fd 0 that fills the zeroed struct.
    unsafe {
        let mut mode: libc::termios = std::mem::zeroed();
        (libc::tcgetattr(0, &mut mode) == 0).then_some(mode)
    }
}

/// Whether the terminal breaks lines anew when its width changes. Most do.
fn rewraps(env: impl Fn(&str) -> Option<String>) -> bool {
    let old = env("TERM").is_some_and(|term| term == "linux" || term.starts_with("vt"));
    let screen = env("STY").is_some() && env("TMUX").is_none();
    let xterm = env("XTERM_VERSION").is_some() && env("TMUX").is_none();
    !(old || screen || xterm)
}

/// What is on screen now, and where the cursor sits in it.
#[derive(Default)]
pub struct Live {
    lines: Vec<String>,
    cursor: (usize, usize),
    hidden: bool,
    columns: usize,
}

impl Live {
    /// Put text into the scrollback and redraw the live lines under it, in a window of `size`.
    pub fn draw(
        &mut self,
        above: &str,
        lines: &[String],
        cursor: Option<(usize, usize)>,
        (columns, rows): (usize, usize),
    ) {
        // A live area taller than the window could not be moved back over.
        let skip = lines.len().saturating_sub(rows.saturating_sub(1).max(1));
        // One row each, or the count of rows to move back over would be wrong. The last column stays
        // free, because clearing the rest of a full row takes its last character in some terminals.
        let lines = lines[skip..].iter().map(|l| {
            text::cut(
                &l.replace(['\n', '\r', '\t'], " "),
                columns.saturating_sub(1),
            )
        });
        let cursor = cursor.map(|(row, column)| (row.saturating_sub(skip), column));
        self.columns = columns;
        write(&self.frame(above, lines.collect(), cursor));
    }

    /// The window has another width now.
    pub fn resized(&mut self, columns: usize) {
        let rewraps = rewraps(|name| std::env::var(name).ok());
        write(&self.reflowed(columns, rewraps));
    }

    /// The bytes that turn the old live lines into `above`, followed by the new live lines. Nothing is
    /// blanked first, so nothing flickers.
    fn frame(&mut self, above: &str, lines: Vec<String>, cursor: Option<(usize, usize)>) -> String {
        let last = lines.len().saturating_sub(1);
        let at = cursor.unwrap_or((last, 0));
        if above.is_empty() && lines == self.lines && at == self.cursor {
            return String::new();
        }
        let mut out = String::from("\x1b[?2026h\r");
        if self.cursor.0 > 0 {
            out += &format!("\x1b[{}A", self.cursor.0);
        }
        // A tab moves on without erasing, so letters of the old live lines would stay in the gap.
        for line in above.replace('\t', "    ").lines() {
            out += line;
            let wide = text::width(line);
            // After a full row xterm still stands on its last character, and would clear that.
            if wide == 0 || self.columns == 0 || !wide.is_multiple_of(self.columns) {
                out += "\x1b[K";
            }
            out += "\r\n";
        }
        // No wrapping here: a character the terminal finds wider than we do must not add a row.
        out += "\x1b[?7l";
        out += &lines.join("\x1b[K\r\n");
        out += "\x1b[K\x1b[J\x1b[?7h";
        if last > at.0 {
            out += &format!("\x1b[{}A", last - at.0);
        }
        out += "\r";
        if at.1 > 0 {
            out += &format!("\x1b[{}C", at.1);
        }
        let hide = cursor.is_none() && !lines.is_empty();
        if hide != self.hidden {
            out += if hide { "\x1b[?25l" } else { "\x1b[?25h" };
        }
        out += "\x1b[?2026l";
        self.hidden = hide;
        self.cursor = at;
        self.lines = lines;
        out
    }

    /// The window changed width. Clear the live lines, which most terminals have already broken anew.
    fn reflowed(&mut self, columns: usize, rewraps: bool) -> String {
        let columns = if rewraps { columns } else { usize::MAX };
        let rows = |line: &String| text::width(line).div_ceil(columns).max(1);
        let above: usize = self.lines.iter().take(self.cursor.0).map(rows).sum();
        let up = above + self.cursor.1 / columns;
        self.lines.clear();
        self.cursor = (0, 0);
        match up {
            0 => "\r\x1b[J".into(),
            up => format!("\r\x1b[{up}A\x1b[J"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(all: &[&str]) -> Vec<String> {
        all.iter().map(|l| (*l).to_string()).collect()
    }

    fn terminal(rows: u16, columns: u16) -> vt100::Parser {
        let [rows, columns] = [rows, columns].map(|n| std::num::NonZeroU16::new(n).unwrap());
        vt100::Parser::new(rows, columns, 20)
    }

    #[test]
    fn text_goes_above_and_the_live_lines_stay_last() {
        let mut terminal = terminal(6, 20);
        let mut live = Live::default();
        terminal.process(
            live.frame("", lines(&["busy", "> hi"]), Some((1, 4)))
                .as_bytes(),
        );
        terminal.process(
            live.frame("one\ntwo", lines(&["> hi"]), Some((0, 4)))
                .as_bytes(),
        );
        assert_eq!(terminal.screen().contents(), "one\ntwo\n> hi");
        assert_eq!(terminal.screen().cursor_position(), (2, 4));
    }

    #[test]
    fn a_full_window_scrolls_and_loses_nothing() {
        let mut terminal = terminal(4, 20);
        let mut live = Live::default();
        for n in 0..9 {
            let frame = live.frame(&format!("line {n}"), lines(&["busy", "> "]), Some((1, 2)));
            terminal.process(frame.as_bytes());
        }
        assert_eq!(terminal.screen().contents(), "line 7\nline 8\nbusy\n> ");
        terminal.screen_mut().set_scrollback(7);
        assert_eq!(
            terminal.screen().contents(),
            "line 0\nline 1\nline 2\nline 3"
        );
    }

    #[test]
    fn long_text_above_wraps_without_leftovers() {
        let mut terminal = terminal(8, 10);
        let mut live = Live::default();
        terminal.process(
            live.frame("", lines(&["xxxxxxxxx", "xxxxxxxxx", "xx"]), None)
                .as_bytes(),
        );
        terminal.process(
            live.frame("abcdefghijklm", lines(&["> "]), Some((0, 2)))
                .as_bytes(),
        );
        assert_eq!(terminal.screen().contents(), "abcdefghijklm\n> ");
    }

    #[test]
    fn the_same_picture_is_not_drawn_twice() {
        let mut live = Live::default();
        live.frame("", lines(&["> "]), Some((0, 2)));
        assert_eq!(live.frame("", lines(&["> "]), Some((0, 2))), "");
    }

    #[test]
    fn after_a_narrower_window_every_old_row_is_cleared() {
        let mut live = Live::default();
        live.frame("", lines(&["0123456789", "> 01234567"]), Some((1, 9)));
        // At five columns: two rows, and the cursor is on the second row of the last line.
        assert_eq!(live.reflowed(5, true), "\r\x1b[3A\x1b[J");
    }

    #[test]
    fn a_terminal_that_does_not_rewrap_keeps_its_output() {
        let mut terminal = terminal(8, 40);
        let mut live = Live::default();
        let agents = [
            "claude  reading files and more",
            "codex   running the tests now",
            "> ",
        ];
        terminal.process(
            live.frame("one\ntwo", lines(&agents), Some((2, 2)))
                .as_bytes(),
        );
        let size = [8, 20].map(|n| std::num::NonZeroU16::new(n).unwrap());
        terminal.screen_mut().set_size(size[0], size[1]);
        terminal.process(live.reflowed(20, false).as_bytes());
        assert_eq!(terminal.screen().contents().trim_end(), "one\ntwo");

        let env = |set: &'static str| move |name: &str| (name == set).then(|| "1".to_string());
        assert!(
            rewraps(env("COLORTERM")) && !rewraps(env("XTERM_VERSION")) && !rewraps(env("STY"))
        );
    }

    #[test]
    fn a_full_row_is_not_cleared_behind_its_last_character() {
        let mut live = Live {
            columns: 4,
            ..Live::default()
        };
        let frame = live.frame("abcd\nabc", Vec::new(), None);
        assert!(
            frame.contains("abcd\r\n") && frame.contains("abc\x1b[K\r\n"),
            "{frame:?}"
        );
    }

    /// Its message stands where the live lines were, so taking those away would erase it.
    #[test]
    fn a_crash_leaves_its_message_on_screen() {
        const CRASH: &str = "VARUNA_TEST_CRASH";
        if std::env::var_os(CRASH).is_some() {
            let mut screen = Screen::off(80, 24);
            screen.active = true;
            screen.draw("", &lines(&["busy", "> "]), None);
            panic!("the message");
        }
        let test = "cli::screen::tests::a_crash_leaves_its_message_on_screen";
        let crashed = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env(CRASH, "1")
            .output()
            .unwrap();
        let shown = String::from_utf8_lossy(&crashed.stdout);
        assert_eq!(shown.matches("\x1b[?2026h").count(), 1, "{shown:?}");
    }

    #[test]
    fn a_tab_leaves_nothing_of_the_old_line() {
        let mut terminal = terminal(4, 20);
        let mut live = Live::default();
        terminal.process(live.frame("", lines(&["> abcdefghij"]), None).as_bytes());
        terminal.process(live.frame("a\tb", lines(&["> "]), None).as_bytes());
        assert!(terminal.screen().contents().starts_with("a    b\n"));
    }
}
