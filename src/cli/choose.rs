//! Menus for who answers, and how hard it thinks.

use std::collections::BTreeMap;
use std::sync::{LazyLock, Mutex, PoisonError};

use tokio::sync::mpsc::unbounded_channel;

use super::Context;
use super::chat::Chat;
use super::login::{self, Ready};
use super::menu::{Item, Menu};
use crate::backends::choices::{self, Choice};
use crate::backends::{self, effort};
use crate::config::Config;
use crate::{Error, Result, auth};

const DEFAULT: &str = "its default";
const OLLAMA: &str = "ollama";

/// Lists already fetched. Antigravity's takes seconds, and none change during a chat.
static FETCHED: LazyLock<Mutex<BTreeMap<String, Vec<Choice>>>> = LazyLock::new(Mutex::default);

/// Pick a model and its effort. `None` when the user went back.
pub(super) async fn model(
    chat: &mut Chat,
    cx: &Context,
    current: &str,
    only: Option<&str>,
) -> Result<Option<String>> {
    let mut sources = sources(only)?;
    let (now, _) = effort::split(current);
    let now = Choice {
        name: now.into(),
        title: now.into(),
        efforts: Vec::new(),
    };
    // A model from the user's own config is in no list, and there must be a way back to it.
    let home = now.name.split('/').next().unwrap_or_default().to_owned();
    let listed = only.is_none() && now.name.contains('/');
    if listed && !sources.iter().any(|(source, _)| *source == home) {
        sources.push((home.clone(), "in use now".into()));
    }
    if sources.is_empty() {
        return Ok(None);
    }
    let (sender, mut lists) = unbounded_channel();
    for (at, (source, _)) in sources.iter().enumerate() {
        let (sender, source, config) = (sender.clone(), source.clone(), cx.config.clone());
        let now = (listed && source == home).then(|| now.clone());
        tokio::spawn(async move {
            let mut list = fetch(&source, &config).await;
            if let Some(mut now) = now.filter(|now| !list.iter().any(|c| c.name == now.name)) {
                now.efforts = choices::usual(&now.name);
                list.push(now);
            }
            // The menu may be closed by now.
            let _ = sender.send((at, list));
        });
    }
    drop(sender);

    let mut groups: Vec<Vec<Choice>> = vec![Vec::new(); sources.len()];
    let title = "pick a model   ‹/› sets how hard it thinks   type to search   esc goes back";
    chat.show_menu(
        title,
        Menu::new(vec![Item::new("sign in or add a key…", "")], 0),
    );
    let picked = loop {
        tokio::select! {
            Some((at, list)) = lists.recv() => {
                let start = groups[..at].iter().map(Vec::len).sum();
                let items = list.iter().map(|choice| item(choice, &sources[at].1, current));
                if let Some(menu) = chat.menu() {
                    let untouched = groups.iter().all(Vec::is_empty);
                    menu.insert(start, items.collect());
                    // Until the current one arrives, and it may not be here at all.
                    if let (true, Some(first)) = (untouched, list.first()) {
                        menu.point_at(&first.name);
                    }
                    if list.iter().any(|c| c.name == now.name) {
                        menu.point_at(&now.name);
                    }
                }
                groups[at] = list;
            }
            answer = chat.picked() => if let Some(answer) = answer { break answer },
        }
    };
    let menu = chat.close_menu();
    let (Some(at), Some(menu)) = (picked, menu) else {
        return Ok(None);
    };
    let Some(choice) = groups.iter().flatten().nth(at) else {
        // The last row.
        return match login::login(chat, &cx.config, None, "esc goes back").await? {
            Some(ready) => Box::pin(after_login(chat, cx, current, ready)).await,
            None => Ok(None),
        };
    };
    let turned = &menu.items[at];
    let level = turned.dial.get(turned.turned).filter(|l| *l != DEFAULT);
    Ok(Some(effort::set(&choice.name, level.map(String::as_str))))
}

/// Which model to go on with after a sign-in. `None` when the user went back.
pub(super) async fn after_login(
    chat: &mut Chat,
    cx: &Context,
    current: &str,
    ready: Ready,
) -> Result<Option<String>> {
    match ready.model {
        Some(only) => Ok(Some(only)),
        None => model(chat, cx, current, Some(&ready.source)).await,
    }
}

