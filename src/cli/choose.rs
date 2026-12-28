//! Menus for who answers and how to sign in.

use std::collections::BTreeMap;
use std::sync::{LazyLock, Mutex, PoisonError};

use tokio::sync::mpsc::unbounded_channel;

use super::Context;
use super::chat::Chat;
use super::commands::{blocking, probe};
use super::menu::{Item, Menu};
use super::panel::{Panel, Reply};
use super::ui::plain;
use crate::auth::{self, Secret};
use crate::backends::agent::account::{self, Account, Home, State};
use crate::backends::choices::{self, Choice};
use crate::backends::{self, agent, effort};
use crate::config::{self, Config};
use crate::protocol::LiveSink;
use crate::{Error, Result};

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
    let mut sources = sources(only, cx)?;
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
        return match Box::pin(login(chat, &cx.config, None)).await? {
            Some(source) => Box::pin(model(chat, cx, current, Some(&source))).await,
            None => Ok(None),
        };
    };
    let turned = &menu.items[at];
    let level = turned.dial.get(turned.turned).filter(|l| *l != DEFAULT);
    Ok(Some(effort::set(&choice.name, level.map(String::as_str))))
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

/// The four ways in. Returns whose models can be used now, or `None` when the user went back.
pub(super) async fn login(
    chat: &mut Chat,
    config: &Config,
    way: Option<&str>,
) -> Result<Option<String>> {
    match way {
        Some("claude") => return claude_account(chat).await,
        Some("openai") => return openai(chat).await,
        Some("codex") => return vendor(chat, "codex").await,
        Some("antigravity" | "agy") => return vendor(chat, "agy").await,
        Some("api") => return key(chat, config).await,
        Some(_) => {
            let ways = "sign in with one of: claude, openai, antigravity, api";
            return Err(Error::Config(ways.into()));
        }
        None => {}
    }
    loop {
        let states = async { tokio::join!(state("claude"), state("codex"), state("agy")) };
        let (claude, codex, agy) = chat.wait(async { Ok(states.await) }).await?;
        let saved = saved_keys()?;
        let keys = if saved.is_empty() {
            "Anthropic, OpenAI, Gemini, DeepSeek, OpenRouter".into()
        } else {
            format!("saved: {}", saved.join(", "))
        };
        let menu = Menu::new(
            vec![
                Item::new("Claude account", claude),
                Item::new("OpenAI account", codex),
                Item::new("Antigravity account", agy),
                Item::new("API key", keys),
            ],
            0,
        );
        let Some(at) = chat.pick("sign in   esc goes back", menu).await else {
            return Ok(None);
        };
        let done = match at {
            0 => claude_account(chat).await?,
            1 => openai(chat).await?,
            2 => vendor(chat, "agy").await?,
            _ => key(chat, config).await?,
        };
        // Going back from there leads here again.
        if done.is_some() || chat.leaving {
            return Ok(done);
        }
    }
}

/// Sign in again with the program that just said it cannot work. `None` when the user went back.
pub(super) async fn again(chat: &mut Chat, id: &str) -> Result<Option<String>> {
    match id {
        "claude" => claude_account(chat).await,
        _ => sign_in(chat, id).await,
    }
}

/// Which Claude account. Work and private ones are the user's to tell apart, so none is picked for them.
pub(super) async fn claude_account(chat: &mut Chat) -> Result<Option<String>> {
    if !backends::agent("claude").is_some_and(|a| a.available()) {
        return vendor(chat, "claude").await;
    }
    let accounts = chat.wait(async { Ok(account::all().await) }).await?;
    if accounts.len() < 2 {
        return vendor(chat, "claude").await;
    }
    let now = account::current();
    let mut items: Vec<Item> = accounts.iter().map(|a| account_item(a, &now)).collect();
    items.push(Item::new(
        "sign in again",
        format!("as someone else, in {}", now.name()),
    ));
    let title = "which Claude account?   enter picks   esc goes back";
    let Some(at) = chat.pick(title, Menu::new(items, 0)).await else {
        return Ok(None);
    };
    let picked = accounts.get(at);
    let before = account::chosen();
    if let Some(picked) = picked {
        account::choose(Some(picked.home.clone()));
    }
    if picked.is_none_or(|picked| picked.state != State::Ready)
        && let Err(error) = sign_in(chat, "claude").await
    {
        account::choose(before);
        return Err(error);
    }
    config::remember_claude(match &account::current() {
        Home::Default => None,
        Home::At(dir) => Some(dir),
    })?;
    chat.hint(&format!("claude uses {}", account::current().name()));
    Ok(Some("claude".into()))
}

