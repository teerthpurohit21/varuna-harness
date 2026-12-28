//! Widths and line breaks for text that may carry our own colour codes.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const RESET: &str = "\x1b[0m";
/// The widest that one character of any script is. Text can chain letters without end into what counts
/// as one character, and that is broken like a word that is too long.
pub const WIDEST: usize = 4;

enum Piece<'a> {
    Code(&'a str),
    Glyph(&'a str, usize),
}

impl Piece<'_> {
    fn width(&self) -> usize {
        match self {
            Self::Glyph(_, wide) => *wide,
            Self::Code(_) => 0,
        }
    }
}

/// Text from outside has lost its escapes in `ui::plain`, so every one here is a colour code ending in `m`.
fn pieces(text: &str) -> Vec<Piece<'_>> {
    let mut found = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        if rest.starts_with('\x1b') {
            let end = rest.find('m').map_or(rest.len(), |at| at + 1);
            found.push(Piece::Code(&rest[..end]));
            rest = &rest[end..];
        } else {
            let end = rest.find('\x1b').unwrap_or(rest.len());
            for glyph in rest[..end].graphemes(true) {
                let wide = widest(glyph);
                if wide <= WIDEST {
                    found.push(Piece::Glyph(glyph, wide));
                } else {
                    let letters = glyph.char_indices();
                    found.extend(letters.map(|(at, c)| {
                        let letter = &glyph[at..at + c.len_utf8()];
                        Piece::Glyph(letter, letter.width())
                    }));
                }
            }
            rest = &rest[end..];
        }
    }
    found
}

/// Terminals do not agree on letters that join into one: some draw them next to each other. Whoever
/// counts too little loses the end of a row, so the widest way counts. Signs such as a thumb with the
/// colour of a hand are the exception: what does not fit is only drawn over, see `anchored`.
fn widest(glyph: &str) -> usize {
    let joins = |c| matches!(c, '\u{200d}' | '\u{1f3fb}'..='\u{1f3ff}');
    let sign = !glyph.starts_with(char::is_alphabetic) && glyph.contains(joins);
    let together = glyph.width();
    if sign {
        return together;
    }
    let apart: usize = glyph.chars().filter_map(UnicodeWidthChar::width).sum();
    together.max(apart)
}

/// The text for this row of the window, counted from 0. After each character that a terminal may draw
/// wider or narrower than we count it, the cursor goes to where we count it to be. So nothing after it
/// is moved, or pushed over the edge and lost.
pub fn anchored(text: &str, row: usize) -> String {
    const RULE: &str = "─";
    let mut out = String::new();
    let mut at = 0;
    // The last character, if it was such a one.
    let mut unsure = "";
    for piece in pieces(text) {
        match piece {
            Piece::Code(code) => out += code,
            Piece::Glyph(glyph, wide) => {
                if !(unsure.is_empty() || unsure == RULE && glyph == RULE) {
                    out += &format!("\x1b[{};{}H", row + 1, at + 1);
                }
                unsure = if glyph.is_ascii() { "" } else { glyph };
                if !unsure.is_empty() && wide > 1 {
                    // Of whatever stood here before, nothing may show beside it.
                    out += &format!("\x1b[{wide}X");
                }
                out += glyph;
                at += wide;
            }
        }
    }
    out
}

/// Whether the text fills a row of this width, and every terminal agrees on where its end is.
pub fn fills(text: &str, columns: usize) -> bool {
    let pieces = pieces(text);
    let last = pieces.iter().rev().find_map(|piece| match piece {
        Piece::Glyph(glyph, _) => Some(glyph.is_ascii()),
        Piece::Code(_) => None,
    });
    last == Some(true) && pieces.iter().map(Piece::width).sum::<usize>() == columns
}

/// Columns the text takes on screen, at the most.
pub fn width(text: &str) -> usize {
    pieces(text).iter().map(Piece::width).sum()
}

