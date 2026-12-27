//! Varuna, god of the waters, as a small friend with a crown. Two pixels to a character.

use std::fmt::Write;
use std::time::Duration;

use super::text;

const FACE: [&str; 14] = [
    "....Y..YY..Y....",
    "....YYYccYYY....",
    "..kkOOOOOOOOkk..",
    ".kKbbbbbbbbbbKk.",
    ".kbbbbbbbbbbbbk.",
    ".kbewbbbbbbewbk.",
    ".kbeebbbbbbeebk.",
    ".kbeebmbbmbeebk.",
    ".kppbbbmmbbbppk.",
    "kKKbbbbbbbbbbKKk",
    "kk.ssvBBBBvss.kk",
    ".svvvvsvvsvvvvs.",
    "svvuuvvvvvvuuvvs",
    ".uuvvuuuuuuvvuu.",
];
/// The first row that is water, which stays in place while the face comes up.
const SHORE: usize = 10;

/// This row of the eyes stays when they are closed.
const LID: usize = 7;

/// Beside what is going on while someone works.
const SMALL: [&str; 6] = [
    "..Y.YY.Y..",
    "..YYccYY..",
    ".kbbbbbbk.",
    ".kebbbbek.",
    ".kpbmmbpk.",
    "svvsvvsvvs",
];
pub const SMALL_WIDTH: usize = 10;

