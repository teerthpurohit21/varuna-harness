//! How the chat looks: the conversation above, and below it what goes on, what waits, and the box.

use std::ops::Range;
use std::time::Instant;

use super::chat::{Chat, Seat};
use super::edge::{BETWEEN, Edge, NEARLY_FULL, SIDES, framed};
use super::input::Input;
use super::logo::{self, Colours, Words};
use super::menu::Menu;
use super::page::{Page, Pane};
use super::reply::MARGIN;
use super::text::{self, Fit, Row};
use super::todo::Todos;
use super::ui::Paint;
use crate::config::Mode;
use crate::tools::background::Commands;

const MAX_MENU: usize = 12;
/// Every built-in command fits.
pub(super) const MAX_COMMANDS: usize = 14;
const MAX_BOX: usize = 8;
/// So many rows it needs before one of them can say how much more there is.
const MIN_MARKED: usize = 3;
/// The sign before the first row in the box, and the blank after it.
const SIGN: usize = 2;
/// Rows of the conversation that stay in view, whatever else wants room.
const MIN_PAGE: usize = 3;
/// A window with fewer rows leaves all of them to a question.
const SMALL: usize = 24;
const KEYS: &str = "shift-tab mode   / commands   @ agents";
const SHELL_KEYS: &str = "enter runs it   esc back to a message";
/// Behind the mode that only reads. An agent gets its rights when it starts, and nothing here can take them.
const STILL_WRITES: &str = ", but an agent that began before still changes files";
const TEAM_KEYS: &str = "↓ open an agent   shift-tab mode   / commands";

/// The logo and what stands beside it, until there is a conversation.
pub struct Opening {
    pub words: Words,
    since: Instant,
}

impl Opening {
    pub fn new(words: Words) -> Self {
        Self {
            words,
            since: Instant::now(),
        }
    }

    pub fn moves(&self) -> bool {
        self.since.elapsed() < logo::INTRO
    }

    fn rows(&self, colours: Colours, size: (usize, usize)) -> Vec<String> {
        let passed = self.since.elapsed().as_secs_f32() / logo::INTRO.as_secs_f32();
        logo::opening(colours, size, &self.words, passed.min(1.0))
    }
}

/// Which rows of the window show what.
#[derive(Default)]
pub struct Areas {
    pub page: Range<usize>,
    /// The row that leads back to the end.
    pub jump: Option<usize>,
    /// The list of agents, and the first one in it.
    pub roster: Range<usize>,
    pub first_agent: usize,
    /// The list of tasks.
    pub todos: Range<usize>,
    pub panel: PanelArea,
}

/// A question, with everything counted from the top of the window.
#[derive(Default)]
pub struct PanelArea {
    pub rows: Range<usize>,
    pub wide: usize,
    pub body: Range<usize>,
    pub long: bool,
    pub unseen: bool,
    pub buttons: Vec<(usize, Range<usize>, Range<usize>)>,
}

/// Rows, and where the cursor is in them.
type Part = (Vec<Row>, Option<(usize, usize)>);

impl Chat {
    /// The whole window.
    pub(super) fn compose(&mut self) -> Part {
        let (columns, high) = self.screen.size();
        // The last column stays free, because a full row is trouble in some terminals.
        let wide = columns.saturating_sub(1).max(1);
        self.areas = Areas::default();
        let (seat, cursor) = self.seat(wide, high);
        let seat_top = high.saturating_sub(seat.len());
        let going = self.going(wide, high, seat_top.saturating_sub(MIN_PAGE + 1));
        let going_top = seat_top - going.len();
        let jump = going_top.saturating_sub(1);
        self.areas.page = 0..jump;
        for rows in [&mut self.areas.roster, &mut self.areas.todos] {
            *rows = going_top + rows.start..going_top + rows.end;
        }
        let panel = &mut self.areas.panel;
        let down = |rows: &mut Range<usize>| *rows = seat_top + rows.start..seat_top + rows.end;
        down(&mut panel.rows);
        down(&mut panel.body);
        panel.buttons.iter_mut().for_each(|(_, rows, _)| down(rows));

        let mut rows = self.conversation(wide, jump);
        rows.resize(jump, Row::default());
        if let Some(popup) = &self.popup {
            // Over the end of the conversation, which comes back when it closes.
            let list = popup.rows(self.paint, MAX_COMMANDS.min(jump.saturating_sub(1)));
            let from = jump.saturating_sub(list.len());
            rows.truncate(from);
            rows.extend(list.iter().map(|row| Row::new(text::cut(row, wide))));
        }
        if going_top > 0 {
            rows.push(self.way_back(wide, jump));
        }
        rows.extend(going);
        rows.extend(seat);
        rows.truncate(high);
        (rows, cursor.map(|(row, column)| (seat_top + row, column)))
    }