/// The text, or as much of it as fits, ending in an ellipsis.
pub fn cut(text: &str, max: usize) -> String {
    if width(text) <= max {
        return text.into();
    }
    let mut out = String::new();
    let mut used = 0;
    let mut coloured = false;
    for piece in pieces(text) {
        match piece {
            Piece::Code(code) => {
                out += code;
                coloured = true;
            }
            Piece::Glyph(_, wide) if used + wide + 1 > max => break,
            Piece::Glyph(glyph, wide) => {
                out += glyph;
                used += wide;
            }
        }
    }
    if max > 0 {
        out.push('…');
    }
    if coloured {
        out += RESET;
    }
    out
}

/// The text padded with spaces to a width, or cut to it.
pub fn pad(text: &str, to: usize) -> String {
    let text = cut(text, to);
    let missing = to - width(&text);
    text + &" ".repeat(missing)
}

/// How a row goes on in the next one, so that copied text can be put together again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Joint {
    /// It does not: the line ends here.
    #[default]
    End,
    /// Broken at a blank.
    Blank,
    /// Broken inside a word.
    Word,
    /// Filled to the edge of the window, so the terminal itself goes on in the next row. It then still
    /// knows a long address as one.
    Edge,
}

/// One row of the terminal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Row {
    pub text: String,
    /// Columns before the words: a mark, a bar or an indent. They are not copied.
    pub lead: usize,
    pub joint: Joint,
}

impl Row {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }
}

/// Where lines are broken.
#[derive(Debug, Clone, Copy)]
pub struct Fit {
    pub room: usize,
    /// The width of the window. Without it, as inside a frame, a word that is too long is broken like any
    /// other text.
    pub edge: Option<usize>,
}

/// Break at blanks. `first` and `next` stand before the first row and the later ones, and colours carry on
/// across a break.
pub fn flow(first: &str, next: &str, text: &str, fit: Fit) -> Vec<Row> {
    let mut flow = Flow::new(first, next, fit);
    let mut word = Vec::new();
    for piece in pieces(text) {
        if matches!(piece, Piece::Glyph(" ", _)) {
            flow.word(&std::mem::take(&mut word));
            flow.blank();
        } else {
            word.push(piece);
        }
    }
    flow.word(&word);
    flow.end()
}

/// Break only where a row is full, so nothing is lost or added between the parts.
pub fn chop(first: &str, next: &str, text: &str, fit: Fit) -> Vec<Row> {
    let mut flow = Flow::new(first, next, fit);
    flow.spill(&pieces(text));
    flow.end()
}

struct Flow<'a> {
    next: &'a str,
    fit: Fit,
    rows: Vec<Row>,
    row: Row,
    used: usize,
    /// The row has a word, so it can end before the next one.
    begun: bool,
    /// Colours that are on now.
    codes: String,
}

impl<'a> Flow<'a> {
    fn new(first: &str, next: &'a str, fit: Fit) -> Self {
        let lead = width(first);
        let row = Row {
            text: first.into(),
            lead,
            joint: Joint::End,
        };
        Self {
            next,
            fit,
            rows: Vec::new(),
            row,
            used: lead,
            begun: false,
            codes: String::new(),
        }
    }

    fn blank(&mut self) {
        if self.used < self.fit.room {
            self.row.text.push(' ');
            self.used += 1;
        } else {
            self.turn(Joint::Blank);
        }
    }

