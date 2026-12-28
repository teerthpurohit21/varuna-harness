//! Frames with words set into their upper and lower edge: the box the user types in, and questions.

use super::text;
use super::ui::Paint;

/// The dash and the two blanks around words in an edge.
const AROUND: usize = 3;
/// So much of an edge stays a line, or it would not look like one.
const MIN_RULE: usize = 3;
pub const BETWEEN: &str = " · ";
/// In percent. From here on the conversation is soon made shorter.
pub const NEARLY_FULL: usize = 80;
/// The bars and the blanks beside them.
pub const SIDES: usize = 4;

/// Words set into the top or the bottom of a frame.
#[derive(Default)]
pub struct Edge {
    /// The most important first.
    pub left: Vec<String>,
    pub right: String,
    /// The line between them shows a share, in percent.
    pub gauge: Option<usize>,
}

impl Edge {
    /// `─ left ───── right ─`, exactly this wide. What does not fit is left out whole.
    pub fn line(&self, wide: usize, paint: Paint, tint: &dyn Fn(&str) -> String) -> String {
        let mut room = wide.saturating_sub(MIN_RULE);
        let first = self.left.first();
        let first = first.map_or(0, |fact| text::width(fact) + AROUND);
        let mut right = String::new();
        let taken = text::width(&self.right) + AROUND;
        if !self.right.is_empty() && first + taken <= room {
            right = format!(" {} {}", self.right, tint("─"));
            room -= taken;
        }
        let room = room.saturating_sub(AROUND);
        let mut facts = String::new();
        for fact in &self.left {
            if facts.is_empty() {
                facts = text::cut(fact, room);
            } else if text::width(&facts) + text::width(BETWEEN) + text::width(fact) <= room {
                facts += &(paint.dim(BETWEEN) + fact);
            } else {
                break;
            }
        }
        let mut left = String::new();
        if !facts.is_empty() {
            left = format!("{} {facts} ", tint("─"));
        }
        let rule = wide.saturating_sub(text::width(&left) + text::width(&right));
        let Some(percent) = self.gauge else {
            return left + &tint(&"─".repeat(rule)) + &right;
        };
        let lit = (rule * percent).div_ceil(100).min(rule);
        let (full, rest) = ("━".repeat(lit), "─".repeat(rule - lit));
        let full = match percent {
            NEARLY_FULL.. => paint.yellow(&full),
            _ => tint(&full),
        };
        left + &full + &paint.dim(&rest) + &right
    }
}

/// Rows between two edges, exactly this wide. Each row is padded or cut to the room inside.
pub fn framed(
    rows: &[String],
    wide: usize,
    [above, below]: [Edge; 2],
    paint: Paint,
    tint: &dyn Fn(&str) -> String,
) -> Vec<String> {
    let (inside, room) = (wide.saturating_sub(2), wide.saturating_sub(SIDES));
    let mut lines = vec![tint("╭") + &above.line(inside, paint, tint) + &tint("╮")];
    let bar = tint("│");
    lines.extend(
        rows.iter()
            .map(|row| format!("{bar} {} {bar}", text::pad(row, room))),
    );
    lines.push(tint("╰") + &below.line(inside, paint, tint) + &tint("╯"));
    lines
}
