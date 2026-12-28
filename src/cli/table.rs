//! A Markdown table, with its columns lined up in whatever room there is.

use super::text;
use super::ui::Paint;

const BETWEEN: &str = " │ ";
const CROSS: &str = "─┼─";
/// Narrower columns hold no word, and the table is shown as plain lines instead.
const MIN_COLUMN: usize = 6;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    /// The first row is the heading. Cells carry their colours already.
    rows: Vec<Vec<String>>,
    sides: Vec<Side>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Left,
    Middle,
    Right,
}

impl Table {
    /// From lines that begin with a `|`. `None` when they are no table. While they are still being
    /// written, the row that says so may be missing.
    pub fn read(lines: &[String], open: bool, style: impl Fn(&str) -> String) -> Option<Self> {
        let (heading, rest) = lines.split_first()?;
        let sides = match rest.first() {
            Some(line) => {
                let cells = cells(line);
                let half = open && rest.len() == 1;
                let sides: Option<Vec<Side>> = cells.iter().map(|cell| side(cell, half)).collect();
                sides?
            }
            None if open => Vec::new(),
            None => return None,
        };
        let rows = [heading].into_iter().chain(rest.iter().skip(1));
        let rows = rows.map(|line| cells(line).iter().map(|cell| style(cell)).collect());
        Some(Self {
            rows: rows.collect(),
            sides,
        })
    }

    pub fn rows(&self, paint: Paint, room: usize) -> Vec<String> {
        let count = self.rows.iter().map(Vec::len).max().unwrap_or(0);
        let between = text::width(BETWEEN) * count.saturating_sub(1);
        let Some(widths) = self.widths(count, room.saturating_sub(between)) else {
            let lines = self.rows.iter().map(|cells| cells.join(BETWEEN));
            return lines.flat_map(|line| text::wrap(&line, room, 2)).collect();
        };
        let mut out = Vec::new();
        for (n, cells) in self.rows.iter().enumerate() {
            out.extend(self.row(paint, cells, &widths, n == 0));
            if n == 0 {
                let rule = widths.iter().map(|wide| "─".repeat(*wide));
                out.push(paint.dim(&rule.collect::<Vec<_>>().join(CROSS)));
            }
        }
        out
    }

    /// Every column as wide as its content, or the widest ones made narrower until all fit.
    fn widths(&self, count: usize, room: usize) -> Option<Vec<usize>> {
        let wanted: Vec<usize> = (0..count)
            .map(|at| {
                let cells = self.rows.iter().filter_map(|cells| cells.get(at));
                cells.map(|cell| text::width(cell)).max().unwrap_or(0)
            })
            .collect();
        let taken = |most: usize| wanted.iter().map(|wide| *wide.min(&most)).sum::<usize>();
        if taken(usize::MAX) <= room {
            return Some(wanted);
        }
        let most = (MIN_COLUMN..=room)
            .rev()
            .find(|most| taken(*most) <= room)?;
        Some(wanted.iter().map(|wide| *wide.min(&most)).collect())
    }

    fn row(&self, paint: Paint, cells: &[String], widths: &[usize], heading: bool) -> Vec<String> {
        let cells: Vec<Vec<String>> = widths
            .iter()
            .enumerate()
            .map(|(at, wide)| {
                let cell = cells.get(at).map_or("", String::as_str);
                let cell = if heading {
                    paint.bold(cell)
                } else {
                    cell.to_owned()
                };
                text::wrap(&cell, *wide, 0)
            })
            .collect();
        let high = cells.iter().map(Vec::len).max().unwrap_or(0);
        (0..high)
            .map(|row| {
                let parts = widths.iter().enumerate().map(|(at, wide)| {
                    let part = cells[at].get(row).map_or("", String::as_str);
                    let side = self.sides.get(at).copied().unwrap_or(Side::Left);
                    side.fill(part, *wide)
                });
                let row = parts.collect::<Vec<_>>().join(&paint.dim(BETWEEN));
                row.trim_end().to_owned()
            })
            .collect()
    }
}

impl Side {
    fn fill(self, text: &str, wide: usize) -> String {
        let missing = wide.saturating_sub(text::width(text));
        let before = match self {
            Self::Left => 0,
            Self::Middle => missing / 2,
            Self::Right => missing,
        };
        format!(
            "{}{text}{}",
            " ".repeat(before),
            " ".repeat(missing - before)
        )
    }
}

/// `:--:` and the like. `half` when more of it may still come.
fn side(cell: &str, half: bool) -> Option<Side> {
    let dashes = cell.trim_matches(':');
    let only = dashes.chars().all(|c| c == '-');
    if !only || (dashes.is_empty() && !half) {
        return None;
    }
    Some(match (cell.starts_with(':'), cell.ends_with(':')) {
        (true, true) => Side::Middle,
        (false, true) => Side::Right,
        _ => Side::Left,
    })
}

/// `| a | b \| c |` has two.
fn cells(line: &str) -> Vec<String> {
    let line = line.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    let (mut cells, mut cell) = (Vec::new(), String::new());
    let mut letters = line.chars().peekable();
    while let Some(letter) = letters.next() {
        match letter {
            '\\' if letters.next_if_eq(&'|').is_some() => cell.push('|'),
            '|' => cells.push(std::mem::take(&mut cell)),
            _ => cell.push(letter),
        }
    }
    cells.push(cell);
    // The bar that closes the line starts no cell.
    if cells.len() > 1 && cells.last().is_some_and(|cell| cell.trim().is_empty()) {
        cells.pop();
    }
    cells.iter().map(|cell| cell.trim().to_owned()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str, open: bool) -> Option<Table> {
        let lines: Vec<String> = text.lines().map(String::from).collect();
        Table::read(&lines, open, str::to_owned)
    }

    fn show(text: &str, room: usize) -> Vec<String> {
        read(text, false).unwrap().rows(Paint::none(), room)
    }

    #[test]
    fn columns_line_up_on_the_side_they_ask_for() {
        let text = "| file | lines |\n|:--|--:|\n| a.rs | 7 |\n| long.rs | 1200 | more |";
        assert_eq!(
            show(text, 60),
            [
                "file    │ lines │",
                "────────┼───────┼─────",
                "a.rs    │     7 │",
                "long.rs │  1200 │ more"
            ]
        );
    }

    #[test]
    fn a_narrow_window_breaks_inside_the_cells() {
        let text = "| a | b |\n|---|---|\n| x | one two three four |";
        assert_eq!(
            show(text, 14),
            ["a │ b", "──┼───────────", "x │ one two", "  │ three four"]
        );
        for room in 1..60 {
            for row in show(text, room) {
                assert!(text::width(&row) <= room.max(4), "{room}: {row:?}");
            }
        }
    }

    #[test]
    fn a_bar_inside_a_cell_does_not_end_it() {
        assert_eq!(cells(r"| a \| b | c |"), ["a | b", "c"]);
        assert_eq!(cells("| a | b"), ["a", "b"]);
    }

    #[test]
    fn lines_with_bars_are_a_table_only_with_a_rule() {
        assert!(read("| a |\n| b |", false).is_none());
        assert!(read("| a |", false).is_none());
        assert!(read("| a |", true).is_some(), "the rule may still come");
        assert!(read("| a |\n|-", true).is_some());
        assert!(read("| a |\n| b", true).is_none());
    }
}
