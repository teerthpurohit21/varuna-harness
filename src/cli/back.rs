//! `/undo`, `/redo` and `/back` in the window. What goes back and what stays is decided in `engine::undo`.

use tokio_util::sync::CancellationToken;

use super::chat::Chat;
use super::commands::first_words;
use super::line::Line;
use super::menu::{Item, Menu};
use super::page::Cut;
use super::panel::{Choice, Panel, Reply};
use super::recall::{context, recall};
use super::todo::Todos;
use super::ui::plain;
use crate::engine::Engine;
use crate::engine::undo::Undone;
use crate::{Error, Result};

/// Take the last message back, or put the files back to a checkpoint.
pub async fn undo(chat: &mut Chat, engine: &mut Engine, checkpoint: &str) -> Result<()> {
    // The turn that this stopped can have failed before its message was in the conversation.
    let is_in = |before| engine.earlier().last().is_some_and(|m| m.at > before);
    if chat.turn.take().is_some_and(|before| !is_in(before))
        && let Some(message) = chat.pending.take_first()
    {
        chat.unsay();
        chat.say(
            &chat
                .paint
                .dim("  it did nothing yet, and the message is in the box"),
        );
        hand_back(chat, &message);
        return Ok(());
    }
    let id = (!checkpoint.is_empty()).then_some(checkpoint);
    let undone = whole(chat, engine.undo(id)).await?;
    went_back(chat, engine, undone);
    Ok(())
}

/// The user can go on typing meanwhile. It is never dropped half way, with some of the files put back.
async fn whole(chat: &mut Chat, work: impl Future<Output = Result<Undone>>) -> Result<Undone> {
    chat.during(&CancellationToken::new(), work).await
}

pub async fn redo(chat: &mut Chat, engine: &mut Engine) -> Result<()> {
    let undone = whole(chat, engine.redo()).await?;
    match chat.undone.pop().flatten() {
        Some(cut) => chat.page.put_again(cut),
        None => anew(chat, engine),
    }
    refresh(chat, engine);
    tell(chat, &undone);
    if !engine.session.now().open.is_empty() {
        chat.say(&chat.paint.dim("  /redo again brings back the next message"));
    }
    Ok(())
}

/// Let the user pick the message to go back to.
pub async fn pick(chat: &mut Chat, engine: &mut Engine) -> Result<()> {
    let mut messages = engine.earlier();
    if messages.is_empty() {
        return Err(Error::Other("there is no message to go back to".into()));
    }
    messages.reverse();
    let items = messages.iter().map(|message| {
        let when = message.when.with_timezone(&chrono::Local);
        let files = if message.changed {
            "  changed files"
        } else {
            ""
        };
        let note = format!("{}{files}", when.format("%d %b %H:%M"));
        Item::new(first_words(&message.said, 60), note)
    });
    let menu = Menu::new(items.collect(), 0);
    let title = "go back to before a message   type to search   esc stays here";
    let Some(at) = chat.pick(title, menu).await else {
        return Ok(());
    };
    let mut with_files = true;
    if messages[..=at].iter().any(|message| message.changed) {
        let choices = vec![
            Choice::new("The files too", "f files"),
            Choice::new("Only the conversation", "c conversation"),
        ];
        let said = Line::said(&format!("  {}", first_words(&messages[at].said, 60)));
        let panel = Panel::new("What goes back to before this message?", choices);
        match chat.ask(panel.about(vec![said])).await {
            Some(Reply::Picked(choice)) => with_files = choice == 0,
            _ => return Ok(()),
        }
    }
    let undone = whole(chat, engine.back_to(messages[at].at, with_files)).await?;
    went_back(chat, engine, undone);
    Ok(())
}

/// Show the conversation as it is now, and give the user their words again.
fn went_back(chat: &mut Chat, engine: &Engine, undone: Undone) {
    let Some(message) = &undone.message else {
        return tell(chat, &undone);
    };
    chat.unsay();
    let cut = chat.page.cut(message.at);
    if cut.is_none() {
        anew(chat, engine);
    }
    chat.undone.push(cut);
    refresh(chat, engine);
    tell(chat, &undone);
    let text = "  the message is in the box, to change and send again. ctrl-c empties it, and /redo brings everything back";
    chat.say(&chat.paint.dim(text));
    hand_back(chat, &message.said);
}

/// Into the box with it, above what the user has typed since.
fn hand_back(chat: &mut Chat, message: &str) {
    // One that failed waits already to be sent again.
    chat.pending.forget(message);
    chat.held &= !chat.pending.is_empty();
    let draft = chat.input.text();
    let gap = if draft.is_empty() { "" } else { "\n" };
    let text = format!("{message}{gap}{draft}");
    chat.input.set_message(&text);
}

/// The window did not see all of it: the chat was opened again since, or is very long.
fn anew(chat: &mut Chat, engine: &Engine) {
    let undone = std::mem::take(&mut chat.undone);
    chat.clear();
    recall(chat, engine);
    chat.undone = undone;
}

fn refresh(chat: &mut Chat, engine: &Engine) {
    chat.go_to_end();
    chat.view.next_reply();
    let events = engine.session.now().events;
    chat.view.todos = Todos::of(&events);
    chat.view.context = context(&events);
}

fn tell(chat: &mut Chat, undone: &Undone) {
    chat.say("");
    for line in undone.told("/undo").lines() {
        chat.say(&format!("  {}", plain(line)));
    }
}

impl Chat {
    /// A turn begins, in answer to the last message or to what was picked. `events` is how many the
    /// session has so far.
    pub fn begin_turn(&mut self, events: usize) {
        self.undone.clear();
        self.turn = Some(events as u64);
        self.mark(events as u64);
    }

    /// What follows the first `events` of the session begins with the message shown last.
    pub fn mark(&mut self, events: u64) {
        self.page.mark(self.page.len() - self.echoed, events);
        self.echoed = 0;
    }

    /// Take the message shown last out of the window, if nothing came after it.
    fn unsay(&mut self) {
        self.page.drop_last(self.echoed);
        self.echoed = 0;
    }
}

/// What `undo` took out of the window, for `redo`. `None` when it had to be shown anew.
pub type Undos = Vec<Option<Cut>>;

#[cfg(test)]
#[path = "back_tests.rs"]
mod tests;
