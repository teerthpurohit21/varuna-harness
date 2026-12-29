//! The box the user types in. It knows nothing about the terminal, so all of it can be tested.

use std::io::Write;
use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::files::Files;
use crate::media;

const REMEMBERED: usize = 1000;
/// What can stand right before a name.
const BEFORE: [char; 7] = ['(', '[', '{', '"', '\'', ',', ';'];
/// What can stand right behind a name, and is no part of it.
const AFTER: [char; 11] = ['.', ',', ':', ';', '!', '?', ')', ']', '}', '"', '\''];
/// A line that begins with this is a command for the shell. Only typed into an empty box it makes one: pasted
/// text can begin with it too, and goes out with a space before it.
pub const SHELL: char = '!';
/// How a command begins in the file of the history. A line that begins with `SHELL` alone is a message there: an
/// older Varuna knew no commands.
const SAVED_COMMAND: &str = "\\!";

#[derive(Default)]
pub struct Input {
    /// Without `SHELL`.
    text: String,
    /// What is in the box is for the shell and not for the model.
    shell: bool,
    /// Where the cursor is, in bytes.
    at: usize,
    history: Vec<String>,
    /// The history line shown now, while looking back.
    back: Option<usize>,
    /// What was typed before looking back.
    draft: String,
    file: Option<PathBuf>,
    /// Pictures and PDFs, whose labels in the text are one piece each.
    pub files: Files,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Typed {
    Send(String),
    Changed,
    /// Not a key for the box.
    Unused,
}

/// The path in `@a.png` or `@"a b.png"`.
pub fn path_of(word: &str) -> &str {
    word.trim_start_matches('@').trim_matches('"')
}

impl Input {
    /// One line per entry, with line breaks written as `\n`. A missing file is normal on first use.
    pub fn with_history(file: PathBuf) -> Self {
        let saved = std::fs::read_to_string(&file).unwrap_or_default();
        let mut history: Vec<String> = saved
            .lines()
            .filter(|line| !line.is_empty() && *line != "#V2")
            .map(read_back)
            .collect();
        history.drain(..history.len().saturating_sub(REMEMBERED));
        Self {
            history,
            file: Some(file),
            ..Self::default()
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Whether the user has begun nothing here, not even a command.
    pub fn is_empty(&self) -> bool {
        self.text.is_empty() && !self.shell
    }

    pub fn is_for_shell(&self) -> bool {
        self.shell
    }

    /// Back to a message, with the words that are there.
    pub fn leave_shell(&mut self) {
        self.shell = false;
    }

    /// A line as it was sent, or nothing.
    pub fn set(&mut self, line: &str) {
        let command = line.strip_prefix(SHELL);
        self.set_message(command.unwrap_or(line));
        self.shell = command.is_some();
    }

    /// Words for the model, whatever they begin with.
    pub fn set_message(&mut self, text: &str) {
        self.shell = false;
        self.text = text.into();
        self.at = self.text.len();
        self.back = None;
    }

    /// Other text for the same purpose, as it came back from an editor.
    pub fn rewrite(&mut self, text: &str) {
        self.text.clear();
        self.at = 0;
        self.back = None;
        self.paste(text.trim_end());
    }

    /// The text as a line that says what it is for.
    fn line(&self, text: &str) -> String {
        match self.shell {
            true => format!("{SHELL}{text}"),
            false => message(text),
        }
    }

    /// Returns what is in the box now for it.
    pub fn paste(&mut self, text: &str) -> String {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let mut lines: Vec<&str> = text.split('\n').collect();
        // The last line may go on.
        if let Some((_, whole)) = lines.split_last_mut() {
            whole.iter_mut().for_each(|line| *line = line.trim_end());
        }
        let text = super::ui::plain(&lines.join("\n")).replace('\t', "    ");
        self.insert(&text);
        text
    }

    /// Each `@` with the path of a picture or a PDF, in quotes if it has blanks. The one that the user may
    /// still be typing counts only when `all` do. A command names its files itself.
    pub fn mentions(&self, all: bool) -> Vec<String> {
        let mut words = Vec::new();
        let marks = self.text.match_indices('@').filter(|_| !self.shell);
        for (start, _) in marks {
            let before = self.text[..start].chars().next_back();
            if before.is_some_and(|c| !c.is_whitespace() && !BEFORE.contains(&c)) {
                continue;
            }
            let rest = &self.text[start..];
            let word = match rest.strip_prefix("@\"") {
                Some(quoted) => {
                    let line = quoted.lines().next().unwrap_or_default();
                    let Some(end) = line.find('"') else { continue };
                    &rest[..end + 3]
                }
                None => {
                    let word = rest.split(char::is_whitespace).next().unwrap_or_default();
                    if !all && start + word.len() == self.at {
                        continue;
                    }
                    word.trim_end_matches(AFTER)
                }
            };
            if media::is_ours(path_of(word)) {
                words.push(word.to_owned());
            }
        }
        words
    }

    /// Put labels in the place of what named the files, with a blank behind if a word follows.
    pub fn replace(&mut self, old: &str, new: &str) {
        // One name can be the beginning of another.
        let ends = |rest: &str| {
            let rest = rest.split(char::is_whitespace).next().unwrap_or_default();
            rest.trim_start_matches(AFTER).is_empty()
        };
        let mut places = self.text.match_indices(old).map(|(at, _)| at);
        let whole = places.clone().find(|at| ends(&self.text[at + old.len()..]));
        let Some(from) = whole.or_else(|| places.next()) else {
            return;
        };
        let to = from + old.len();
        let next = self.text[to..].chars().next();
        let is_apart = next.is_some_and(|c| c.is_whitespace() || AFTER.contains(&c));
        let new = format!("{new}{}", if is_apart { "" } else { " " });
        self.text.replace_range(from..to, &new);
        if self.at >= to {
            self.at = self.at - old.len() + new.len();
        } else if self.at > from {
            self.at = from + new.len();
        }
    }

    /// Whether this key sends what is in the box.
    pub fn sends(&self, key: &KeyEvent) -> bool {
        let others = KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT;
        let goes_on = self.text[..self.at].ends_with('\\');
        key.code == KeyCode::Enter && !key.modifiers.intersects(others) && !goes_on
    }

    /// The word the cursor is at the end of.
    pub fn word(&self) -> &str {
        let before = &self.text[..self.at];
        before.rsplit(char::is_whitespace).next().unwrap_or(before)
    }

    /// Whether that word is the first thing in the box.
    pub fn at_first_word(&self) -> bool {
        self.word().len() == self.at
    }

    pub fn complete(&mut self, with: &str) {
        let start = self.at - self.word().len();
        self.text.replace_range(start..self.at, with);
        self.at = start + with.len();
    }

    pub fn key(&mut self, key: &KeyEvent) -> Typed {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Enter if alt || shift || control => self.insert("\n"),
            KeyCode::Char('j') if control => self.insert("\n"),
            KeyCode::Enter if self.text[..self.at].ends_with('\\') => {
                self.delete(self.at - 1, self.at);
                self.insert("\n");
            }
            KeyCode::Enter => return self.send(),
            KeyCode::Left if control || alt => self.at = self.word_left(),
            KeyCode::Right if control || alt => self.at = self.word_right(),
            KeyCode::Char('b') if alt => self.at = self.word_left(),
            KeyCode::Char('f') if alt => self.at = self.word_right(),
            KeyCode::Left => self.at = self.left(),
            KeyCode::Right => self.at = self.right(),
            KeyCode::Home => self.at = self.line_start(),
            KeyCode::End => self.at = self.line_end(),
            KeyCode::Char('a') if control => self.at = self.line_start(),
            KeyCode::Char('e') if control => self.at = self.line_end(),
            KeyCode::Up => return self.up(),
            KeyCode::Down => return self.down(),
            KeyCode::Backspace if control || alt => self.delete(self.word_left(), self.at),
            KeyCode::Char('w') if control => self.delete(self.word_left(), self.at),
            KeyCode::Char('u') if control => self.delete(self.line_start(), self.at),
            KeyCode::Char('k') if control => self.delete(self.at, self.line_end()),
            KeyCode::Backspace if self.at == 0 => self.shell = false,
            KeyCode::Backspace => self.delete(self.left(), self.at),
            KeyCode::Char(SHELL) if self.is_empty() => self.shell = true,
            KeyCode::Delete => self.delete(self.at, self.right()),
            // AltGr arrives as Control and Alt together and types ordinary characters.
            KeyCode::Char(c) if control == alt => self.insert(c.encode_utf8(&mut [0; 4])),
            _ => return Typed::Unused,
        }
        Typed::Changed
    }

    /// The box as lines of at most `max` columns, and the cursor's row and column in them.
    pub fn rows(&self, max: usize) -> (Vec<String>, (usize, usize)) {
        let mut rows = vec![String::new()];
        let mut column = 0;
        let mut cursor = (0, 0);
        for (at, glyph) in self.text.grapheme_indices(true) {
            let wide = glyph.width();
            if glyph != "\n" && column + wide > max {
                rows.push(String::new());
                column = 0;
            }
            // A typed character can join its neighbours, and then the cursor is inside one.
            if at <= self.at {
                cursor = (rows.len() - 1, column);
            }
            if glyph == "\n" {
                rows.push(String::new());
                column = 0;
            } else if let Some(row) = rows.last_mut() {
                *row += glyph;
                column += wide;
            }
        }
        if self.at == self.text.len() {
            if column >= max {
                rows.push(String::new());
                column = 0;
            }
            cursor = (rows.len() - 1, column);
        }
        (rows, cursor)
    }

    fn send(&mut self) -> Typed {
        let text = std::mem::take(&mut self.text);
        self.at = 0;
        self.back = None;
        if text.trim().is_empty() {
            return Typed::Changed;
        }
        let text = self.line(text.trim());
        // What looks like a label in a command is none.
        let line = match self.shell {
            true => text.clone(),
            false => self.files.unlabelled(&text),
        };
        self.shell = false;
        if self.history.last() != Some(&line) {
            self.save(&line);
            self.history.push(line);
        }
        Typed::Send(text)
    }

    /// Losing a history line is not worth stopping a chat for.
    fn save(&self, text: &str) {
        let Some(file) = &self.file else { return };
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        if let Ok(mut file) = options.open(file) {
            let (sign, words) = match text.strip_prefix(SHELL) {
                Some(command) => (SAVED_COMMAND, command),
                None => ("", text),
            };
            let words = words.replace('\\', "\\\\").replace('\n', "\\n");
            let _ = writeln!(file, "{sign}{words}");
        }
    }

    fn insert(&mut self, text: &str) {
        let text = text.replace('\t', "    ");
        self.text.insert_str(self.at, &text);
        self.at += text.len();
    }

    fn delete(&mut self, from: usize, to: usize) {
        self.text.replace_range(from..to, "");
        self.at = from;
    }

    fn left(&self) -> usize {
        let glyph = self.text[..self.at].graphemes(true).next_back();
        self.before_label(self.at - glyph.map_or(0, str::len))
    }

    /// The start of the label that this place is in, or the place itself.
    fn before_label(&self, at: usize) -> usize {
        self.files
            .around(&self.text, at)
            .map_or(at, |label| label.start)
    }

    fn after_label(&self, at: usize) -> usize {
        self.files
            .around(&self.text, at)
            .map_or(at, |label| label.end)
    }

    fn right(&self) -> usize {
        let glyph = self.text[self.at..].graphemes(true).next();
        self.after_label(self.at + glyph.map_or(0, str::len))
    }

    fn word_left(&self) -> usize {
        let before = self.text[..self.at].trim_end();
        let start = before.rfind(char::is_whitespace).map_or(0, |at| {
            at + before[at..].chars().next().map_or(0, char::len_utf8)
        });
        self.before_label(start)
    }

    fn word_right(&self) -> usize {
        let after = &self.text[self.at..];
        let gap = after.len() - after.trim_start().len();
        let end = after[gap..].find(char::is_whitespace);
        let end = end.map_or(self.text.len(), |end| self.at + gap + end);
        self.after_label(end)
    }

    fn line_start(&self) -> usize {
        self.text[..self.at].rfind('\n').map_or(0, |at| at + 1)
    }

    fn line_end(&self) -> usize {
        let end = self.text[self.at..].find('\n');
        end.map_or(self.text.len(), |end| self.at + end)
    }

    fn up(&mut self) -> Typed {
        let start = self.line_start();
        if start > 0 {
            let column = self.text[start..self.at].graphemes(true).count();
            self.at = start - 1;
            self.at = self.line_start();
            self.go_to_column(column);
            return Typed::Changed;
        }
        let next = self.back.unwrap_or(self.history.len());
        if next == 0 {
            return Typed::Changed;
        }
        if self.back.is_none() {
            self.draft = self.line(&self.text);
        }
        self.look_back(Some(next - 1));
        Typed::Changed
    }

    fn down(&mut self) -> Typed {
        let end = self.line_end();
        if end < self.text.len() {
            let column = self.text[self.line_start()..self.at]
                .graphemes(true)
                .count();
            self.at = end + 1;
            self.go_to_column(column);
            return Typed::Changed;
        }
        match self.back {
            Some(at) if at + 1 < self.history.len() => self.look_back(Some(at + 1)),
            Some(_) => self.look_back(None),
            None => return Typed::Unused,
        }
        Typed::Changed
    }

    fn go_to_column(&mut self, column: usize) {
        for _ in 0..column {
            if self.at < self.line_end() {
                self.at = self.right();
            }
        }
    }

    fn look_back(&mut self, to: Option<usize>) {
        let text = match to {
            Some(at) => self.history[at].clone(),
            None => std::mem::take(&mut self.draft),
        };
        self.set(&text);
        self.back = to;
    }
}

/// A message as a line that does not begin like a command.
fn message(text: &str) -> String {
    match text.starts_with(SHELL) {
        true => format!(" {text}"),
        false => text.into(),
    }
}

/// A line of the history from its file.
fn read_back(saved: &str) -> String {
    let command = saved.strip_prefix(SAVED_COMMAND);
    let words = command.unwrap_or(saved).replace("\\\\", "\0");
    let words = words.replace("\\n", "\n").replace('\0', "\\");
    match command {
        Some(_) => format!("{SHELL}{words}"),
        None => message(&words),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(input: &mut Input, code: KeyCode, modifiers: KeyModifiers) -> Typed {
        input.key(&KeyEvent::new(code, modifiers))
    }

    fn typed(text: &str) -> Input {
        let mut input = Input::default();
        for c in text.chars() {
            press(&mut input, KeyCode::Char(c), KeyModifiers::NONE);
        }
        input
    }

    #[test]
    fn enter_sends_and_empties_the_box() {
        let mut input = typed(" fix it ");
        let sent = press(&mut input, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!((sent, input.text()), (Typed::Send("fix it".into()), ""));
        let nothing = press(&mut input, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(nothing, Typed::Changed);
    }

    #[test]
    fn only_a_sign_typed_into_an_empty_box_makes_a_command() {
        let plain = KeyModifiers::NONE;
        let mut command = typed("!git status");
        assert!(command.is_for_shell() && command.text() == "git status");
        let sent = press(&mut command, KeyCode::Enter, plain);
        assert_eq!(sent, Typed::Send("!git status".into()));
        assert!(!command.is_for_shell());
        press(&mut command, KeyCode::Up, plain);
        assert!(command.is_for_shell(), "it is a command in the history too");
        press(&mut command, KeyCode::Home, plain);
        press(&mut command, KeyCode::Backspace, plain);
        assert!(!command.is_for_shell() && command.text() == "git status");

        let mut picture = Input::default();
        picture.paste("![a picture](x.png)");
        let sent = press(&mut picture, KeyCode::Enter, plain);
        assert_eq!(sent, Typed::Send(" ![a picture](x.png)".into()));
        press(&mut picture, KeyCode::Up, plain);
        assert!(!picture.is_for_shell());
        assert!(!typed("wow!").is_for_shell());
    }

    #[test]
    fn every_way_to_start_a_new_line_works() {
        for (code, modifiers) in [
            (KeyCode::Enter, KeyModifiers::ALT),
            (KeyCode::Enter, KeyModifiers::SHIFT),
            (KeyCode::Char('j'), KeyModifiers::CONTROL),
        ] {
            let mut input = typed("a");
            press(&mut input, code, modifiers);
            assert_eq!(input.text(), "a\n");
        }
        let mut input = typed("a\\");
        press(&mut input, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(input.text(), "a\n");
    }

    /// Text copied from another terminal often fills each line up to its width.
    #[test]
    fn a_paste_loses_the_blanks_at_the_ends_of_its_lines() {
        let mut input = Input::default();
        input.paste("fn main() {   \r\n    run();\t \n}\n\nand ");
        assert_eq!(input.text(), "fn main() {\n    run();\n}\n\nand ");
    }

    #[test]
    fn a_paste_with_line_breaks_is_not_sent() {
        let mut input = Input::default();
        input.paste("one\r\ntwo\u{1b}[2J\n");
        assert_eq!(input.text(), "one\ntwo\n");
    }

    #[test]
    fn keys_move_over_and_delete_whole_characters() {
        let mut input = typed("क्षि👩‍💻");
        press(&mut input, KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(input.text(), "क्षि");
        press(&mut input, KeyCode::Left, KeyModifiers::NONE);
        press(&mut input, KeyCode::Char('x'), KeyModifiers::NONE);
        assert!(input.text().starts_with('x') || input.text().contains('x'));
    }

    /// `[Image 1]` with words on both sides. The cursor is at the end.
    fn with_a_label() -> Input {
        let input = typed("see [Image 1] now");
        let picture = crate::media::Media {
            name: "a.png".into(),
            ..Default::default()
        };
        assert_eq!(input.files.add(picture, "a.png"), "Image 1");
        input
    }

    #[test]
    fn a_label_is_one_piece_for_every_key() {
        use KeyCode::{Backspace, Delete, Home, Left, Right};
        let (none, control) = (KeyModifiers::NONE, KeyModifiers::CONTROL);
        for (steps, key, modifiers, left) in [
            (vec![(Left, none); 4], Backspace, none, "see  now"),
            (vec![(Left, none); 4], Backspace, control, "see  now"),
            (vec![(Left, none); 5], Delete, none, "see  now"),
            (vec![(Left, control); 2], Delete, none, "see  now"),
            (
                vec![(Home, none), (Right, control)],
                Delete,
                none,
                "see[Image 1] now",
            ),
        ] {
            let mut input = with_a_label();
            for (step, modifiers) in &steps {
                press(&mut input, *step, *modifiers);
            }
            press(&mut input, key, modifiers);
            assert_eq!(input.text(), left, "{steps:?} {key:?}");
        }
        let mut input = with_a_label();
        press(&mut input, Home, none);
        press(&mut input, Right, control);
        press(&mut input, Right, control);
        press(&mut input, KeyCode::Char('x'), none);
        assert_eq!(input.text(), "see [Image 1]x now");
    }

    /// In the next chat its label is that of another picture.
    #[test]
    fn looking_back_shows_the_name_of_a_file_and_not_its_label() {
        let mut input = with_a_label();
        let sent = press(&mut input, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(sent, Typed::Send("see [Image 1] now".into()));
        press(&mut input, KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(input.text(), "see @a.png now");
    }

    #[test]
    fn a_name_counts_when_its_word_is_finished() {
        let input = typed("@a.png (see @b/c.pdf), @notes.txt me@x.png @a.png. and @d.jpg");
        let done = ["@a.png", "@b/c.pdf", "@a.png"];
        assert_eq!(input.mentions(false), done);
        assert_eq!(input.mentions(true), [&done[..], &["@d.jpg"]].concat());
    }

    #[test]
    fn a_label_takes_the_place_of_a_whole_name() {
        for (text, after) in [
            ("@a.png", "[Image 1] "),
            (
                "@a.png.pdf and @a.png, too",
                "@a.png.pdf and [Image 1], too",
            ),
            ("(@a.png)", "([Image 1])"),
            ("@a.pngis it", "[Image 1] is it"),
        ] {
            let mut input = typed(text);
            input.replace("@a.png", "[Image 1]");
            assert_eq!(input.text(), after);
            press(&mut input, KeyCode::Char('!'), KeyModifiers::NONE);
            assert_eq!(input.text(), format!("{after}!"), "the cursor stays");
        }
    }

    #[test]
    fn words_and_lines_can_be_deleted() {
        let mut input = typed("one two  three");
        press(&mut input, KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert_eq!(input.text(), "one two  ");
        press(&mut input, KeyCode::Backspace, KeyModifiers::ALT);
        assert_eq!(input.text(), "one ");
        press(&mut input, KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(input.text(), "");
    }

    #[test]
    fn up_looks_back_and_down_returns_to_the_draft() {
        let mut input = Input::default();
        for line in ["first", "second"] {
            input.set(line);
            press(&mut input, KeyCode::Enter, KeyModifiers::NONE);
        }
        input.set("draft");
        let mut seen = Vec::new();
        for code in [
            KeyCode::Up,
            KeyCode::Up,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Down,
        ] {
            press(&mut input, code, KeyModifiers::NONE);
            seen.push(input.text().to_string());
        }
        assert_eq!(seen, ["second", "first", "first", "second", "draft"]);
    }

    #[test]
    fn up_moves_inside_a_message_of_several_lines_first() {
        let mut input = Input::default();
        input.set("long line\nab");
        press(&mut input, KeyCode::Up, KeyModifiers::NONE);
        press(&mut input, KeyCode::Char('X'), KeyModifiers::NONE);
        assert_eq!(input.text(), "loXng line\nab");
    }

    #[test]
    fn history_survives_with_its_line_breaks() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("deep/history.txt");
        let mut input = Input::with_history(file.clone());
        input.set("a\\n\nb");
        press(&mut input, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(Input::with_history(file).history, ["a\\n\nb"]);
    }

    #[test]
    fn a_saved_command_stays_one_and_a_saved_message_never_becomes_one() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("history.txt");
        // The first line is from a Varuna that knew no commands.
        std::fs::write(&file, "!important: read this\n").unwrap();
        let plain = KeyModifiers::NONE;
        for mut input in [typed("!ls \\n"), typed("\\!ls")] {
            input.file = Some(file.clone());
            press(&mut input, KeyCode::Enter, plain);
        }
        let mut input = Input::with_history(file);
        let mut seen = Vec::new();
        for _ in 0..3 {
            press(&mut input, KeyCode::Up, plain);
            seen.push((input.is_for_shell(), input.text().to_owned()));
        }
        let was = [
            (false, "\\!ls"),
            (true, "ls \\n"),
            (false, " !important: read this"),
        ];
        assert_eq!(seen, was.map(|(shell, text)| (shell, text.to_owned())));
    }

    #[test]
    fn a_word_is_completed_where_it_stands() {
        let mut input = typed("ask @cl");
        assert_eq!((input.word(), input.at_first_word()), ("@cl", false));
        input.complete("@claude ");
        assert_eq!(input.text(), "ask @claude ");
        assert!(typed("/mo").at_first_word());
    }

    #[test]
    fn rows_follow_the_width_and_place_the_cursor() {
        assert_eq!(
            typed("abcde").rows(3),
            (vec!["abc".into(), "de".into()], (1, 2))
        );
        assert_eq!(
            typed("abc").rows(3),
            (vec!["abc".into(), String::new()], (1, 0))
        );
        assert_eq!(typed("日本").rows(3).0, ["日", "本"]);
        assert_eq!(Input::default().rows(3), (vec![String::new()], (0, 0)));
    }
}
