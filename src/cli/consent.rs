//! Whether this folder may run its own things. It is asked when something needs a yes, and until then
//! the folder counts as not trusted.

use std::path::Path;

use tokio_util::sync::CancellationToken;

use super::chat::Chat;
use super::line::{Line, Lines};
use super::panel::{Choice, Panel, Reply};
use super::ui::{Paint, plain, visible};
use super::{Context, OUTDATED};
use crate::Result;
use crate::backends::{self, install as programs};
use crate::engine::Engine;
use crate::permissions::trust;
use crate::workspace::slashed;

/// What needs the yes. The yes itself is for all of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Why {
    /// The folder brings settings, hooks or servers.
    Files,
    /// This one is to work here.
    Agent(String),
    /// The project's own checks run its code.
    Checks,
}

impl Why {
    /// `name` as in `/model`, such as `claude:opus`.
    pub(super) fn agent(name: &str) -> Self {
        let id = backends::split(name).0;
        Self::Agent(programs::find(id).map_or_else(|| plain(name), |known| known.name.into()))
    }
}

/// Whether the folder has something that a yes would switch on, now that nobody has asked for an agent.
pub(super) fn is_due(cx: &Context) -> bool {
    let there = || !trust::look(&cx.workspace).found.is_empty();
    !cx.trusted && (trust::is_outdated(&cx.workspace) || there())
}

/// Ask. After a yes, the same context with the folder's settings in it; anything else is a no.
pub(super) async fn ask(chat: &mut Chat, cx: &Context, why: &Why) -> Result<Option<Context>> {
    loop {
        let seen = trust::look(&cx.workspace);
        let outdated = trust::is_outdated(&cx.workspace);
        let root = visible(&home(cx.workspace.root()));
        let choices = vec![
            Choice::new("Yes, trust it", "y yes"),
            Choice::new("No, go on without", "n no"),
        ];
        let panel = Panel::new("Do you trust this folder?", choices)
            .about(reasons(chat.paint, &root, why, &seen.found, outdated))
            .at(Some(1))
            .escaping_to(1);
        if chat.ask(panel).await != Some(Reply::Picked(0)) {
            return Ok(None);
        }
        trust::trust_seen(&cx.workspace, seen)?;
        let fresh = Context::load(cx.global.clone())?;
        if fresh.trusted {
            return Ok(Some(fresh));
        }
        // Its files changed while the question was open, and the yes was not for that.
    }
}

fn reasons(paint: Paint, root: &str, why: &Why, found: &[&str], outdated: bool) -> Lines {
    let mut lines = vec![Line::words(paint.bold(root)), Line::blank()];
    if outdated {
        let text = format!("{OUTDATED}. Look at them first.");
        lines.push(Line::words(paint.yellow(&text)));
    }
    match why {
        Why::Files => {}
        Why::Agent(name) => lines.push(Line::words(format!(
            "{name} does whole tasks on its own here: it changes files, runs commands, and loads the settings that the folder brings."
        ))),
        Why::Checks => lines.push(Line::words(
            "This project has checks of its own, such as tests. They run its code, so Varuna runs them after a change only in a folder that you trust. Agents can work here then too.",
        )),
    }
    lines.push(Line::words(match found {
        [] => "The folder brings no settings of its own now. If some appear, Varuna asks again.".into(),
        found => format!(
            "It brings {}. With a yes they take effect: they can start programs, and decide what runs without asking and where your API keys are sent.",
            found.join(", ")
        ),
    }));
    lines.push(Line::words(
        "Say yes if the folder is yours or you know who made it. Without a yes only API and local models work here, and nothing that it brings runs.",
    ));
    lines
}

/// A path as people write it.
fn home(path: &Path) -> String {
    let short = dirs::home_dir().and_then(|home| {
        let rest = path.strip_prefix(home).ok()?;
        Some(format!("~/{}", slashed(rest)))
    });
    short.unwrap_or_else(|| path.display().to_string())
}

/// The same chat again, with everything a trusted folder may do. `cx` is what `ask` gave.
pub(super) async fn reopen(
    chat: &mut Chat,
    old: &mut Context,
    cx: Context,
    engine: Engine,
) -> Result<Engine> {
    let id = engine.session.id().to_owned();
    let model = engine.router.main().label().to_owned();
    let mode = engine.policy.mode;
    // The file of a chat is open for one writer only.
    drop(engine);
    let mut engine = match again(chat, &cx, &id, &model).await {
        Ok(engine) => {
            *old = cx;
            engine
        }
        // Something the folder brings does not work. The chat is worth more than that.
        Err(error) => {
            let text = format!("  going on without this folder's settings: {error}");
            chat.say(&chat.paint.red(&plain(&text)));
            again(chat, old, &id, &model).await?
        }
    };
    old.config.model = Some(model);
    engine.set_mode(mode);
    chat.view.context = None;
    Ok(engine)
}

async fn again(chat: &mut Chat, cx: &Context, id: &str, model: &str) -> Result<Engine> {
    let mut cx = cx.clone();
    cx.global.resume = Some(id.into());
    cx.global.model = Some(model.into());
    // By now it is part of the model's name.
    cx.global.effort = None;
    cx.config.model = Some(model.into());
    // Not to be stopped half way: there is no chat without it.
    let work = cx.engine(chat.live(), chat.approver());
    chat.during(&CancellationToken::new(), work).await
}

#[cfg(test)]
mod tests {
    use super::super::text::Fit;
    use super::*;

    fn told(why: &Why, found: &[&str], outdated: bool) -> String {
        let fit = Fit {
            room: 300,
            edge: None,
        };
        let lines = reasons(Paint::none(), "~/shop", why, found, outdated);
        let rows = lines.iter().flat_map(|line| line.rows(Paint::none(), fit));
        rows.map(|row| row.text).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn the_question_names_what_would_take_effect() {
        let told = told(&Why::Files, &[".mcp.json", ".claude/hooks"], false);
        assert!(
            told.contains("It brings .mcp.json, .claude/hooks."),
            "{told}"
        );
        assert!(told.contains("start programs") && !told.contains("changed since"));
    }

    #[test]
    fn a_folder_without_settings_is_not_accused_of_any() {
        let told = told(&Why::agent("codex:gpt-x"), &[], false);
        assert!(told.contains("Codex does whole tasks"), "{told}");
        assert!(told.contains("no settings of its own"), "{told}");
    }

    #[test]
    fn a_change_since_the_last_yes_is_said_first() {
        let told = told(&Why::Checks, &[".mcp.json"], true);
        let (changed, checks) = (told.find(OUTDATED), told.find("checks of its own"));
        assert!(changed.is_some() && changed < checks, "{told}");
    }
}