    /// Do something with the page in view, which is the conversation or that of one agent.
    pub(super) fn with_page<T>(&mut self, act: impl FnOnce(&mut Page, &Pane) -> T) -> T {
        let columns = self.screen.size().0;
        let paint = self.paint;
        let height = self.areas.page.len();
        let fit = Fit {
            room: columns.saturating_sub(1).max(1),
            edge: Some(columns),
        };
        let pane = |height, open, agent| Pane {
            paint,
            fit,
            height,
            open,
            agent,
        };
        if let Some(member) = self.opened.and_then(|at| self.view.team.get_mut(at)) {
            let open = member.open();
            // Its name stays above.
            let height = height.saturating_sub(HEAD);
            return act(&mut member.page, &pane(height, &open, &|_| Vec::new()));
        }
        let open = self.view.open();
        let team = &self.view.team;
        let agent = |at| team.section(at, paint, fit.room, height);
        act(&mut self.page, &pane(height, &open, &agent))
    }

    /// The first row of the page in view, below the name of an agent whose page it is.
    pub(super) fn page_top(&self) -> usize {
        let head = if self.opened.is_some() { HEAD } else { 0 };
        self.areas.page.start + head
    }

    fn conversation(&mut self, wide: usize, high: usize) -> Vec<Row> {
        let dragging = self.drag.is_some();
        let mut marked = self.with_page(|page, pane| {
            if !dragging {
                page.settle(pane);
            }
            page.sight(pane).rows
        });
        if let Some(drag) = self.drag.as_ref().filter(|drag| !drag.in_panel) {
            marked
                .iter_mut()
                .for_each(|(place, row)| drag.mark(*place, row));
        }
        let rows: Vec<Row> = marked.into_iter().map(|(_, row)| row).collect();
        if self.opened.is_some() {
            return [self.agent_head(wide), rows].concat();
        }
        let Some(opening) = &self.opening else {
            return rows;
        };
        // What is said before the first message stands below the logo.
        let room = high.saturating_sub(rows.len());
        let logo = opening.rows(self.paint.colours(), (wide + 1, room));
        if logo.len() > room {
            return rows;
        }
        let above = (room - logo.len()) / 2;
        let above = std::iter::repeat_n(Row::default(), above);
        let logo = logo.into_iter().map(Row::new);
        above.chain(logo).chain(rows).collect()
    }

    /// Whose page this is, and how to leave it.
    fn agent_head(&self, wide: usize) -> Vec<Row> {
        let paint = self.paint;
        let team = &self.view.team;
        let Some(member) = self.opened.and_then(|at| team.get(at)) else {
            return Vec::new();
        };
        let name = paint.agent(&member.name, &format!("● {}", member.name));
        let now = Instant::now();
        let time = super::step::clock(member.time(now));
        let others = if team.len() > 1 {
            "←/→ other agents   "
        } else {
            ""
        };
        let keys = paint.keys(&format!("{others}esc back"));
        let doing = wide.saturating_sub(text::width(&name) + text::width(&keys) + time.len() + 8);
        let doing = text::cut(&member.doing(now), doing);
        let left = format!("{name}  {}", paint.dim(&format!("{doing}  {time}")));
        let gap = wide.saturating_sub(text::width(&left) + text::width(&keys));
        let row = match gap {
            0 => text::cut(&name, wide),
            gap => left + &" ".repeat(gap) + &keys,
        };
        vec![Row::new(row), Row::new(paint.dim(&"─".repeat(wide)))]
    }