const NAME: [&str; 4] = [
    "#...#..###..#.##..#...#.####...###.",
    "#...#.#..##.##....#...#.#...#.#..##",
    ".#.#..#..##.#.....#..##.#...#.#..##",
    "..#....##.#.#......##.#.#...#..##.#",
];
/// Foam at the top, deep water below.
const WATER: [Rgb; 4] = [
    (232, 246, 255),
    (160, 214, 255),
    (104, 180, 255),
    (70, 150, 240),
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
        if std::env::var_os("NO_COLOR").is_some() {
            return Self::Few;
        }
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

/// Up out of the water, and one blink.
const INTRO: Duration = Duration::from_millis(900);
const RISEN: f32 = 0.6;
const BLINK: std::ops::Range<f32> = 0.8..0.95;
const GAP: usize = 3;
const MARGIN: &str = "  ";

/// One picture of the opening, or `None` when it has finished moving.
pub fn moving(time: Duration, size: (usize, usize), facts: &[String]) -> Option<Vec<String>> {
    let still = time >= INTRO || Colours::detect() == Colours::Few || !fits(size);
    (!still).then(|| {
        let passed = time.as_secs_f32() / INTRO.as_secs_f32();
        opening(Colours::detect(), size, facts, passed)
    })
}

/// The face with the name and a few facts beside it, or without it in a small window.
pub fn opening(
    colours: Colours,
    size: (usize, usize),
    facts: &[String],
    passed: f32,
) -> Vec<String> {
    let mut side = if colours == Colours::Few {
        vec!["varuna".to_owned()]
    } else {
        halves(colours, &NAME.map(|row| row.to_owned()), |c, y| {
            (c == '#').then_some(WATER[y])
        })
    };
    side.push(String::new());
    side.extend(facts.iter().cloned());
    let face = if colours == Colours::Few || !fits(size) {
        Vec::new()
    } else {
        face(colours, passed)
    };
    let mut lines = vec![String::new()];
    for row in 0..face.len().max(side.len()) {
        let mut line = MARGIN.to_owned();
        if !face.is_empty() {
            let blank = " ".repeat(FACE[0].len());
            line += face.get(row).unwrap_or(&blank);
            line += &" ".repeat(GAP);
        }
        let room = size.0.saturating_sub(text::width(&line) + 1);
        // One lower than the crown, so the name is beside the face.
        let at = row.checked_sub(usize::from(face.len() > side.len()));
        line += &text::cut(at.and_then(|at| side.get(at)).map_or("", |s| s), room);
        lines.push(line);
    }
    lines
}

fn fits((columns, rows): (usize, usize)) -> bool {
    columns > MARGIN.len() + FACE[0].len() + GAP + NAME[0].len() && rows >= 16
}

/// `passed` from 0 to 1: the face comes up out of the water, then blinks.
fn face(colours: Colours, passed: f32) -> Vec<String> {
    let hidden = (1.0 - passed / RISEN).max(0.0) * SHORE as f32;
    let hidden = (hidden.round() as usize).min(SHORE);
    let closed = BLINK.contains(&passed);
    let rows: Vec<String> = (0..FACE.len())
        .map(|y| match y.checked_sub(SHORE) {
            Some(_) if hidden > 0 => FACE[y].replace(['k', 'B'], "v"),
            Some(_) => FACE[y].to_owned(),
            None => match y.checked_sub(hidden) {
                Some(y) => blink(FACE[y], closed && y != LID),
                None => ".".repeat(FACE[0].len()),
            },
        })
        .collect();
    halves(colours, &rows, colour)
}

fn blink(row: &str, closed: bool) -> String {
    match closed {
        true => row.replace(['e', 'w'], "b"),
        false => row.to_owned(),
    }
}

/// The small one, on moving water. It blinks now and then.
pub fn small(colours: Colours, time: Duration) -> Vec<String> {
    let beat = usize::try_from(time.as_millis() / 250).unwrap_or(0);
    let closed = beat % 14 == 13;
    let rows: Vec<String> = SMALL
        .iter()
        .enumerate()
        .map(|(y, row)| {
            if y + 1 < SMALL.len() {
                return blink(row, closed);
            }
            let wave = row.chars().cycle().skip(beat % row.len());
            wave.take(row.len()).collect()
        })
        .collect();
    halves(colours, &rows, colour)
}

fn colour(pixel: char, _: usize) -> Option<Rgb> {
    Some(match pixel {
        'k' => (46, 70, 140),
        'K' => (66, 96, 178),
        'Y' => (255, 205, 96),
        'O' => (226, 150, 62),
        'c' => (120, 240, 255),
        'b' => (118, 190, 255),
        'B' => (84, 158, 244),
        'e' => (22, 30, 66),
        'w' => (255, 255, 255),
        'p' => (255, 160, 186),
        'm' => (38, 72, 150),
        's' => (232, 246, 255),
        'v' => (70, 150, 240),
        'u' => (44, 112, 212),
        _ => return None,
    })
}

fn halves(
    colours: Colours,
    rows: &[String],
    colour: impl Fn(char, usize) -> Option<Rgb>,
) -> Vec<String> {
    let pixels: Vec<Vec<Option<Rgb>>> = rows
        .iter()
        .enumerate()
        .map(|(y, row)| row.chars().map(|c| colour(c, y)).collect())
        .collect();
    pixels
        .chunks(2)
        .map(|pair| {
            let mut line = String::new();
            for x in 0..pair[0].len() {
                let low = pair.get(1).and_then(|row| row.get(x)).copied().flatten();
                // Writing to a String cannot fail.
                let _ = match (pair[0][x], low) {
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
    fn every_row_of_a_picture_has_the_same_width() {
        assert!(FACE.iter().all(|row| row.len() == FACE[0].len()));
        assert!(SMALL.iter().all(|row| row.len() == SMALL_WIDTH));
        assert!(NAME.iter().all(|row| row.len() == NAME[0].len()));
    }

    #[test]
    fn the_face_comes_up_out_of_the_water_and_blinks_once() {
        let (crown, eye) = ("255;205;96", "255;255;255");
        let shown = |passed| face(Colours::True, passed).concat();
        assert!(!shown(0.0).contains(crown));
        assert!(shown(0.5).contains(crown));
        assert!(!shown(0.85).contains(eye));
        assert!(shown(1.0).contains(eye));
        assert_eq!(
            face(Colours::True, 0.0).len(),
            face(Colours::True, 1.0).len()
        );
    }

    #[test]
    fn the_small_one_rides_on_moving_water() {
        let at = |ms| small(Colours::True, Duration::from_millis(ms));
        assert_eq!(at(0).len(), 3);
        assert_ne!(at(0)[2], at(250)[2]);
        assert_eq!(at(0)[0], at(250)[0]);
        assert!(at(0).iter().all(|line| text::width(line) == SMALL_WIDTH));
    }

    #[test]
    fn the_facts_stand_beside_the_face_only_where_there_is_room() {
        let facts = ["~/code/shop on main".to_string()];
        let wide = opening(Colours::True, (80, 24), &facts, 1.0);
        assert_eq!(wide.len(), 1 + FACE.len() / 2);
        assert!(wide.iter().all(|line| text::width(line) < 80));
        assert!(wide.iter().any(|line| line.contains("~/code/shop")));
        for size in [(50, 24), (80, 12)] {
            let narrow = opening(Colours::True, size, &facts, 1.0);
            assert_eq!(narrow.len(), 5);
            assert_eq!(narrow[4], format!("  {}", facts[0]));
        }
    }

    #[test]
    fn without_colours_there_are_no_colour_codes() {
        let plain = opening(Colours::Few, (80, 24), &[], 1.0);
        assert!(!plain.concat().contains('\x1b'));
    }

    #[test]
    fn colours_follow_what_the_terminal_says() {
        assert_eq!(Colours::of("truecolor", "xterm"), Colours::True);
        assert_eq!(Colours::of("", "screen-256color"), Colours::Indexed);
        assert_eq!(Colours::of("", "linux"), Colours::Few);
        assert_eq!(Colours::Indexed.code((255, 255, 255)), "5;231");
    }
}
