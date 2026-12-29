//! What the conversation is made of. A line knows nothing of the window, so it can be fitted to a new
//! width at any time.

use super::table::Table;
use super::text::{self, Fit, Row};
use super::ui::{Paint, plain};
use crate::protocol::Attachment;

/// Columns around the words of the user's band.
const BAND_MARGIN: usize = 4;
const BETWEEN: &str = "  ";

pub type Lines = Vec<Line>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// Before the first row: a mark, a bar or an indent.
    first: String,
    /// Before the rows after it.
    next: String,
    body: Body,
    /// The picture or PDF it is about.
    pub file: Option<Box<Attachment>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Body {
    /// Broken between words.
    Words(String),
    /// Broken only where a row is full, so that a copy of it is what was written.
    Code(String),
    Table(Table),
    /// Things that stay whole, next to each other.
    Items(Vec<String>),
    /// What the user wrote.
    Message(String),
}

impl Line {
    fn of(body: Body) -> Self {
        Self {
            first: String::new(),
            next: String::new(),
            body,
            file: None,
        }
    }

    pub fn blank() -> Self {
        Self::of(Body::Words(String::new()))
    }

    pub fn words(text: impl Into<String>) -> Self {
        Self::of(Body::Words(text.into()))
    }

    pub fn code(text: impl Into<String>) -> Self {
        Self::of(Body::Code(text.into()))
    }

    pub fn table(table: Table) -> Self {
        Self::of(Body::Table(table))
    }

    pub fn items(items: Vec<String>) -> Self {
        Self::of(Body::Items(items))
    }

    pub fn message(text: &str) -> Self {
        Self::of(Body::Message(plain(text).replace('\t', "    ")))
    }

    /// A line as Varuna says it. Its later rows begin where its first one does.
    pub fn said(text: &str) -> Self {
        let bare = plain(text);
        let indent = bare.len() - bare.trim_start().len();
        Self::words(text).hanging(indent)
    }

    /// Later rows begin so many columns in.
    pub fn hanging(self, columns: usize) -> Self {
        self.behind("", &" ".repeat(columns))
    }

    /// Put something before the first row and before the others.
    pub fn behind(mut self, first: &str, next: &str) -> Self {
        self.first = format!("{first}{}", self.first);
        self.next = format!("{next}{}", self.next);
        self
    }

    pub fn of_file(mut self, file: &Attachment) -> Self {
        self.file = Some(Box::new(file.clone()));
        self
    }

    pub fn is_blank(&self) -> bool {
        matches!(&self.body, Body::Words(text) if text.is_empty()) && self.first.is_empty()
    }

    /// Whether there is air under it already.
    pub fn ends_open(&self) -> bool {
        self.is_blank() || matches!(self.body, Body::Message(_))
    }

    pub fn rows(&self, paint: Paint, fit: Fit) -> Vec<Row> {
        // The bar beside a line of code goes on in every row.
        self.fitted(paint, fit, None)
    }

    fn fitted(&self, paint: Paint, fit: Fit, code_edge: Option<usize>) -> Vec<Row> {
        let (first, next) = (&self.first, &self.next);
        let whole = |rows: Vec<String>| {
            let rows = rows.into_iter().enumerate().map(|(n, row)| {
                let before = if n == 0 { first } else { next };
                Row {
                    text: format!("{before}{row}"),
                    lead: text::width(before),
                    ..Row::default()
                }
            });
            rows.collect()
        };
        let room = fit.room.saturating_sub(text::width(next));
        match &self.body {
            Body::Words(text) => text::flow(first, next, text, fit),
            Body::Code(text) => {
                let edge = code_edge;
                text::chop(first, next, text, Fit { edge, ..fit })
            }
            Body::Table(table) => whole(table.rows(paint, room)),
            Body::Items(items) => whole(side_by_side(items, room)),
            Body::Message(text) => band(text, paint, fit.room),
        }
    }

    /// For a terminal that shows it once and keeps it: as rows of this width, with a line end each. A
    /// long word or line of code is left to the terminal, which can then copy it in one piece.
    pub fn printed(&self, paint: Paint, columns: usize) -> String {
        let fit = Fit {
            room: columns,
            edge: Some(columns),
        };
        let mut out = String::new();
        for row in self.fitted(paint, fit, fit.edge) {
            out += &row.text;
            if row.joint != text::Joint::Edge {
                out.push('\n');
            }
        }
        out
    }
}

