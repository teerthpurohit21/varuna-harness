//! The window a chat has for itself while it runs. The terminal keeps what was in it before, and shows
//! that again when the chat ends.

use std::io::Write;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, EnableFocusChange, PopKeyboardEnhancementFlags,
};
use crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::{execute, terminal};

use super::notice::Desktop;
use super::text::{self, Joint, Row};
use crate::Result;

/// Presses, the wheel, and movement while a button is held. Not every movement: that is a flood nobody
/// needs, and crossterm's own command asks for it.
#[cfg(unix)]
const MOUSE_ON: &str = "\x1b[?1000h\x1b[?1002h\x1b[?1006h";
#[cfg(unix)]
const MOUSE_OFF: &str = "\x1b[?1006l\x1b[?1002l\x1b[?1000l";

/// The terminal, taken over for one chat. Dropping it gives the terminal back.
pub struct Screen {
    size: (usize, usize),
    active: bool,
    picture: Picture,
    desktop: Desktop,
    /// Whether the user is at this window. `None` until the terminal says so, and some never do.
    in_front: Option<bool>,
    /// How the terminal was before Varuna. A program that borrowed it may leave it in another state.
    #[cfg(unix)]
    before: Option<libc::termios>,
}

impl Screen {
    pub fn open() -> Result<Self> {
        let mut screen = Self {
            size: (80, 24),
            active: false,
            picture: Picture::default(),
            desktop: Desktop::find(|name| std::env::var_os(name)),
            in_front: None,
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
            size: (columns, rows),
            active: false,
            picture: Picture::default(),
            desktop: Desktop::default(),
            in_front: None,
            #[cfg(unix)]
            before: None,
        }
    }

    /// Columns and rows.
    pub fn size(&self) -> (usize, usize) {
        self.size
    }

    /// Show these rows, from the top of the window.
    pub fn draw(&mut self, rows: &[Row], cursor: Option<(usize, usize)>) {
        // Another program has the terminal.
        if self.active {
            write(&self.picture.change(rows, cursor, self.size));
        }
    }

    /// The user may be looking at another window.
    pub fn bell(&self) {
        if self.active {
            write("\x07");
        }
    }

    pub fn is_in_front(&mut self, in_front: bool) {
        self.in_front = Some(in_front);
    }

    /// Tell a user who is known to be elsewhere. Not every terminal does it.
    pub fn tell(&self, title: &str, text: &str) {
        if self.active
            && self.in_front == Some(false)
            && let Some(message) = self.desktop.message(title, text)
        {
            write(&message);
        }
    }

    /// Ask the terminal to put this on the clipboard, which also works from another computer. Not every
    /// terminal does it.
    pub fn copy(&self, text: &str) {
        if self.active {
            write(&format!("\x1b]52;c;{}\x07", STANDARD.encode(text)));
        }
    }

    /// The window has another size, or something else has written to it.
    pub fn resized(&mut self) {
        if self.active {
            self.size = size();
        }
        self.picture = Picture::default();
    }

    /// Hand the terminal to another program, such as a vendor's sign-in, as it was before the chat.
    pub fn pause(&mut self) {
        if std::mem::take(&mut self.active) {
            restore();
        }
    }

