//! How a chat begins: the opening, a way in when nothing can run yet, and who answers.

use tokio_util::sync::CancellationToken;

use super::chat::{Chat, or_cancelled};
use super::commands::signed_in;
use super::consent::{self, Why};
use super::ui::{Paint, plain};
use super::window::Opening;
use super::{Context, choose, login, logo};
use crate::backends::agent::account;
use crate::backends::{self, install as programs};
use crate::config;
use crate::engine::router::Target;
use crate::engine::{Client, Engine};
use crate::{Error, Result};

/// One of them stands under the opening.
const TIPS: &[(&str, &str)] = &[
    (
        "@",
        "brings another agent into this chat, or points at a file",
    ),
    ("/model", "picks who answers and how hard it thinks"),
    (
        "shift-tab",
        "goes from asking first to editing freely to only planning",
    ),
    (
        "/undo",
        "takes your last message back, with what it did to the files",
    ),
    ("/review", "lets another vendor's agent look over the work"),
    (
        "enter",
        "works while it is busy too, your message waits its turn",
    ),
    (
        "ctrl-o",
        "shows the thinking and everything that was printed",
    ),
    ("/swarm", "splits one big goal across several agents"),
];
/// The opening, a way in when nothing can run yet, and the questions that cannot wait. `None` when the
/// user leaves.
pub(super) async fn open(chat: &mut Chat, cx: &mut Context) -> Result<Option<Engine>> {
    let agents = tokio::spawn(signed_in());
    chat.opening = Some(Opening::new(opening_words(chat.paint)));
    // It would take effect at once, so it is asked at once.
    let is_due = consent::is_due(cx);
    let mut engine = None;
    if !is_due {
        let cancel = CancellationToken::new();
        let work = or_cancelled(
            &cancel,
            cx.engine(Client::Chat, chat.live(), chat.approver()),
        );
        engine = Some(chat.during(&cancel, work).await);
        if cancel.is_cancelled() {
            chat.parting = Some("stopped before it was ready".into());
            return Ok(None);
        }
    }
    let agents = chat.wait(async { Ok(agents.await.unwrap_or_default()) });
    let mut agents = match agents.await {
        Err(Error::Cancelled) => return Ok(None),
        agents => agents?,
    };
    tell_agents(chat, &agents);
    if is_due && let Some(trusted) = consent::ask(chat, cx, &Why::Files).await? {
        *cx = trusted;
    }
    loop {
        if chat.leaving {
            return Ok(None);
        }
        let result = match engine.take() {
            Some(result) => result,
            None => {
                let work = cx.engine(Client::Chat, chat.live(), chat.approver());
                chat.wait(work).await
            }
        };
        match result {
            Ok(engine) => {
                let refused = is_due && !cx.trusted;
                return settle(chat, cx, engine, &agents, refused).await;
            }
            // Nothing can run yet: no key, no agent, no local model.
            Err(Error::Credential(_)) if cx.config.model.is_none() => {
                chat.say("\nVaruna needs a model or an agent to work with. Pick a way to begin:");
                match login::login(chat, &cx.config, None, "esc leaves").await {
                    Ok(Some(ready)) => {
                        let agent = backends::agent(&ready.source).map(|agent| agent.id().into());
                        agents.extend(agent.clone().map(|id: String| (id, true)));
                        cx.config.model = ready.model.or(agent);
                        cx.config
                            .model
                            .iter()
                            .try_for_each(|name| config::remember_model(name))?;
                    }
                    Ok(None) => {
                        let line = "Varuna has no model or agent to work with yet. Start varuna again to pick one.";
                        chat.parting = Some(line.into());
                        return Ok(None);
                    }
                    Err(error) => chat.say(&chat.paint.red(&plain(&error.to_string()))),
                }
            }
            Err(error) => return Err(error),
        }
    }
}

/// Do not start with an agent that cannot work here: the user would only learn it after the first task.
/// `refused` when they have just said that this folder is not trusted. `None` when they want to leave.
async fn settle(
    chat: &mut Chat,
    cx: &mut Context,
    mut engine: Engine,
    agents: &[(String, bool)],
    mut refused: bool,
) -> Result<Option<Engine>> {
    if !refused {
        sign_in(chat, cx, &mut engine, agents).await?;
    }
    while let Target::Agent(name) = engine.router.main().clone()
        && !cx.trusted
        && !chat.leaving
    {
        if !refused && let Some(trusted) = consent::ask(chat, cx, &Why::agent(&name)).await? {
            engine = consent::reopen(chat, cx, trusted, engine).await?;
            break;
        }
        refused = false;
        let line = format!("\n{} works only in a folder you trust.", called(&name));
        chat.say(&chat.paint.yellow(&line));
        match choose::model(chat, cx, &name, None).await? {
            Some(other) => engine.router.set_main(Target::parse(&other)?),
            // The first message asks again.
            None => break,
        }
    }
    Ok((!chat.leaving).then_some(engine))
}