    /// The row between the conversation and the rest. It says when newer lines are out of view.
    fn way_back(&mut self, wide: usize, at: usize) -> Row {
        let below = self.with_page(|page, pane| page.sight(pane).below);
        if below == 0 {
            return Row::default();
        }
        self.areas.jump = Some(at);
        let lines = if below == 1 { "line" } else { "lines" };
        let key = match self.input.is_empty() && matches!(self.seat, Seat::Typing) {
            true => "end",
            false => "ctrl-end",
        };
        let text = format!("{MARGIN}↓ {below} more {lines}   {key} goes back");
        Row::new(text::cut(&self.paint.yellow(&text), wide))
    }

    /// Who works on what, and the messages that wait: as much of it as there is room for. The most
    /// important comes last, right above the box.
    fn going(&mut self, wide: usize, high: usize, room: usize) -> Vec<Row> {
        let mut lines: Vec<String> = Vec::new();
        let mut agents: Vec<String> = Vec::new();
        // Nothing goes on while the user is being asked.
        let asked = matches!(self.seat, Seat::Asked(_));
        let quiet = self.opening.as_ref().is_some_and(Opening::moves);
        let mut queue = self.waiting_rows(wide);
        queue.extend(self.beside_row(wide));
        let mut left = room.saturating_sub(queue.len());
        let mut busy = Vec::new();
        let now = Instant::now();
        if !asked && !quiet {
            busy = self.view.busy(now, (wide, high));
            if busy.len() > left {
                // The short form.
                busy = self.view.busy(now, (wide, 0));
            }
            busy.truncate(left);
            left -= busy.len();
        }
        // However many agents there are, one row says how far the work is.
        let has_tasks = !asked && self.todos().progress().is_some();
        let kept = left.min(usize::from(has_tasks));
        left -= kept;
        if !asked && (self.busy || self.pointed.is_some()) {
            let team = &self.view.team;
            let all = team.roster(self.paint, wide, now, self.pointed);
            // The one the user points at stays in view.
            let at = self.pointed.map_or(0, |at| at.saturating_sub(team.first()));
            let from = (at + 1).saturating_sub(left);
            let shown: Vec<String> = all.into_iter().skip(from).take(left).collect();
            left -= shown.len();
            self.areas.first_agent = team.first() + from;
            agents = shown;
        }
        left += kept;
        if has_tasks {
            let todos = self.todos();
            let most = todos.most(self.busy, high).min(left);
            lines = todos.rows(self.paint, wide, most, "ctrl-t");
            self.areas.todos = 0..lines.len();
            left -= lines.len();
        }
        self.areas.roster = lines.len()..lines.len() + agents.len();
        lines.extend(agents);
        if busy.len() > 1 && !lines.is_empty() && left > 0 {
            // The picture would grow out of the row above it.
            lines.push(String::new());
        }
        lines.extend(busy);
        if queue.len() <= room {
            lines.extend(queue);
        }
        lines.into_iter().map(Row::new).collect()
    }

    /// The list of whoever is in view: one agent of a team, or the one who leads.
    fn todos(&self) -> &Todos {
        let member = self.opened.and_then(|at| self.view.team.get(at));
        member.map_or(&self.view.todos, |member| &member.view.todos)
    }

    /// Open the list of tasks, or fold it. `false` when there is none.
    pub(super) fn fold_todos(&mut self) -> bool {
        // What is on the screen decides, because it can open by itself.
        let rows = self.areas.todos.len();
        let member = self.opened.and_then(|at| self.view.team.get_mut(at));
        let todos = member.map_or(&mut self.view.todos, |member| &mut member.view.todos);
        todos.fold(rows > 1);
        rows > 0
    }

