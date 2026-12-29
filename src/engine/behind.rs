//! Commands that go on in the background: whoever works hears how they ended, and none outlives its work.
//! That a turn of its own begins when one ends, and that `run` waits for those that only took too long, is
//! as in opencode, `packages/core/src/tool/plugin/shell.ts` and `packages/cli-rs/crates/cli/src/run/prompt.rs`.

use super::*;
use crate::tools::background::{Commands, Ended};

/// How much of a command a line about it shows, in characters.
const MAX_SHOWN: usize = 80;
/// How much the model reads of what a command has said, in bytes.
const MAX_TOLD: usize = tools::MAX_OUTPUT_BYTES;
const SOURCE: &str = "background";

/// Who is there once a turn is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Client {
    /// Nobody: `run`, a helper, an experiment. No command goes on after the turn.
    Once,
    /// An editor. Commands go on, but only the user begins a turn, so it waits for those that took too long.
    Editor,
    /// Our own chat, which begins a turn when one ends.
    Chat,
}

/// What a session that is opened again knows about the commands it had.
#[derive(Default)]
pub(super) struct Left {
    /// How many it had.
    pub count: usize,
    /// Those whose end nobody was told, with their names.
    pub lost: Vec<(String, String)>,
}

impl Left {
    pub fn of(all: &[Event], now: &[&Event]) -> Self {
        let ids = |value: &Value| -> Vec<String> {
            let list = value.as_array().into_iter().flatten();
            list.filter_map(|id| id.as_str().map(String::from))
                .collect()
        };
        let mut lost: Vec<(String, String)> = Vec::new();
        for event in now {
            let ended = match event.kind.as_str() {
                "tool_result_recorded" => {
                    let data = &event.payload["data"];
                    if let Some(id) = data[SOURCE].as_str() {
                        lost.push((id.into(), command_of(now, event).unwrap_or_default()));
                    }
                    ids(&data["ended"])
                }
                "user_message" => ids(&event.payload["ended"]),
                _ => continue,
            };
            lost.retain(|(id, _)| !ended.contains(id));
        }
        let results = all.iter().filter(|e| e.kind == "tool_result_recorded");
        Self {
            count: results
                .filter(|e| e.payload["data"][SOURCE].is_string())
                .count(),
            lost,
        }
    }
}

/// The command that this result is of.
fn command_of(events: &[&Event], result: &Event) -> Option<String> {
    let id = &result.payload["call_id"];
    let call = events
        .iter()
        .find(|e| e.kind == "tool_call_emitted" && e.payload["id"] == *id)?;
    text(&call.payload["arguments"], "command")
}

/// The beginning of a command, which can be a whole script.
pub fn in_a_line(command: &str) -> String {
    let words: Vec<&str> = command.split_whitespace().collect();
    let line = words.join(" ");
    match line.char_indices().nth(MAX_SHOWN) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

impl Engine {
    /// Who is there once a turn is over. Without this, nobody.
    pub fn set_client(&mut self, client: Client) {
        self.client = client;
        self.commands.set_end(client == Client::Once);
    }

    pub fn commands(&self) -> &Commands {
        &self.commands
    }

    /// The same chat in a new engine: what runs goes on.
    pub fn take_over(&mut self, commands: Commands) {
        self.lost.retain(|(id, _)| !commands.knows(id));
        self.commands = commands;
        self.commands.set_end(self.client == Client::Once);
        for tool in tools::for_commands(&self.commands) {
            self.registry.register(tool);
        }
    }

    /// Whoever works next reads how commands ended. Between two steps, before a message, and where no turn
    /// begins by itself.
    pub async fn hear_commands(&mut self) -> Result<()> {
        let mut ended = self.commands.take_ended();
        for (id, command) in std::mem::take(&mut self.lost) {
            ended.push(Ended {
                id,
                command,
                how: "it ended when Varuna was closed".into(),
                said: String::new(),
            });
        }
        for one in ended {
            self.heard(one).await?;
        }
        Ok(())
    }

    async fn heard(&mut self, one: Ended) -> Result<()> {
        let command = in_a_line(&one.command);
        let shown = format!("`{command}` ended in the background: {}", one.how);
        let mut note = format!("[{} {shown}.", one.id);
        if one.said.trim().is_empty() {
            note += " It has said nothing more.]";
        } else {
            let said = tools::bounded(one.said, MAX_TOLD, &self.workspace).await;
            note += &format!(
                " This is what it has said since you last read it.]\n{}",
                untrusted("command", &said)
            );
        }
        let said = json!({"text": note, "source": SOURCE, "ended": [one.id], "shown": shown});
        self.session.append("user_message", said)?;
        push_user(&mut self.messages, &note, Vec::new());
        self.live.notice(shown);
        Ok(())
    }

    /// The model has said its last word. True when there is something that it has to hear first.
    pub(super) async fn has_unheard(&mut self, cancel: &CancellationToken) -> Result<bool> {
        if self.client != Client::Chat {
            let late = self.commands.unfinished();
            if !late.is_empty() && !self.commands.has_news() {
                let late: Vec<String> = late
                    .iter()
                    .map(|command| format!("`{}`", in_a_line(command)))
                    .collect();
                self.live
                    .notice(format!("Waiting for {} to end.", late.join(" and ")));
            }
            let waited = cancel.run_until_cancelled(self.commands.settle()).await;
            waited.ok_or(Error::Cancelled)?;
        }
        Ok(self.commands.has_news())
    }

    /// Whether a turn may begin by itself when a command has ended: a model of ours leads this chat, and
    /// the last message has not cost yet what it may cost.
    pub fn may_go_on(&self) -> bool {
        self.leader() == Starts::Nobody && !self.purse.is_empty()
    }

    /// A turn that nobody has asked for: a command in the background has ended. It is paid by the last
    /// message, and does not count as one.
    pub async fn go_on(&mut self, cancel: &CancellationToken) -> Result<TurnOutcome> {
        self.turn_with("", "", Ok(Vec::new()), cancel).await
    }

    /// Ends all that runs in the background, and names it.
    pub async fn end_commands(&mut self) -> Vec<String> {
        self.commands.end().await
    }

    /// After a turn that nobody follows.
    pub(super) async fn leave_nothing_running(&mut self) {
        if self.client != Client::Once {
            return;
        }
        for command in self.end_commands().await {
            let command = in_a_line(&command);
            self.live
                .notice(format!("Ended `{command}` with the work that it was for."));
            self.ended_with_turn.push(command);
        }
    }
}