/// The name of an agent for people.
fn called(name: &str) -> String {
    let id = backends::split(name).0;
    programs::find(id).map_or_else(|| plain(id), |program| program.name.into())
}

/// When the agent in charge is signed out: another account, another agent, or a sign-in.
async fn sign_in(
    chat: &mut Chat,
    cx: &Context,
    engine: &mut Engine,
    agents: &[(String, bool)],
) -> Result<()> {
    let Target::Agent(now) = engine.router.main().clone() else {
        return Ok(());
    };
    let id = backends::split(&now).0.to_owned();
    if agents.iter().any(|(other, ready)| *other == id && *ready) {
        return Ok(());
    }
    let known = agents.iter().any(|(known, _)| *known == id);
    if known && id == "claude" && account::all().await.len() > 1 {
        let line = "\n  claude's sign-in is gone or ran out, but you have more than one account.";
        chat.say(&chat.paint.yellow(line));
        match login::claude_account(chat).await {
            Ok(Some(_)) => return show_agents(chat).await,
            Ok(None) if chat.leaving => return Ok(()),
            Ok(None) => {}
            Err(error) => chat.say(&chat.paint.red(&format!("  {}", plain(&error.to_string())))),
        }
    }
    let ready = agents.iter().find(|(_, ready)| *ready);
    if let (Some((other, _)), None) = (ready, &cx.config.model) {
        let level = backends::effort::split(&now).1;
        let other = backends::effort::set(other, level);
        engine.router.set_main(Target::Agent(other));
        return Ok(());
    }
    let how = match known {
        true => "signed in",
        false => "installed",
    };
    let line = format!("\n{} is not {how}. Pick a way to begin:", called(&now));
    chat.say(&chat.paint.yellow(&line));
    match login::login(chat, &cx.config, None, "esc goes on without").await {
        Ok(Some(ready)) if ready.source != id => {
            if let Some(name) = choose::after_login(chat, cx, &now, ready).await? {
                engine.router.set_main(Target::parse(&name)?);
                config::remember_model(&name)?;
            }
        }
        Ok(_) => {}
        Err(error) => chat.say(&chat.paint.red(&format!("  {}", plain(&error.to_string())))),
    }
    Ok(())
}

/// Who is here, each with a light in its colour: on when it can start working.
fn agents_fact(paint: Paint, agents: &[(String, bool)]) -> String {
    let names = agents.iter().map(|(id, ready)| match ready {
        true => format!("{} {id}", paint.agent(id, "●")),
        false => paint.dim(&format!("○ {id} signed out")),
    });
    names.collect::<Vec<_>>().join("  ")
}

/// Ask the agents again, because somebody has signed in. Only the opening names them.
pub(super) async fn show_agents(chat: &mut Chat) -> Result<()> {
    if chat.opening.is_some() {
        let agents = chat.wait(async { Ok(signed_in().await) }).await?;
        tell_agents(chat, &agents);
    }
    Ok(())
}

fn tell_agents(chat: &mut Chat, agents: &[(String, bool)]) {
    let fact = agents_fact(chat.paint, agents);
    let facts = chat
        .opening
        .as_mut()
        .map(|opening| &mut opening.words.facts);
    if let Some(last) = facts.and_then(|facts| facts.last_mut()) {
        *last = fact;
    }
}

/// The last fact is written again once the agents have answered.
pub(super) fn opening_words(paint: Paint) -> logo::Words {
    let agents = backends::agents().into_iter().filter(|a| a.available());
    let agents: Vec<(String, bool)> = agents.map(|a| (a.id().into(), true)).collect();
    let version = concat!("v", env!("CARGO_PKG_VERSION"));
    let turn = usize::try_from(chrono::Utc::now().timestamp()).unwrap_or(0);
    let (key, what) = TIPS[turn % TIPS.len()];
    logo::Words {
        facts: vec![
            paint.dim(version),
            String::new(),
            agents_fact(paint, &agents),
        ],
        tip: format!("{} {}", paint.accent(key), paint.dim(what)),
    }
}