    fn word(&mut self, word: &[Piece<'_>]) {
        let wide: usize = word.iter().map(Piece::width).sum();
        if self.used + wide > self.fit.room {
            let fits_alone = width(self.next) + wide <= self.fit.room;
            if self.begun && (fits_alone || self.fit.edge.is_none()) {
                self.turn(Joint::Blank);
            }
            if self.used + wide > self.fit.room {
                return self.spill(word);
            }
        }
        for piece in word {
            self.put(piece);
        }
        self.begun |= wide > 0;
    }

    /// Fill row after row.
    fn spill(&mut self, word: &[Piece<'_>]) {
        let wide: usize = word.iter().map(Piece::width).sum();
        let (room, joint) = match self.fit.edge {
            Some(edge) if self.used + wide > self.fit.room => (edge, Joint::Edge),
            _ => (self.fit.room, Joint::Word),
        };
        for piece in word {
            if self.used > self.row.lead && self.used + piece.width() > room {
                self.turn(joint);
            }
            self.put(piece);
        }
        self.begun = true;
    }

    fn put(&mut self, piece: &Piece<'_>) {
        match piece {
            Piece::Code(code) => {
                self.row.text += code;
                if *code == RESET {
                    self.codes.clear();
                } else {
                    self.codes += code;
                }
            }
            Piece::Glyph(glyph, wide) => {
                self.row.text += glyph;
                self.used += wide;
            }
        }
    }

    /// End this row and begin the next.
    fn turn(&mut self, joint: Joint) {
        // Whatever stood before the first row would tear apart what the terminal keeps together.
        let next = if joint == Joint::Edge { "" } else { self.next };
        let lead = width(next);
        let mut row = std::mem::replace(
            &mut self.row,
            Row {
                text: format!("{next}{}", self.codes),
                lead,
                joint: Joint::End,
            },
        );
        if joint == Joint::Blank {
            row.text.truncate(row.text.trim_end_matches(' ').len());
        }
        if !self.codes.is_empty() {
            row.text += RESET;
        }
        row.joint = joint;
        self.rows.push(row);
        self.used = lead;
        self.begun = false;
    }

    fn end(mut self) -> Vec<Row> {
        self.rows.push(self.row);
        self.rows
    }
}

/// Break at spaces, or inside a word that is longer than a line. Later lines start `indent` columns in,
/// and colours carry on across a break.
pub fn wrap(text: &str, max: usize, indent: usize) -> Vec<String> {
    let fit = Fit {
        room: max.max(indent + 2),
        edge: None,
    };
    let rows = flow("", &" ".repeat(indent), text, fit);
    rows.into_iter().map(|row| row.text).collect()
}

/// The part of the text between two columns, without its colours. A character that is only half inside
/// counts as inside.
pub fn slice(text: &str, from: usize, to: usize) -> String {
    let mut out = String::new();
    let mut at = 0;
    for piece in pieces(text) {
        if let Piece::Glyph(glyph, wide) = piece {
            if at < to && at + wide > from {
                out += glyph;
            }
            at += wide;
        }
    }
    out
}

/// The text with the part between two columns shown the other way round, as a selection.
pub fn inverted(text: &str, from: usize, to: usize) -> String {
    const ON: &str = "\x1b[7m";
    const OFF: &str = "\x1b[27m";
    let mut out = String::new();
    let mut at = 0;
    let mut inside = false;
    for piece in pieces(text) {
        match piece {
            Piece::Code(code) => {
                out += code;
                // A reset takes the selection away too.
                if inside && code == RESET {
                    out += ON;
                }
            }
            Piece::Glyph(glyph, wide) => {
                let selected = at < to && at + wide > from;
                if selected != inside {
                    out += if selected { ON } else { OFF };
                    inside = selected;
                }
                out += glyph;
                at += wide;
            }
        }
    }
    if inside {
        out += OFF;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_counts_columns_and_not_colour_codes() {
        let widths = ["abc", "\x1b[1mabc\x1b[0m", "日本", "नमस्ते", "👩‍💻"].map(width);
        assert_eq!(widths[..3], [3, 3, 4]);
        assert_eq!(widths[4], 2);
        assert!(widths[3] < "नमस्ते".chars().count());
    }

    #[test]
    fn a_character_counts_as_wide_as_any_terminal_draws_it() {
        // Two letters below each other, which many terminals put next to each other.
        assert_eq!(width("ក្ក"), 2);
        assert_eq!(width("👍 🏽"), 5);
        // One sign in some terminals, two in others, and never more than its room.
        assert_eq!(width("👍🏽"), 2);
        assert_eq!(width("❤\u{fe0f}"), 2);
    }

    #[test]
    fn one_endless_character_is_broken_like_other_text() {
        let fit = Fit {
            room: 10,
            edge: None,
        };
        for one in ["ក្", "क्", "\u{1100}"] {
            let text = one.repeat(50);
            let rows = chop("", "", &text, fit);
            assert!(rows.iter().all(|row| width(&row.text) <= 10), "{rows:?}");
            let whole: String = rows.iter().map(|row| row.text.as_str()).collect();
            assert_eq!(whole, text);
        }
    }

    #[test]
    fn after_an_unsure_character_the_cursor_goes_to_where_we_count() {
        assert_eq!(anchored("plain", 0), "plain");
        assert_eq!(anchored("é|", 0), "é\u{1b}[1;2H|");
        assert_eq!(anchored("日|", 2), "\u{1b}[2X日\u{1b}[3;3H|");
        // One jump is enough for a whole line of a frame.
        assert_eq!(anchored("╭───╮", 0), "╭\u{1b}[1;2H───\u{1b}[1;5H╮");
    }

    #[test]
    fn cut_keeps_whole_characters_and_closes_the_colour() {
        assert_eq!(cut("日本語", 5), "日本…");
        assert_eq!(cut("\x1b[1mabcdef\x1b[0m", 4), "\x1b[1mabc…\x1b[0m");
        assert_eq!(cut("abc", 3), "abc");
    }

    #[test]
    fn wrap_breaks_at_spaces_and_inside_words_that_are_too_long() {
        assert_eq!(wrap("one two three", 8, 0), ["one two", "three"]);
        assert_eq!(wrap("abcdefghij", 4, 0), ["abcd", "efgh", "ij"]);
        assert_eq!(wrap("- one two three", 9, 2), ["- one two", "  three"]);
        assert_eq!(wrap("", 9, 0), [""]);
    }

    #[test]
    fn wrap_carries_a_colour_over_the_break() {
        assert_eq!(
            wrap("\x1b[1mone two\x1b[0m", 4, 0),
            ["\x1b[1mone\x1b[0m", "\x1b[1mtwo\x1b[0m"]
        );
    }

    #[test]
    fn no_wrapped_line_is_too_wide() {
        let text = "word 日本語のとても長い単語 \x1b[31mred नमस्ते दुनिया\x1b[0m end";
        for max in 6..30 {
            assert!(wrap(text, max, 2).iter().all(|line| width(line) <= max));
        }
    }

    fn rows(text: &str, room: usize) -> Vec<(String, Joint)> {
        let fit = Fit {
            room,
            edge: Some(room + 1),
        };
        let rows = flow("* ", "  ", text, fit);
        rows.into_iter().map(|row| (row.text, row.joint)).collect()
    }

    #[test]
    fn a_row_says_how_it_goes_on() {
        let row = |text: &str, joint| (text.to_string(), joint);
        assert_eq!(
            rows("one two three", 9),
            [row("* one two", Joint::Blank), row("  three", Joint::End)]
        );
        assert_eq!(rows("", 9), [row("* ", Joint::End)]);
        // From where it stands to the edge, and then from edge to edge.
        assert_eq!(
            rows("at http://a.b/cdefghij ok", 9),
            [
                row("* at http:", Joint::Edge),
                row("//a.b/cdef", Joint::Edge),
                row("ghij ok", Joint::End)
            ]
        );
    }

    #[test]
    fn chopped_text_keeps_every_blank() {
        let fit = Fit {
            room: 6,
            edge: None,
        };
        let rows = chop("| ", "| ", "  a  b  c ", fit);
        let texts: Vec<&str> = rows.iter().map(|row| row.text.as_str()).collect();
        assert_eq!(texts, ["|   a ", "|  b  ", "| c "]);
        let whole: String = rows.iter().map(|r| slice(&r.text, r.lead, 99)).collect();
        assert_eq!(whole, "  a  b  c ");
    }

    #[test]
    fn a_part_of_a_row_is_marked_through_its_colours() {
        let text = "\x1b[1mab日\x1b[0mcd";
        assert_eq!(slice(text, 1, 3), "b日");
        assert_eq!(
            inverted(text, 1, 5),
            "\x1b[1ma\x1b[7mb日\x1b[0m\x1b[7mc\x1b[27md"
        );
        assert_eq!(inverted("ab", 1, 9), "a\x1b[7mb\x1b[27m");
    }
}