fn account_item(account: &Account, now: &Home) -> Item {
    let plan = match account.plan.as_str() {
        "" => String::new(),
        plan => format!("{plan} plan"),
    };
    let state = match account.state {
        State::Ready if account.home == *now => "in use",
        State::Ready => "",
        State::RanOut => "its sign-in ran out, enter signs in again",
        State::SignedOut => "not signed in, enter signs in",
    };
    let note = [plan.as_str(), state].map(plain);
    let note: Vec<String> = note.into_iter().filter(|part| !part.is_empty()).collect();
    Item::new(plain(&account.home.name()), note.join(", "))
}

async fn openai(chat: &mut Chat) -> Result<Option<String>> {
    let menu = Menu::new(
        vec![
            Item::new(
                "Continue with ChatGPT",
                "in the browser; Varuna's own loop uses your plan",
            ),
            Item::new("Codex", "codex's own sign-in; codex does whole tasks"),
        ],
        0,
    );
    match chat.pick("OpenAI account   esc goes back", menu).await {
        Some(0) => browser(chat, "openai").await,
        Some(_) => vendor(chat, "codex").await,
        None => Ok(None),
    }
}

/// The vendor's own program does the sign-in, in this terminal. Varuna never sees the account.
async fn vendor(chat: &mut Chat, id: &str) -> Result<Option<String>> {
    let Some(agent) = backends::agent(id) else {
        return Err(Error::Config(format!("there is no agent called '{id}'")));
    };
    if !agent.available() {
        return Err(Error::Config(format!(
            "`{id}` is not installed. Install it, then come back here: {}",
            home_page(id)
        )));
    }
    if chat.wait(async { Ok(agent::signed_in(id).await) }).await? {
        let menu = Menu::new(
            vec![Item::new("use it", ""), Item::new("sign in again", "")],
            0,
        );
        match chat.pick(&format!("{id} is signed in already"), menu).await {
            Some(0) => return Ok(Some(id.into())),
            Some(_) => {}
            None => return Ok(None),
        }
    }
    sign_in(chat, id).await
}

async fn sign_in(chat: &mut Chat, id: &str) -> Result<Option<String>> {
    let Some((program, args)) = agent::sign_in(id).and_then(|all| {
        let (program, args) = all.split_first()?;
        Some((*program, args.to_vec()))
    }) else {
        return Err(Error::Config(format!("{id} has no sign-in command")));
    };
    let what = format!("{program} {}", args.join(" "));
    let ended = chat
        .lend(&what, async {
            // Outside the project, whose own settings and hooks it would load.
            agent::vendor(id, program)
                .args(args)
                .current_dir(std::env::temp_dir())
                .kill_on_drop(true)
                .spawn()?
                .wait()
                .await
        })
        .await?;
    let ended = ended?;
    if ended.success() && agent::signed_in(id).await {
        let line = format!("  {}", chat.paint.green(&format!("{id} is signed in")));
        chat.say(&line);
        return Ok(Some(id.into()));
    }
    Err(Error::Credential(format!(
        "{id} is still not signed in. /login tries again"
    )))
}

async fn browser(chat: &mut Chat, provider: &str) -> Result<Option<String>> {
    let live: LiveSink = chat.live();
    let announce = move |address: &str| {
        live.notice(format!(
            "Sign in on this page, then come back here:\n{address}"
        ));
        show(address);
    };
    let saved = match chat.wait(auth::login(provider, &announce)).await {
        Err(Error::Cancelled) => return Ok(None),
        saved => saved?,
    };
    chat.say(&format!(
        "  {}",
        chat.paint
            .green(&format!("signed in, saved as {}", saved.id))
    ));
    if std::env::var_os("OPENAI_API_KEY").is_some() && provider == "openai" {
        chat.say(&chat.paint.yellow(
            "  OPENAI_API_KEY is set and is used first. To use the plan, put credential = \"chatgpt\" under [providers.openai]",
        ));
    }
    Ok(Some(provider.into()))
}