/// Pick how hard the current model thinks.
pub(super) async fn effort(chat: &mut Chat, cx: &Context, current: &str) -> Result<Option<String>> {
    let (name, now) = effort::split(current);
    let levels = efforts(chat, cx, name).await?;
    let mut items = vec![Item::new(DEFAULT, "")];
    items.extend(levels.iter().map(|level| Item::new(level, "")));
    let start = levels.iter().position(|l| Some(l.as_str()) == now);
    let menu = Menu::new(items, start.map_or(0, |at| at + 1));
    let title = format!("how hard should {name} think?   esc goes back");
    let picked = chat.pick(&title, menu).await;
    Ok(picked.map(|at| effort::set(name, at.checked_sub(1).map(|at| levels[at].as_str()))))
}

/// The levels this model or agent takes, or an error when it has none. Asking its program can take seconds.
pub(super) async fn efforts(chat: &mut Chat, cx: &Context, name: &str) -> Result<Vec<String>> {
    let source = name.split(['/', ':']).next().unwrap_or(name);
    let list = chat
        .wait(async { Ok(fetch(source, &cx.config).await) })
        .await?;
    let known = list.into_iter().find(|choice| choice.name == name);
    let levels = known.map_or_else(|| choices::usual(name), |choice| choice.efforts);
    if levels.is_empty() {
        return Err(Error::Other(format!("{name} has no effort setting")));
    }
    Ok(levels)
}

/// Everything that can answer here, and who pays for it. That an agent needs a trusted folder is
/// asked once it is picked.
fn sources(only: Option<&str>) -> Result<Vec<(String, String)>> {
    let mut found: Vec<(String, String)> = Vec::new();
    let agents = backends::agents();
    for agent in agents.iter().filter(|a| a.available()) {
        let account = match agent.id() {
            "claude" => "Claude account",
            "codex" => "OpenAI account",
            "agy" => "Google account",
            _ => "its own account",
        };
        found.push((agent.id().into(), account.into()));
    }
    let saved = auth::list()?;
    for provider in backends::model::providers() {
        let mut mine = saved.iter().filter(|c| c.provider == provider);
        if let Some(first) = mine.next() {
            let pays = if first.id == "openai/chatgpt" {
                "ChatGPT plan"
            } else {
                "API key"
            };
            found.push((provider.into(), pays.into()));
        }
    }
    found.push((OLLAMA.into(), "this computer".into()));
    if let Some(only) = only {
        found.retain(|(source, _)| source == only);
    }
    Ok(found)
}

async fn fetch(source: &str, config: &Config) -> Vec<Choice> {
    let known = |list: &Mutex<BTreeMap<String, Vec<Choice>>>| {
        list.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(source)
            .cloned()
    };
    if let Some(list) = known(&FETCHED) {
        return list;
    }
    let mut list = choices::models(source, config).await;
    if source == OLLAMA {
        // Not running, or no model that can use tools.
        list.retain(|choice| choice.name != OLLAMA);
        return list;
    }
    // One entry is only the agent itself, so the list could not be read; try again next time.
    if list.len() > 1 {
        let mut fetched = FETCHED.lock().unwrap_or_else(PoisonError::into_inner);
        fetched.insert(source.into(), list.clone());
    }
    list
}

fn item(choice: &Choice, account: &str, current: &str) -> Item {
    let (name, level) = effort::split(current);
    let mut item = Item::new(&choice.name, account);
    let repeated = choice
        .name
        .to_lowercase()
        .ends_with(&choice.title.to_lowercase());
    if !repeated {
        item.note = format!("{}, {account}", choice.title);
    }
    if !choice.efforts.is_empty() {
        item.dial.push(DEFAULT.into());
        item.dial.extend(choice.efforts.iter().cloned());
    }
    if name == choice.name {
        let turned = item.dial.iter().position(|l| Some(l.as_str()) == level);
        item.turned = turned.unwrap_or(0);
    }
    item
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(name: &str, title: &str) -> Choice {
        Choice {
            name: name.into(),
            title: title.into(),
            efforts: ["low", "high"].map(String::from).into(),
        }
    }

    #[test]
    fn the_dial_of_the_current_model_starts_at_its_effort() {
        let opus = choice("claude:opus", "opus, the latest one");
        let shown = |current| item(&opus, "Claude account", current);
        assert_eq!(shown("claude:opus:high").turned, 2);
        assert_eq!(shown("claude:opus").turned, 0);
        assert_eq!(shown("codex:high").turned, 0);
        assert_eq!(shown("codex").note, "opus, the latest one, Claude account");
    }

    #[test]
    fn a_title_that_only_repeats_the_name_is_left_out() {
        let shown = item(&choice("openai/gpt-6-sol", "gpt-6-sol"), "API key", "");
        assert_eq!(shown.note, "API key");
    }
}
