//! What a file loses and gets, for the question whether that may happen.

use std::fmt::Write;
use std::time::Duration;

use similar::{DiffOp, TextDiff};

/// Lines that stay, shown before and after a change.
const AROUND: usize = 3;
/// How many lines in a row may go before the middle of them is only counted.
const MAX_GONE: usize = 40;
/// Two long texts that have little in common take long to compare. What is found by then is right too,
/// only longer.
const COMPARING: Duration = Duration::from_millis(200);

/// Every line that comes, the lines that go, and what stands around them. Whatever is not shown is counted.
pub fn changes(old: &str, new: &str) -> String {
    let diff = TextDiff::configure()
        .timeout(COMPARING)
        .diff_lines(old, new);
    let (before, after) = (diff.old_slices(), diff.new_slices());
    let ops = diff.ops();
    let mut out = String::new();
    for (n, op) in ops.iter().enumerate() {
        let goes = before.get(op.old_range()).unwrap_or_default();
        if let DiffOp::Equal { .. } = op {
            let first = if n == 0 { 0 } else { AROUND };
            let last = if n + 1 == ops.len() { 0 } else { AROUND };
            shortened(&mut out, " ", goes, (first, last), "lines stay");
            continue;
        }
        let half = MAX_GONE / 2;
        shortened(&mut out, "-", goes, (half, half), "more lines go");
        let comes = after.get(op.new_range()).unwrap_or_default();
        comes.iter().for_each(|line| out += &marked("+", line));
    }
    out
}

/// All lines, or the first and the last of them and how many are between.
fn shortened(out: &mut String, sign: &str, lines: &[&str], ends: (usize, usize), what: &str) {
    let between = lines.len().saturating_sub(ends.0 + ends.1);
    // The count takes a line itself.
    if between < 2 {
        lines.iter().for_each(|line| *out += &marked(sign, line));
        return;
    }
    let (start, rest) = lines.split_at(ends.0);
    let (_, end) = rest.split_at(between);
    start.iter().for_each(|line| *out += &marked(sign, line));
    // Writing into a string cannot fail.
    let _ = writeln!(out, "  … {between} {what}");
    end.iter().for_each(|line| *out += &marked(sign, line));
}

pub fn marked(sign: &str, line: &str) -> String {
    format!("  {sign} {}\n", line.strip_suffix('\n').unwrap_or(line))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbered(lines: std::ops::Range<usize>) -> String {
        lines.map(|n| format!("line {n}\n")).collect()
    }

    #[test]
    fn what_goes_is_shown_and_not_only_what_comes() {
        assert_eq!(changes("red\n", "blue\n"), "  - red\n  + blue\n");
        assert_eq!(changes("", "blue\n"), "  + blue\n");
        assert_eq!(changes("red\n", ""), "  - red\n");
    }

    #[test]
    fn lines_that_stay_are_counted_away_from_the_change() {
        let old = numbered(0..30);
        let new = old.replace("line 15\n", "other\n");
        let shown = changes(&old, &new);
        let lines: Vec<&str> = shown.lines().collect();
        assert_eq!(lines.first(), Some(&"  … 12 lines stay"), "{shown}");
        assert_eq!(lines[1..4], ["    line 12", "    line 13", "    line 14"]);
        assert_eq!(lines[4..6], ["  - line 15", "  + other"]);
        assert_eq!(
            lines[6..],
            [
                "    line 16",
                "    line 17",
                "    line 18",
                "  … 11 lines stay"
            ]
        );
    }

    #[test]
    fn a_short_stretch_that_stays_is_shown_whole() {
        let old = numbered(0..9);
        let new = old.replace("line 0\n", "a\n").replace("line 8\n", "b\n");
        assert!(!changes(&old, &new).contains('…'));
    }

    #[test]
    fn a_long_part_that_goes_is_cut_with_a_count_and_what_comes_never_is() {
        let shown = changes(&numbered(0..500), "");
        assert!(shown.contains("  … 460 more lines go\n"), "{shown}");
        assert!(shown.starts_with("  - line 0\n") && shown.ends_with("  - line 499\n"));
        assert_eq!(shown.lines().count(), MAX_GONE + 1);
        assert_eq!(changes("", &numbered(0..500)).lines().count(), 500);
    }
}