/// Open a page in the user's browser. The address is on screen too, so failing here is no problem.
fn show(address: &str) {
    let quiet = std::process::Stdio::null;
    // A browser started here is the user's, and must not end with Varuna. So a program starts it that
    // ends at once, or on Windows one that runs already.
    #[cfg(unix)]
    let mut command = {
        let program = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        let mut command = tokio::process::Command::new("sh");
        command
            .args(["-c", r#""$0" "$1" &"#, program, address])
            .process_group(0);
        command
    };
    #[cfg(windows)]
    let mut command = {
        let mut command = tokio::process::Command::new("explorer");
        // It splits an address without quotes at commas and equal signs.
        command.raw_arg(format!("\"{}\"", address.replace('"', "%22")));
        command
    };
    crate::process::scrub(&mut command);
    let child = command
        .stdin(quiet())
        .stdout(quiet())
        .stderr(quiet())
        .spawn();
    if let Ok(mut child) = child {
        tokio::spawn(async move { child.wait().await });
    }
}

async fn key(chat: &mut Chat, config: &Config) -> Result<Option<String>> {
    let saved = saved_keys()?;
    let providers: Vec<&str> = backends::model::providers().collect();
    let mut items: Vec<Item> = providers
        .iter()
        .map(|p| {
            Item::new(
                *p,
                if saved.iter().any(|s| s == p) {
                    "saved"
                } else {
                    ""
                },
            )
        })
        .collect();
    items.push(Item::new("openrouter in the browser", "no key to copy"));
    let menu = Menu::new(items, 0);
    let Some(at) = chat.pick("whose key?   esc goes back", menu).await else {
        return Ok(None);
    };
    let Some(provider) = providers.get(at) else {
        return browser(chat, "openrouter").await;
    };
    let title = format!("paste your {provider} key");
    let hint = "it goes into the system keyring";
    let Some(Reply::Said(secret)) = chat.ask(Panel::line(&title, hint, true)).await else {
        return Ok(None);
    };
    let name = (*provider).to_owned();
    // The keyring can wait for the user to unlock it.
    let save = blocking(move || auth::save(&name, "default", Secret::Key(secret)));
    let id = chat.wait(save).await?.id;
    let work = async {
        let mut all = auth::resolve(provider, None).await?.into_iter();
        match all.find(|c| c.summary.id == id) {
            Some(saved) => probe(&saved, config).await,
            None => Ok(()),
        }
    };
    match chat.wait(work).await {
        Ok(()) => {
            chat.say(&format!(
                "  {}",
                chat.paint.green(&format!("saved {id}, and it works"))
            ));
            Ok(Some((*provider).into()))
        }
        Err(Error::Cancelled) => {
            chat.say(&chat.paint.yellow(&format!("  saved {id}, but not tested")));
            Ok(Some((*provider).into()))
        }
        Err(error) => Err(Error::Credential(format!(
            "saved {id}, but it does not work: {error}"
        ))),
    }
}

async fn state(id: &str) -> &'static str {
    if !backends::agent(id).is_some_and(|a| a.available()) {
        return if id == "codex" {
            "with ChatGPT in the browser"
        } else {
            "not installed"
        };
    }
    let asked = std::time::Duration::from_millis(1500);
    match tokio::time::timeout(asked, agent::signed_in(id)).await {
        Ok(true) => "signed in",
        Ok(false) => "not signed in",
        Err(_) => "installed",
    }
}

fn saved_keys() -> Result<Vec<String>> {
    let mut saved: Vec<String> = auth::list()?.into_iter().map(|c| c.provider).collect();
    saved.sort();
    saved.dedup();
    Ok(saved)
}

fn home_page(id: &str) -> &'static str {
    match id {
        "claude" => "https://claude.com/claude-code",
        "codex" => "https://developers.openai.com/codex",
        _ => "https://antigravity.google",
    }
}

/// Everything that can answer here, and who pays for it. Agents work only in a trusted folder.
fn sources(only: Option<&str>, cx: &Context) -> Result<Vec<(String, String)>> {
    let mut found: Vec<(String, String)> = Vec::new();
    let agents = backends::agents();
    for agent in agents.iter().filter(|a| cx.trusted && a.available()) {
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
