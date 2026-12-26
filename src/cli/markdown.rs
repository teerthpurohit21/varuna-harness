//! Just enough Markdown for a reply to read well: headings, lists, bold, code. Everything else stays as written.

use super::text;
use super::ui::{Paint, plain};

/// Reads a reply line by line, because that is how it is shown.
#[derive(Default)]
pub struct Markdown {
    in_code: bool,
}

impl Markdown {
    /// One finished line of the reply, as lines for the screen.
    pub fn line(&mut self, line: &str, paint: Paint, width: usize) -> Vec<String> {
        let line = plain(line).replace('\t', "    ");
        if line.trim_start().starts_with("```") {
            self.in_code = !self.in_code;
            return vec![paint.dim(&line)];
        }
        if self.in_code {
            // Left whole, so copied code has no line breaks that were never there.
            return vec![paint.code(&line)];
        }
        let body = line.trim_start();
        let margin = line.len() - body.len();
        let heading = body.trim_start_matches('#');
        let level = body.len() - heading.len();
        if (1..=6).contains(&level) && heading.starts_with(' ') {
            return text::wrap(&paint.bold(heading.trim()), width, 0);
        }
        let bullet = body.strip_prefix("- ").or_else(|| body.strip_prefix("* "));
        let (start, body) = match bullet {
            Some(rest) => ("• ", rest),
            None => ("", body),
        };
        let digits = body.chars().take_while(char::is_ascii_digit).count();
        let numbered = digits > 0 && body[digits..].starts_with(". ");
        let hang = if numbered { digits + 2 } else { 0 };
        let shown = format!("{}{start}{}", " ".repeat(margin), inline(body, paint));
        text::wrap(&shown, width, margin + start.chars().count() + hang)
    }
}

/// `code`, **bold**, and links to files, which agents write with the whole path behind the short one.
/// An unclosed mark is shown as it is.
fn inline(line: &str, paint: Paint) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(at) = rest.find(['`', '*', '[']) {
        let (before, from) = rest.split_at(at);
        out += before;
        if let Some(from) = from.strip_prefix('[') {
            let link = from.split_once("](");
            let link = link.and_then(|(name, to)| Some((name, to.split_once(')')?)));
            match link {
                // An address stays on screen whole, whatever its text says.
                Some((name, (path, after)))
                    if !name.is_empty()
                        && path.ends_with(name)
                        && (path == name || !path.contains("://")) =>
                {
                    out += name;
                    rest = after;
                }
                _ => {
                    out.push('[');
                    rest = from;
                }
            }
            continue;
        }
        let mark = if from.starts_with('`') {
            "`"
        } else if from.starts_with("**") {
            "**"
        } else {
            out.push('*');
            rest = &from[1..];
            continue;
        };
        let inside = &from[mark.len()..];
        match inside.find(mark) {
            Some(end) if end > 0 => {
                let text = &inside[..end];
                out += &if mark == "`" {
                    paint.code(text)
                } else {
                    paint.bold(text)
                };
                rest = &inside[end + mark.len()..];
            }
            _ => {
                out += mark;
                rest = inside;
            }
        }
    }
    out + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(text: &str, width: usize) -> Vec<String> {
        let mut markdown = Markdown::default();
        let lines = text.lines();
        lines
            .flat_map(|line| markdown.line(line, Paint::none(), width))
            .collect()
    }

    #[test]
    fn marks_become_shapes() {
        assert_eq!(show("## Two **words**", 40), ["Two **words**"]);
        assert_eq!(show("- use `x` and **y**", 40), ["• use x and y"]);
        assert_eq!(show("2 * 3 ** 4 ` 5", 40), ["2 * 3 ** 4 ` 5"]);
        assert_eq!(show("#hashtag", 40), ["#hashtag"]);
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
}