    /// The place at the bottom: the box, a question or a list.
    fn seat(&mut self, wide: usize, high: usize) -> Part {
        let paint = self.paint;
        match &mut self.seat {
            Seat::Typing => self.type_box(&self.invitation(), wide, high),
            Seat::Asked(asked) => {
                // Enough of the conversation stays to know what it is about.
                let most = if high < SMALL { high } else { high * 2 / 3 };
                asked.panel.hint = self.hint.as_ref().map(|(hint, _)| hint.clone());
                let mut drawn = asked.panel.draw(paint, wide, most);
                if let Some(drag) = self.drag.as_ref().filter(|drag| drag.in_panel) {
                    let pane = super::panel::pane(paint, wide, drawn.body.len());
                    let sight = asked.panel.body().sight(&pane);
                    let rows = drawn.rows[drawn.body.clone()].iter_mut();
                    for (row, (place, _)) in rows.zip(&sight.rows) {
                        drag.mark(*place, row);
                    }
                }
                self.areas.panel = PanelArea {
                    rows: 0..drawn.rows.len(),
                    wide,
                    body: drawn.body,
                    long: drawn.long,
                    unseen: drawn.unseen,
                    buttons: drawn.buttons,
                };
                (drawn.rows, drawn.cursor)
            }
            Seat::Picking(title, menu) => {
                let hint = self.hint.as_ref().map(|(hint, _)| hint.as_str());
                (list(title, menu, hint, paint, wide, high), None)
            }
        }
    }

    fn type_box(&self, empty: &str, wide: usize, high: usize) -> Part {
        let room = wide.saturating_sub(SIDES + SIGN).max(1);
        let most = high.saturating_sub(SIGN + 1).clamp(1, MAX_BOX);
        let (rows, (row, column)) = Input::rows(&self.input, room);
        let part = in_view(rows.len(), row, most);
        let from = part.start;
        let shell = self.input.is_for_shell();
        let tint = |text: &str| match shell {
            true => self.paint.yellow(text),
            false => self.mode.tint(self.paint, text),
        };
        let mut shown = rows.get(part.clone()).unwrap_or_default().to_vec();
        if most >= MIN_MARKED {
            let more =
                |count: usize, side: &str| self.paint.dim(&format!("… {count} more lines {side}"));
            let below = rows.len() - part.end;
            if let Some(first) = shown.first_mut().filter(|_| from > 0) {
                *first = more(from + 1, "above");
            }
            if let Some(last) = shown.last_mut().filter(|_| below > 0) {
                *last = more(below + 1, "below");
            }
        }
        if self.input.text().is_empty() {
            shown = vec![self.paint.dim(&text::cut(empty, room))];
        }
        for held in self.input.files.named_in(self.input.text()) {
            let mark = held.file.mark();
            let label = self.paint.accent(&mark);
            shown
                .iter_mut()
                .for_each(|row| *row = row.replace(&mark, &label));
        }
        let shown = shown.iter().enumerate().map(|(n, row)| {
            let sign = match (n, shell) {
                (0, true) => "!",
                (0, false) => "❯",
                _ => " ",
            };
            format!("{} {row}", tint(sign))
        });
        let shown: Vec<String> = shown.collect();
        let edges = [self.facts(), self.keys_line()];
        let rows = framed(&shown, wide, edges, self.paint, &tint);
        let cursor = (1 + row - from, SIDES / 2 + SIGN + column);
        let mut rows: Vec<Row> = rows.into_iter().map(Row::new).collect();
        let room = high.saturating_sub(rows.len() + MIN_PAGE);
        rows.extend(self.file_rows(wide, room));
        (rows, Some(cursor))
    }

