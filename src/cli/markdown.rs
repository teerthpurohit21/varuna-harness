//! Just enough Markdown for a reply to read well: headings, lists, tables, bold, italics, code, rules.
//! Everything else stays as written.

use super::line::Line;
use super::table::Table;
use super::ui::{Paint, plain};

/// Marks inside marks, before the rest is shown as it was written. Nobody nests them deeper on purpose.
const MAX_DEPTH: usize = 6;
/// In bytes. A longer line is no prose, and looking for marks in it would take too long.
const MAX_STYLED: usize = 16 << 10;
/// What a line of nothing but `---` becomes.
const RULE: &str = "────────";

/// Reads a reply line by line, because that is how it is shown.
#[derive(Debug, Default, Clone)]
pub struct Markdown {
    in_code: bool,
    /// Lines of a table. Its columns are known only when it has ended.
    table: Vec<String>,
}

impl Markdown {
    /// The next finished line. Of a table nothing comes back until the line after it.
    pub fn line(&mut self, line: &str, paint: Paint) -> Vec<Line> {
        self.read(line, paint, false)
    }

    /// What is held back, and the line that is still being written, as they will look when finished.
    /// A mark that is still open counts as closed, so that nothing jumps when its other half arrives.
    pub fn unfinished(mut self, line: &str, paint: Paint) -> Vec<Line> {
        if self.begins_table(line) {
            self.table.push(plain(line));
            return self.end_table(paint, true);
        }
        let mut out = self.end_table(paint, line.is_empty());
        if !line.is_empty() {
            out.extend(self.read(line, paint, true));
        }
        out
    }

    /// Whatever is held back.
    pub fn close(&mut self, paint: Paint) -> Vec<Line> {
        self.end_table(paint, false)
    }

    pub fn in_code(&self) -> bool {
        self.in_code
    }

    fn begins_table(&self, line: &str) -> bool {
        !self.in_code && line.trim_start().starts_with('|')
    }

    fn read(&mut self, line: &str, paint: Paint, open: bool) -> Vec<Line> {
        if self.begins_table(line) {
            self.table.push(plain(line));
            return Vec::new();
        }
        let mut out = self.end_table(paint, false);
        out.push(self.shaped(line, paint, open));
        out
    }

    fn end_table(&mut self, paint: Paint, open: bool) -> Vec<Line> {
        let lines = std::mem::take(&mut self.table);
        let margin = lines.first().map_or(0, |l| l.len() - l.trim_start().len());
        match Table::read(&lines, open, |cell| inline(cell, paint, false)) {
            Some(table) => {
                let margin = " ".repeat(margin);
                vec![Line::table(table).behind(&margin, &margin)]
            }
            None => {
                let lines = lines.iter().map(|line| self.shaped(line, paint, false));
                lines.collect::<Vec<_>>()
            }
        }
    }

    fn shaped(&mut self, line: &str, paint: Paint, open: bool) -> Line {
        let line = plain(line).replace('\t', "    ");
        if line.trim_start().starts_with("```") {
            self.in_code = !self.in_code;
            return Line::words(paint.dim(&line));
        }
        if self.in_code {
            return Line::code(paint.code(&line));
        }
        let body = line.trim_start();
        let margin = line.len() - body.len();
        let heading = body.trim_start_matches('#');
        let level = body.len() - heading.len();
        if (1..=6).contains(&level) && heading.starts_with(' ') {
            return Line::words(paint.bold(&inline(heading.trim(), paint, open)));
        }
        let is_rule = |mark: char| body.len() >= 3 && body.trim_end().chars().all(|c| c == mark);
        if ['-', '*', '_'].into_iter().any(is_rule) {
            return Line::words(paint.dim(RULE));
        }
        let bullet = body.strip_prefix("- ").or_else(|| body.strip_prefix("* "));
        let (start, body) = match bullet {
            Some(rest) => ("• ", rest),
            None => ("", body),
        };
        let digits = body.chars().take_while(char::is_ascii_digit).count();
        let numbered = digits > 0 && body[digits..].starts_with(". ");
        let hang = if numbered { digits + 2 } else { 0 };
        let shown = format!("{}{start}{}", " ".repeat(margin), inline(body, paint, open));
        Line::words(shown).hanging(margin + start.chars().count() + hang)
    }
}

/// `code`, **bold**, *italics*, and links to files, which agents write with the whole path behind the
/// short one. An unclosed mark is shown as it is, unless the line is `open` and its other half may still
/// come.
fn inline(line: &str, paint: Paint, open: bool) -> String {
    match line.len() {
        ..=MAX_STYLED => styled(line, paint, open, 0),
        _ => line.into(),
    }
}