fn side_by_side(items: &[String], room: usize) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    for item in items {
        let wide = text::width(item) + BETWEEN.len();
        match rows.last_mut() {
            Some(row) if text::width(row) + wide <= room => *row += &format!("{BETWEEN}{item}"),
            _ => rows.push(item.clone()),
        }
    }
    rows
}

fn band(message: &str, paint: Paint, room: usize) -> Vec<Row> {
    const MARK: &str = "❯ ";
    let inner = Fit {
        room: room.saturating_sub(BAND_MARGIN).max(1),
        edge: None,
    };
    let words = message.lines().flat_map(|line| {
        let line = line.trim_end();
        text::flow("", "", line, inner)
    });
    let mut words: Vec<Row> = words.collect();
    let lead = text::width(MARK);
    for (n, row) in words.iter_mut().enumerate() {
        let before = if n == 0 { MARK } else { "  " };
        *row = Row {
            text: format!("{before}{}", row.text),
            lead,
            joint: row.joint,
        };
    }
    let texts: Vec<String> = words.iter().map(|row| row.text.clone()).collect();
    let band = paint.band(&texts, room);
    let above = band.len() - words.len();
    // Half a row of air above and below, or an empty row below where there are no colours.
    let above = if above > 1 { 1 } else { 0 };
    let rows = band.into_iter().enumerate().map(|(n, text)| {
        let word = n.checked_sub(above).and_then(|n| words.get(n));
        Row {
            text,
            lead: word.map_or(room, |word| word.lead),
            joint: word.map_or_else(Default::default, |word| word.joint),
        }
    });
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::text::Joint;

    fn texts(line: &Line, room: usize) -> Vec<String> {
        let fit = Fit { room, edge: None };
        let rows = line.rows(Paint::none(), fit);
        rows.into_iter().map(|row| row.text).collect()
    }

    #[test]
    fn a_line_is_fitted_to_any_width_and_back() {
        let line = Line::said("  one two three");
        assert_eq!(texts(&line, 10), ["  one two", "  three"]);
        assert_eq!(texts(&line, 40), ["  one two three"]);
        let framed = Line::words("one two three").behind("╭ ", "│ ");
        assert_eq!(texts(&framed, 9), ["╭ one two", "│ three"]);
    }

    #[test]
    fn a_long_address_is_printed_in_one_piece() {
        let address = format!("https://example.com/{}", "a".repeat(90));
        let line = Line::words(format!("Open {address}")).behind("  ", "    ");
        assert_eq!(
            line.printed(Paint::none(), 60),
            format!("  Open {address}\n")
        );
    }

    #[test]
    fn code_keeps_its_blanks_when_it_is_broken() {
        let line = Line::code("a  =  b").behind("  ", "  ");
        assert_eq!(texts(&line, 6), ["  a  =", "    b"]);
    }

    #[test]
    fn things_side_by_side_stay_whole() {
        let items = ["✓ syntax", "? lint not checked"].map(String::from);
        let line = Line::items(items.into()).behind("  ", "  ");
        assert_eq!(texts(&line, 24), ["  ✓ syntax", "  ? lint not checked"]);
        assert_eq!(texts(&line, 40), ["  ✓ syntax  ? lint not checked"]);
    }

    /// A terminal pads its rows, and text copied from one carries that along.
    #[test]
    fn blanks_at_the_end_of_a_pasted_line_make_no_empty_row() {
        let pasted = format!("{:<110}\n  behind making this", "explain the project");
        let line = Line::message(&pasted);
        assert_eq!(
            texts(&line, 99),
            ["❯ explain the project", "    behind making this", ""]
        );
    }

    #[test]
    fn a_message_goes_on_where_it_was_broken() {
        let rows = Line::message("one two three").rows(
            Paint::none(),
            Fit {
                room: 11,
                edge: None,
            },
        );
        let joints: Vec<Joint> = rows.iter().map(|row| row.joint).collect();
        assert_eq!(joints, [Joint::Blank, Joint::End, Joint::End]);
        assert_eq!(rows[0].text, "❯ one two");
    }
}