    pub fn resume(&mut self) -> Result<()> {
        #[cfg(unix)]
        if let Some(before) = &self.before {
            // SAFETY: a plain termios call on fd 0 with a struct the kernel filled.
            unsafe { libc::tcsetattr(0, libc::TCSANOW, before) };
        }
        terminal::enable_raw_mode()?;
        keep_line_ends();
        // From here on the terminal has to be given back, also if the rest of this fails.
        self.active = true;
        // Whoever came or went in the meantime was not reported to us.
        self.in_front = None;
        let mut out = std::io::stdout();
        execute!(out, EnterAlternateScreen, EnableFocusChange)?;
        // On Windows the marks around a paste would arrive as typed keys, see `keys`. A terminal keeps the
        // keyboard's mode for each screen, so this comes after entering ours.
        #[cfg(unix)]
        execute!(
            out,
            crossterm::event::EnableBracketedPaste,
            crossterm::event::PushKeyboardEnhancementFlags(
                crossterm::event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
            ),
            crossterm::style::Print(MOUSE_ON)
        )?;
        #[cfg(windows)]
        execute!(out, crossterm::event::EnableMouseCapture)?;
        self.resized();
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
    let mut out = std::io::stdout();
    // Nothing can be done about a terminal that has gone away. This one is alone because it is always an
    // error on Windows, and nothing after an error is done.
    let _ = execute!(out, PopKeyboardEnhancementFlags);
    #[cfg(unix)]
    let _ = execute!(out, crossterm::style::Print(MOUSE_OFF));
    #[cfg(windows)]
    let _ = execute!(out, crossterm::event::DisableMouseCapture);
    let _ = execute!(
        out,
        crossterm::cursor::Show,
        DisableFocusChange,
        DisableBracketedPaste,
        LeaveAlternateScreen
    );
    let _ = terminal::disable_raw_mode();
}

pub fn size() -> (usize, usize) {
    match terminal::size() {
        Ok((columns, rows)) if columns > 0 && rows > 0 => (columns.into(), rows.into()),
        _ => (80, 24),
    }
}

pub fn write(frame: &str) {
    // The message about the crash is on the terminal by now, and must not be drawn over.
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

/// What is in the window now, to write only what changes. Nothing is blanked first, so nothing flickers.
#[derive(Default)]
struct Picture {
    /// `None` when nobody knows what is there.
    rows: Option<Vec<Drawn>>,
    cursor: Option<(usize, usize)>,
}

#[derive(Clone, PartialEq, Eq)]
struct Drawn {
    text: String,
    /// The terminal goes on in the next row by itself.
    runs_on: bool,
}

impl Picture {
    /// The bytes that turn what is there into these rows.
    fn change(
        &mut self,
        rows: &[Row],
        cursor: Option<(usize, usize)>,
        (columns, high): (usize, usize),
    ) -> String {
        let last = rows.len().min(high).saturating_sub(1);
        let mut new: Vec<Drawn> = rows
            .iter()
            .take(high)
            .enumerate()
            .map(|(n, row)| Drawn {
                text: text::cut(&row.text.replace(['\n', '\r', '\t'], " "), columns),
                // Where terminals may not agree on the end of the row, each row is drawn for itself.
                runs_on: row.joint == Joint::Edge && n < last && text::fills(&row.text, columns),
            })
            .collect();
        new.resize(
            high,
            Drawn {
                text: String::new(),
                runs_on: false,
            },
        );
        let old = self.rows.take();
        let mut body = String::new();
        if old.is_none() {
            body += "\x1b[0m\x1b[2J";
        }
        let mut from = 0;
        while from < new.len() {
            let more = new[from..].iter().take_while(|row| row.runs_on).count();
            let until = (from + more + 1).min(new.len());
            let same = old
                .as_ref()
                .is_some_and(|old| old.get(from..until) == Some(&new[from..until]));
            if !same {
                body += &draw(&new[from..until], from, columns);
            }
            from = until;
        }
        let moved = cursor != self.cursor || old.is_none();
        self.rows = Some(new);
        self.cursor = cursor;
        if body.is_empty() && !moved {
            return String::new();
        }
        let end = match cursor {
            Some((row, column)) => format!("\x1b[{};{}H\x1b[?25h", row + 1, column + 1),
            None => "\x1b[?25l".into(),
        };
        // All at once, in terminals that can, and without wrapping: what is too wide after all must not
        // move everything below it.
        format!("\x1b[?2026h\x1b[?25l\x1b[?7l{body}\x1b[?7h{end}\x1b[?2026l")
    }
}

/// Rows that belong together, from this one on.
fn draw(rows: &[Drawn], at: usize, columns: usize) -> String {
    if let [row] = rows {
        // After a full row some terminals still stand on its last character, and would clear that.
        let clear = if text::width(&row.text) < columns {
            "\x1b[K"
        } else {
            ""
        };
        return format!("\x1b[{};1H{}{clear}", at + 1, text::anchored(&row.text, at));
    }
    let blank: String = (at..at + rows.len())
        .map(|row| format!("\x1b[{};1H\x1b[K", row + 1))
        .collect();
    let text: String = rows
        .iter()
        .enumerate()
        .map(|(n, row)| text::anchored(&row.text, at + n))
        .collect();
    format!("{blank}\x1b[{};1H\x1b[?7h{text}\x1b[?7l", at + 1)
}

/// What a terminal that draws every character alone makes of these rows.
#[cfg(test)]
pub fn seen(rows: &[Row], columns: u16) -> String {
    let high = u16::try_from(rows.len()).unwrap();
    let [lines, wide] = [high, columns].map(|n| std::num::NonZeroU16::new(n).unwrap());
    let mut terminal = vt100::Parser::new(lines, wide, 0);
    let size = (columns.into(), high.into());
    let bytes = Picture::default().change(rows, None, size);
    terminal.process(bytes.as_bytes());
    terminal.screen().contents()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terminal(columns: u16, rows: u16) -> vt100::Parser {
        let [rows, columns] = [rows, columns].map(|n| std::num::NonZeroU16::new(n).unwrap());
        vt100::Parser::new(rows, columns, 20)
    }

    fn rows(all: &[&str]) -> Vec<Row> {
        all.iter().map(|row| Row::new(*row)).collect()
    }

    #[test]
    fn only_what_changed_is_written() {
        let mut terminal = terminal(20, 4);
        let mut picture = Picture::default();
        let size = (20, 4);
        let first = picture.change(&rows(&["one", "two", "> "]), Some((2, 2)), size);
        terminal.process(first.as_bytes());
        assert_eq!(terminal.screen().contents(), "one\ntwo\n> ");
        assert_eq!(terminal.screen().cursor_position(), (2, 2));

        let second = picture.change(&rows(&["one", "2", "> "]), Some((2, 2)), size);
        assert!(!second.contains("one"), "{second:?}");
        terminal.process(second.as_bytes());
        assert_eq!(terminal.screen().contents(), "one\n2\n> ");
        let same = picture.change(&rows(&["one", "2", "> "]), Some((2, 2)), size);
        assert_eq!(same, "");
    }

    #[test]
    fn a_character_drawn_wider_than_we_count_moves_nothing_after_it() {
        for sign in ["👍🏽", "👩\u{200d}💻", "ក្ក"] {
            let mut terminal = terminal(20, 2);
            let row = text::pad(&format!("{} end", sign.repeat(3)), 19) + "│";
            let bytes = Picture::default().change(&rows(&[&row]), None, (20, 2));
            terminal.process(bytes.as_bytes());
            let shown = terminal.screen().contents();
            assert!(shown.contains(" end"), "{sign}: {shown}");
            assert_eq!(terminal.screen().cell(0, 19).unwrap().contents(), "│");
        }
    }

    #[test]
    fn nothing_old_stays_beside_a_character_that_is_drawn_narrower() {
        let mut picture = Picture::default();
        picture.change(&rows(&["abcdef"]), None, (20, 1));
        let bytes = picture.change(&rows(&["日x"]), None, (20, 1));
        assert!(bytes.contains("\u{1b}[2X日"), "{bytes:?}");
    }

    #[test]
    fn a_picture_that_fills_the_window_does_not_scroll_it() {
        let mut terminal = terminal(4, 3);
        let mut picture = Picture::default();
        let all = rows(&["abcd", "efgh", "ijkl", "never"]);
        let bytes = picture.change(&all, None, (4, 3));
        terminal.process(bytes.as_bytes());
        assert_eq!(terminal.screen().contents(), "abcd\nefgh\nijkl");
        assert!(terminal.screen().hide_cursor());
    }

    #[test]
    fn a_line_that_runs_on_is_one_line_for_the_terminal_too() {
        let mut terminal = terminal(4, 4);
        let mut picture = Picture::default();
        let mut all = rows(&["old!", "abcd", "ef", "end"]);
        terminal.process(picture.change(&all, None, (4, 4)).as_bytes());
        all[1].joint = Joint::Edge;
        terminal.process(picture.change(&all, None, (4, 4)).as_bytes());
        assert_eq!(terminal.screen().contents(), "old!\nabcdef\nend");
        assert!(terminal.screen().row_wrapped(1));
    }

    #[test]
    fn line_ends_in_a_row_move_nothing() {
        let mut terminal = terminal(20, 3);
        let mut picture = Picture::default();
        let bytes = picture.change(&rows(&["a\nb\tc\rd", "next"]), None, (20, 3));
        terminal.process(bytes.as_bytes());
        assert_eq!(terminal.screen().contents(), "a b c d\nnext");
    }

    /// The message has to be where the user is afterwards, and the shell has to be usable.
    #[cfg(unix)]
    #[test]
    fn a_crash_gives_the_terminal_back_and_leaves_its_message() {
        use std::io::Read;
        use std::os::fd::{FromRawFd, OwnedFd};
        const CRASH: &str = "VARUNA_TEST_WINDOW_CRASH";
        if std::env::var_os(CRASH).is_some() {
            crate::cli::prepare_for_crashes();
            // Only the end of this thread is the end of the chat.
            let main = std::thread::Builder::new().name("main".into());
            let crash = main.spawn(|| {
                let mut screen = Screen::open().unwrap();
                screen.draw(&rows(&["in the window"]), None);
                panic!("the message");
            });
            assert!(crash.unwrap().join().is_err());
            return;
        }
        let (mut near, mut far) = (0, 0);
        let none = std::ptr::null_mut();
        // SAFETY: two valid places for the descriptors, and null for what is not wanted.
        let made = unsafe { libc::openpty(&mut near, &mut far, none, none.cast(), none.cast()) };
        assert_eq!(made, 0);
        // SAFETY: both are new and owned by nobody else.
        let (mut near, far) =
            unsafe { (std::fs::File::from_raw_fd(near), OwnedFd::from_raw_fd(far)) };
        let tty = || std::process::Stdio::from(far.try_clone().unwrap());
        let test = "cli::screen::tests::a_crash_gives_the_terminal_back_and_leaves_its_message";
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env(CRASH, "1")
            .stdin(tty())
            .stdout(tty())
            .stderr(tty())
            .spawn()
            .unwrap();
        let written = std::thread::spawn(move || {
            let (mut all, mut chunk) = (Vec::new(), [0; 4096]);
            while let Ok(count @ 1..) = near.read(&mut chunk) {
                all.extend(&chunk[..count]);
            }
            all
        });
        let _ = child.wait().unwrap();
        // The reader waits until nobody has the terminal any more.
        drop(far);
        let written = written.join().unwrap();
        let mut terminal = terminal(80, 24);
        terminal.process(&written);
        let screen = terminal.screen();
        assert!(String::from_utf8_lossy(&written).contains("in the window"));
        assert!(!screen.alternate_screen() && !screen.hide_cursor());
        assert_eq!(screen.mouse_protocol_mode(), vt100::MouseProtocolMode::None);
        let left = screen.contents();
        assert!(left.contains("the message"), "{left}");
        assert!(!left.contains("in the window"));
    }
}