fn styled(line: &str, paint: Paint, open: bool, depth: usize) -> String {
    if depth == MAX_DEPTH {
        return line.into();
    }
    let inside = |text| styled(text, paint, open, depth + 1);
    let mut out = String::new();
    let mut rest = line;
    while let Some(at) = rest.find(['`', '*', '_', '[']) {
        let (before, from) = rest.split_at(at);
        out += before;
        let earlier = line[..line.len() - from.len()].chars().next_back();
        let found = match from.as_bytes()[0] {
            b'[' => file_link(from).map(|(name, after)| (name.to_owned(), after)),
            b'`' => marked("`", from, open).map(|(text, after)| (paint.code(text), after)),
            _ => match marked("**", from, open) {
                Some((text, after)) => Some((paint.bold(&inside(text)), after)),
                None => emphasis(earlier, from, open)
                    .map(|(text, after)| (paint.italic(&inside(text)), after)),
            },
        };
        match found {
            Some((shown, after)) => {
                out += &shown;
                rest = after;
            }
            None => {
                // All of a row of marks at once, or its second one would be read as a first.
                let mark = from
                    .bytes()
                    .take_while(|b| *b == from.as_bytes()[0])
                    .count();
                out += &from[..mark];
                rest = &from[mark..];
            }
        }
    }
    out + rest
}

/// The name of a link that only repeats a path. An address stays on screen whole, whatever its text says.
fn file_link(from: &str) -> Option<(&str, &str)> {
    let (name, to) = from.strip_prefix('[')?.split_once("](")?;
    let (path, after) = to.split_once(')')?;
    let repeats = !name.is_empty() && path.ends_with(name);
    (repeats && (path == name || !path.contains("://"))).then_some((name, after))
}

/// The text between two of these marks, and what comes after it.
fn marked<'a>(mark: &str, from: &'a str, open: bool) -> Option<(&'a str, &'a str)> {
    let inside = from.strip_prefix(mark)?;
    // A power such as 2 ** 3 has blanks around its sign.
    if mark == "**" && inside.starts_with(char::is_whitespace) {
        return None;
    }
    match inside.split_once(mark) {
        Some((text, after)) if !text.is_empty() => Some((text, after)),
        None if open && inside.starts_with(|c: char| !c.is_whitespace()) => {
            // Half of the closing mark may be here already.
            let half = inside.strip_suffix('*').filter(|_| mark == "**");
            Some((half.unwrap_or(inside), ""))
        }
        _ => None,
    }
}

