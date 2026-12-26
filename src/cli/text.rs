//! Widths and line breaks for text that may carry our own colour codes.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const RESET: &str = "\x1b[0m";

enum Piece<'a> {
    Code(&'a str),
    Glyph(&'a str, usize),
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
            let glyphs = rest[..end].graphemes(true);
            found.extend(glyphs.map(|g| Piece::Glyph(g, g.width())));
            rest = &rest[end..];
        }
    }
    found
}

/// Columns the text takes on screen.
pub fn width(text: &str) -> usize {
    let wide = pieces(text).into_iter().map(|piece| match piece {
        Piece::Glyph(_, wide) => wide,
        Piece::Code(_) => 0,
    });
    wide.sum()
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

/// Break at spaces, or inside a word that is longer than a line. Later lines start `indent` columns in,
/// and colours carry on across a break.
pub fn wrap(text: &str, max: usize, indent: usize) -> Vec<String> {
    let max = max.max(indent + 2);
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut used = 0;
    let mut codes = String::new();
    // Where the line could break: position in `line`, width up to there, colours at that point.
    let mut space: Option<(usize, usize, String)> = None;
    for piece in pieces(text) {
        let (glyph, wide) = match piece {
            Piece::Code(code) => {
                line += code;
                if code == RESET {
                    codes.clear();
                } else {
                    codes += code;
                }
                continue;
            }
            Piece::Glyph(glyph, wide) => (glyph, wide),
        };
        if used + wide > max {
            let (at, width, colours) = match space.take() {
                _ if glyph == " " => (line.len(), used, codes.clone()),
                Some(space) => space,
                None => (line.len(), used, codes.clone()),
            };
            let rest = line.split_off(at);
            let end = if colours.is_empty() { "" } else { RESET };
            lines.push(format!("{}{end}", line.trim_end_matches(' ')));
            line = " ".repeat(indent) + &colours + &rest;
            used = indent + used - width;
            if glyph == " " {
                continue;
            }
        }
        line += glyph;
        used += wide;
        if glyph == " " && used > indent {
            space = Some((line.len(), used, codes.clone()));
        }
    }
    lines.push(line);
    lines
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
}
