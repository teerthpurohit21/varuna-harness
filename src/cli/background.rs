//! What runs in the background, for the user: a list, what each one says, and a way to end it.
//! opencode has this as a tab, `packages/tui/src/routes/session/composer/shell-tab.tsx`.

use super::chat::Chat;
use super::menu::{Item, Menu};
use super::step::clock;
use super::ui::plain;
use crate::engine::in_a_line;
use crate::tools::background::Commands;

/// How much is shown of what a command has said, in lines.
const MAX_LINES: usize = 12;

/// True when the user has ended one.
pub async fn look(chat: &mut Chat, commands: &Commands) -> bool {
    let running = commands.running();
    if running.is_empty() {
        chat.say(&chat.paint.dim("  nothing runs in the background"));
        return false;
    }
    let items = running.iter().map(|(id, command)| {
        let time = commands.look(id).map(|(time, _)| clock(time));
        Item::new(in_a_line(command), time.unwrap_or_default())
    });
    let menu = Menu::new(items.collect(), 0);
    let Some(at) = chat.pick("in the background", menu).await else {
        return false;
    };
    let (id, command) = &running[at];
    // It may have ended while the list was open. Then the chat says so by itself.
    let Some((_, said)) = commands.look(id) else {
        return false;
    };
    let lines: Vec<&str> = said.lines().collect();
    let command = plain(&in_a_line(command));
    chat.say(&format!("  $ {command}"));
    if lines.is_empty() {
        chat.say(&chat.paint.dim("  it has said nothing yet"));
    }
    for line in &lines[lines.len().saturating_sub(MAX_LINES)..] {
        chat.say(&chat.paint.dim(&format!("  {}", plain(line))));
    }
    let choices = ["leave it running", "end it"].map(|choice| Item::new(choice, ""));
    if chat.pick(&command, Menu::new(choices.into(), 0)).await != Some(1) {
        return false;
    }
    commands.end_one(id).await;
    true
}