/// The same for *one* mark, which also stands in names such as `a_b` and in sums such as 2 * 3.
fn emphasis(earlier: Option<char>, from: &str, open: bool) -> Option<(&str, &str)> {
    let mark = from.chars().next()?;
    let inside = &from[mark.len_utf8()..];
    let in_word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == mark);
    let blank = |c: Option<char>| c.is_none_or(|c| c.is_whitespace() || c == mark);
    if in_word(earlier) || blank(inside.chars().next()) {
        return None;
    }
    let mut marks = inside.match_indices(mark);
    let end = marks.find(|(at, _)| {
        let after = inside[at + mark.len_utf8()..].chars().next();
        !blank(inside[..*at].chars().next_back()) && !in_word(after)
    });
    match end {
        Some((at, _)) => Some((&inside[..at], &inside[at + mark.len_utf8()..])),
        // More likely than a pattern such as *.rs, which would jump back when the line ends.
        None if open && inside.starts_with(char::is_alphanumeric) => Some((inside, "")),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(text: &str, width: usize) -> Vec<String> {
        let mut markdown = Markdown::default();
        let mut lines = Vec::new();
        for line in text.lines() {
            lines.extend(markdown.line(line, Paint::none()));
        }
        lines.extend(markdown.close(Paint::none()));
        fitted(&lines, width)
    }

    fn fitted(lines: &[Line], width: usize) -> Vec<String> {
        let shown = lines.iter().map(|line| line.printed(Paint::none(), width));
        shown
            .collect::<String>()
            .lines()
            .map(String::from)
            .collect()
    }

    #[test]
    fn marks_become_shapes() {
        assert_eq!(show("## Two **words**", 40), ["Two words"]);
        assert_eq!(
            show("**`a.rs`** is *very* _long_", 40),
            ["a.rs is very long"]
        );
        assert_eq!(show("---", 40), [RULE]);
        assert_eq!(show("- use `x` and **y**", 40), ["• use x and y"]);
        assert_eq!(show("2 * 3 ** 4 ` 5", 40), ["2 * 3 ** 4 ` 5"]);
        assert_eq!(show("#hashtag", 40), ["#hashtag"]);
    }

    #[test]
    fn names_and_sums_are_no_emphasis() {
        for text in [
            "a_b_c and __init__.py",
            "2*3*4",
            "*.rs and *.toml",
            "5 * 6 * 7",
            "2 ** 3 ** 4",
            "_ x_",
        ] {
            assert_eq!(show(text, 60), [text]);
        }
    }

    /// A model can write whatever it likes, and a crash would take the chat with it.
    #[test]
    fn a_line_of_nothing_but_open_marks_is_shown() {
        for count in [5_000, 50_000] {
            let line = "*a ".repeat(count);
            let shown = Markdown::default().unfinished(&line, Paint::none());
            assert_eq!(shown.len(), 1);
        }
    }

    #[test]
    fn code_inside_bold_text_leaves_the_rest_bold() {
        let line = &Markdown::default().line("**run `x` now**", Paint::full())[0];
        let shown = line.printed(Paint::full(), 80);
        let end = shown.find(" now").unwrap();
        assert!(shown[..end].ends_with("\x1b[1m"), "{shown:?}");
    }

    #[test]
    fn wrapped_list_items_stay_under_their_text() {
        assert_eq!(show("- one two three", 9), ["• one two", "  three"]);
        assert_eq!(show("1. one two three", 10), ["1. one two", "   three"]);
    }

    #[test]
    fn code_is_left_exactly_as_it_is() {
        let code = "```rust\n- **not** a list, and longer than the window\n```\n- yes";
        let shown = show(code, 12);
        assert_eq!(shown[1], "- **not** a list, and longer than the window");
        assert_eq!(shown[3], "• yes");
    }

    #[test]
    fn a_link_to_a_file_is_its_short_name() {
        assert_eq!(
            show("see [src/a.rs:3](/work/src/a.rs:3) [x]", 60),
            ["see src/a.rs:3 [x]"]
        );
        let web = "[the guide](https://example.com/a)";
        assert_eq!(show(web, 60), [web], "an address is never hidden");
    }

    #[test]
    fn a_reply_cannot_move_the_cursor() {
        assert_eq!(show("a\u{1b}[2Jb", 40), ["ab"]);
    }

    #[test]
    fn a_link_never_hides_where_it_goes() {
        let line = "[good.com](https://evil.com/good.com)";
        assert!(show(line, 80)[0].contains("https://evil.com"));
        assert_eq!(show("[a.rs](src/a.rs)", 80).len(), 1);
    }

    /// What stands on screen while a reply arrives letter by letter.
    fn while_written(text: &str, width: usize) -> Vec<Vec<String>> {
        let mut pictures = Vec::new();
        let (mut markdown, mut done, mut open) = (Markdown::default(), Vec::new(), String::new());
        for letter in text.chars() {
            if letter == '\n' {
                let line = std::mem::take(&mut open);
                done.extend(markdown.line(&line, Paint::none()));
            } else {
                open.push(letter);
            }
            let open = markdown.clone().unfinished(&open, Paint::none());
            pictures.push(fitted(&[done.clone(), open].concat(), width));
        }
        pictures
    }

    #[test]
    fn the_last_streamed_picture_is_the_finished_one() {
        for text in [
            "# Title\n\n1. one `x`\n2. **two**",
            "| a | b |\n|---|--:|\n| one | 2 |\n| `three` | 44 |",
            "```rust\nfn a() {}\n\n| not | a table |\n```\nend",
            "- see [src/a.rs:3](/work/src/a.rs:3)\n- 2 ** 3",
            "it is *so* good, _really_, not a_b\n***\n**`x`** ends",
        ] {
            let pictures = while_written(text, 40);
            assert_eq!(pictures.last().unwrap(), &show(text, 40), "{text}");
        }
    }

    #[test]
    fn a_table_is_lined_up_while_it_is_written() {
        let pictures = while_written("| a | b |\n|---|---|\n| long | x |\n| y |", 40);
        // Never a row of raw bars, not even before the rule under the heading has arrived.
        for picture in &pictures {
            assert!(picture.iter().all(|row| !row.contains('|')), "{picture:?}");
        }
        assert_eq!(
            pictures.last().unwrap(),
            &["a    │ b", "─────┼──", "long │ x", "y    │"]
        );
    }

    #[test]
    fn bold_text_does_not_jump_when_it_is_closed() {
        let pictures = while_written("so **very good** it", 40);
        assert!(
            pictures.iter().all(|p| !p[0].contains("**v")),
            "{pictures:?}"
        );
        assert!(
            pictures.iter().all(|p| !p[0].contains("good*")),
            "{pictures:?}"
        );
    }

    #[test]
    fn code_that_is_still_open_is_shown_as_code() {
        let pictures = while_written("```\n# not a **title**", 40);
        assert_eq!(pictures.last().unwrap()[1], "# not a **title**");
    }
}