    /// Who works where, how full the conversation is, and what it costs.
    fn facts(&self) -> Edge {
        let paint = self.paint;
        let used = self.view.context.map(|(used, window)| {
            let percent = used as f64 * 100.0 / window.max(1) as f64;
            let percent = (percent.round() as usize).clamp(1, 100);
            (percent, format!("{percent}% of {}", tokens(window)))
        });
        let full = used.as_ref().map(|(percent, label)| match *percent {
            NEARLY_FULL.. => paint.yellow(label),
            _ => paint.dim(label),
        });
        let cost = (!self.cost.is_empty()).then(|| paint.dim(&self.cost));
        let right: Vec<String> = full.into_iter().chain(cost).collect();
        let mut left = self.status.clone();
        let commands = self.commands.as_ref().map(Commands::running);
        if let Some(commands) = commands.filter(|all| !all.is_empty()) {
            let running = format!("{} in the background", commands.len());
            // More telling than where it works, which the user knows.
            left.insert(left.len().min(1), paint.accent(&running));
        }
        Edge {
            left,
            right: right.join(&paint.dim(BETWEEN)),
            gauge: used.map(|(percent, _)| percent),
        }
    }

    /// What agents may do, or a hint, and the keys worth knowing.
    fn keys_line(&self) -> Edge {
        let paint = self.paint;
        let left = match &self.hint {
            Some((hint, _)) => paint.yellow(hint),
            None if self.input.is_for_shell() => {
                paint.yellow("!") + &paint.dim(" your own command")
            }
            None => format!(
                "{} {}{}",
                self.mode.tint(paint, "●"),
                paint.dim(self.mode.name()),
                if self
                    .gate
                    .as_ref()
                    .is_some_and(|gate| gate.policy().leaves_a_writer())
                {
                    paint.yellow(STILL_WRITES)
                } else {
                    String::new()
                }
            ),
        };
        let team = self.busy && self.view.team.size() > 0;
        Edge {
            left: vec![left],
            right: self
                .input
                .is_for_shell()
                .then(|| paint.keys(SHELL_KEYS))
                .or_else(|| self.ways_to_send())
                .unwrap_or_else(|| paint.keys(if team { TEAM_KEYS } else { KEYS })),
            gauge: None,
        }
    }
}

/// Which rows of a long message are shown: the one with the cursor, and a row on each side that can say how
/// many more there are.
fn in_view(rows: usize, cursor: usize, most: usize) -> Range<usize> {
    let end = (cursor + 2).min(rows).max(most.min(rows));
    end.saturating_sub(most)..end
}

/// The name of an agent and the line below it, above its page.
const HEAD: usize = 2;

fn list(
    title: &str,
    menu: &Menu,
    hint: Option<&str>,
    paint: Paint,
    wide: usize,
    high: usize,
) -> Vec<Row> {
    let (title, hints) = title.split_once("   ").unwrap_or((title, ""));
    let beside = match (menu.filter(), hint) {
        ("", Some(hint)) => paint.yellow(hint),
        ("", None) => paint.keys(hints),
        (typed, _) => format!(
            "{} {typed}   {}",
            paint.dim("search:"),
            paint.keys("esc clears it")
        ),
    };
    let title = format!("{MARGIN}{}   {beside}", paint.bold(title));
    let rows = menu.rows(paint, MAX_MENU.min(high.saturating_sub(MIN_PAGE)).max(1));
    let rows = [title].into_iter().chain(rows);
    // Nothing below the last one, or it would look cut off.
    let rows = rows.map(|row| Row::new(text::cut(&row, wide)));
    rows.chain([Row::default()]).collect()
}

/// `200k`, `1M`.
fn tokens(count: u64) -> String {
    match count {
        1_000_000.. => format!("{}M", count / 1_000_000),
        1_000.. => format!("{}k", count / 1_000),
        _ => count.to_string(),
    }
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Plan => "plan only",
            Self::Ask => "asks first",
            Self::AcceptEdits => "edits freely",
        }
    }

    fn tint(self, paint: Paint, text: &str) -> String {
        match self {
            Self::Plan => paint.violet(text),
            Self::Ask => paint.accent(text),
            Self::AcceptEdits => paint.green(text),
        }
    }
}

#[cfg(test)]
#[path = "window_tests.rs"]
mod tests;
