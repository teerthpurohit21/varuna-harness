//! Varuna, god of the waters, with his noose of light. Two pixels to a character.

use std::fmt::Write;

const PICTURE: &str = include_str!("logo.txt");
/// The middle of the noose, in pixels.
const CENTRE: (f32, f32) = (17.5, 13.5);

const NAME: [&str; 6] = [
    "#...# .###. ####. #...# #...# .###.",
    "#...# #...# #...# #...# ##..# #...#",
    "#...# ##### ####. #...# #.#.# #####",
    ".#.#. #...# #..#. #...# #..## #...#",
    "..#.. #...# #...# .###. #...# #...#",
    "",
];
/// Foam at the top, deep water below.
const WATER: [Rgb; 6] = [
    (228, 243, 255),
    (176, 224, 255),
    (92, 170, 252),
    (60, 140, 232),
    (46, 124, 222),
    (46, 124, 222),
];

type Rgb = (u8, u8, u8);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Colours {
    True,
    Indexed,
    /// Sixteen colours or fewer: a picture would only be noise.
    Few,
}

impl Colours {
    pub fn detect() -> Self {
        let read = |name| std::env::var(name).unwrap_or_default();
        Self::of(&read("COLORTERM"), &read("TERM"))
    }

    fn of(colorterm: &str, term: &str) -> Self {
        if matches!(colorterm, "truecolor" | "24bit") {
            Self::True
        } else if term.contains("256color") {
            Self::Indexed
        } else {
            Self::Few
        }
    }

    fn code(self, (r, g, b): Rgb) -> String {
        if self == Self::True {
            return format!("2;{r};{g};{b}");
        }
        let step = |v: u8| (u16::from(v) * 5 + 127) / 255;
        format!("5;{}", 16 + 36 * step(r) + 6 * step(g) + step(b))
    }
}

/// `lit` from 0 to 1: how far the light has run round the noose. The eyes open at the end.
pub fn picture(colours: Colours, lit: f32) -> Vec<String> {
    let rows: Vec<Vec<Option<Rgb>>> = PICTURE
        .lines()
        .enumerate()
        .map(|(y, line)| {
            line.chars()
                .enumerate()
                .map(|(x, c)| colour(c, x as f32, y as f32, lit))
                .collect()
        })
        .collect();
    halves(colours, &rows)
}

pub fn name(colours: Colours) -> Vec<String> {
    let rows: Vec<Vec<Option<Rgb>>> = NAME
        .iter()
        .zip(WATER)
        .map(|(line, water)| line.chars().map(|c| (c == '#').then_some(water)).collect())
        .collect();
    halves(colours, &rows)
}

fn colour(pixel: char, x: f32, y: f32, lit: f32) -> Option<Rgb> {
    let turn = (x - CENTRE.0).atan2(CENTRE.1 - y) / std::f32::consts::TAU;
    let dark = turn.rem_euclid(1.0) >= lit;
    Some(match pixel {
        'k' => (18, 22, 52),
        'h' => (40, 56, 116),
        'm' => (12, 16, 42),
        'o' => (134, 78, 36),
        'O' => (204, 138, 66),
        'Y' => (250, 206, 132),
        'c' => (130, 244, 255),
        'b' => (92, 170, 252),
        'B' => (46, 124, 222),
        'd' => (28, 86, 172),
        'D' => (18, 56, 122),
        'v' => (60, 140, 232),
        'u' => (24, 82, 170),
        's' => (228, 243, 255),
        'r' if dark => (40, 44, 60),
        'r' => (255, 234, 190),
        'w' | 'g' if lit < 1.0 => (18, 56, 122),
        'w' => (255, 255, 255),
        'g' => (176, 224, 255),
        _ => return None,
    })
}

fn halves(colours: Colours, rows: &[Vec<Option<Rgb>>]) -> Vec<String> {
    rows.chunks(2)
        .map(|pair| {
            let width = pair[0].len().max(pair[1].len());
            let at = |row: usize, x: usize| pair[row].get(x).copied().flatten();
            let mut line = String::new();
            for x in 0..width {
                // Writing to a String cannot fail.
                let _ = match (at(0, x), at(1, x)) {
                    (None, None) => write!(line, "\x1b[0m "),
                    (Some(top), None) => write!(line, "\x1b[0;38;{}m▀", colours.code(top)),
                    (None, Some(low)) => write!(line, "\x1b[0;38;{}m▄", colours.code(low)),
                    (Some(top), Some(low)) => write!(
                        line,
                        "\x1b[0;38;{};48;{}m▀",
                        colours.code(top),
                        colours.code(low)
                    ),
                };
            }
            line + "\x1b[0m"
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_line_of_the_picture_has_the_same_width() {
        assert!(PICTURE.lines().all(|line| line.len() == 36));
        assert_eq!(PICTURE.lines().count(), 32);
    }

    #[test]
    fn the_noose_lights_up_and_then_the_eyes_open() {
        let white = "255;255;255";
        assert!(!picture(Colours::True, 0.99).concat().contains(white));
        assert!(picture(Colours::True, 1.0).concat().contains(white));
        assert!(!picture(Colours::True, 0.0).concat().contains("255;234;190"));
    }

    #[test]
    fn colours_follow_what_the_terminal_says() {
        assert_eq!(Colours::of("truecolor", "xterm"), Colours::True);
        assert_eq!(Colours::of("", "screen-256color"), Colours::Indexed);
        assert_eq!(Colours::of("", "linux"), Colours::Few);
        assert_eq!(Colours::Indexed.code((255, 255, 255)), "5;231");
    }
}
