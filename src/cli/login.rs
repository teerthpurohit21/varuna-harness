//! Ways to begin: a vendor's own program, a sign-in in the browser, a key, or a model on this computer.
//!
//! The order of the providers and what a search finds follow opencode's
//! `packages/tui/src/component/dialog-integration.tsx`.

use std::collections::BTreeMap;
use std::time::Duration;

use super::chat::Chat;
use super::commands::{blocking, exposed, probe};
use super::install;
use super::line::Line;
use super::menu::{Item, Menu};
use super::panel::{Choice, Panel, Reply};
use super::start;
use super::ui::plain;
use crate::auth::{self, Secret, providers};
use crate::backends::agent::account::{self, Account, Home, State};
use crate::backends::install as programs;
use crate::backends::{self, agent, choices};
use crate::config::{self, Config};
use crate::protocol::LiveSink;
use crate::{BackendErrorKind, Error, Result};

const OLLAMA: &str = "ollama";
/// The id under which a sign-in with ChatGPT is saved.
const CHATGPT: &str = "openai/chatgpt";
const NOW: &str = "Works right now";
/// A sign-in, a key, or a model to download.
const OPEN: &str = "Works after one step";
const LATER: &str = "Not installed yet";
const POPULAR: &str = "Popular";
const OTHERS: &str = "Others";
/// Ids that stand first among the providers. One that Varuna does not know is left out.
const FIRST: [&str; 5] = ["openai", "anthropic", "gemini", "openrouter", "deepseek"];
/// The model that Ollama gets when it has none: small enough for most computers, and it can use tools.
/// https://ollama.com/library/gemma4
const FIRST_LOCAL: &str = "gemma4";

/// Who can be used after a sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Ready {
    /// An agent or a provider.
    pub source: String,
    /// Set when only this model will do: the others of a free provider cost money.
    pub model: Option<String>,
}

impl Ready {
    fn any_of(source: impl Into<String>) -> Self {
        Self {
            source: source.into(),
            model: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    Agent(&'static str),
    /// The user's ChatGPT plan, in Varuna's own loop.
    ChatGpt,
    Free(&'static Free),
    Ollama,
    Keys,
    Key(&'static str),
}

/// Models that cost nothing, under their provider's rules, read on 2026-12-29 at `rules`.
#[derive(Debug, PartialEq, Eq)]
struct Free {
    provider: &'static str,
    label: &'static str,
    note: &'static str,
    model: &'static str,
    /// What to know before the first message, and above all where it goes.
    about: &'static [&'static str],
    rules: &'static str,
}

const ROUTER: Free = Free {
    provider: "openrouter",
    label: "OpenRouter, free models",
    note: "50 requests a day, sign in with the browser",
    // It picks among the free models that can do what a request needs, such as using tools.
    model: "openrouter/openrouter/free",
    about: &[
        "OpenRouter hands each request to a free model that can use tools, not always the same one. You get 50 requests a day, and one task takes several.",
        "The companies that run the free models may keep what you send and train on it. Do not use this for private code.",
        "You must be 18 or older.",
    ],
    rules: "https://openrouter.ai/docs/guides/privacy/provider-logging",
};

const GEMINI: Free = Free {
    provider: "gemini",
    label: "Gemini, free quota",
    note: "free within Google's limits, with a key from Google",
    // Google's strongest model with a free quota.
    model: "gemini/gemini-helium",
    about: &[
        "A key without billing has a free quota. Google shows how much of it is left in AI Studio.",
        "Google uses what you send to improve its products, and people may read it. Do not use this for private code.",
        "You must be 18 or older and use it for work, not for private fun. It is not for the EEA, Switzerland and the UK: there Google asks for a paid key.",
    ],
    rules: "https://aistudio.google.com/docs/terms",
};

/// A provider that also has a sign-in in the browser.
fn in_browser(provider: &str) -> Option<(&'static str, &'static str)> {
    match provider {
        "openai" => Some(("Continue with ChatGPT", "in the browser, uses your plan")),
        "openrouter" => Some(("Sign in with the browser", "no key to copy")),
        _ => None,
    }
}

/// How far somebody is with one way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Standing {
    /// Works without another step.
    Ready,
    /// Nothing has to be installed for it.
    Open,
    Missing,
}

/// What was found on this computer.
struct Here {
    agents: Vec<(&'static str, Standing)>,
    ollama: Standing,
    /// Providers with a key or a sign-in.
    saved: Vec<String>,
    chatgpt: bool,
    providers: Vec<Known>,
}

struct Row {
    way: Way,
    item: Item,
    /// Words that name it in `/login <word>`.
    names: Vec<String>,
    /// What its models are called.
    models: Vec<String>,
}

impl Row {
    fn new(way: Way, label: &str, note: impl Into<String>, names: &[&str]) -> Self {
        let names = names.join(" ").to_lowercase();
        Self {
            way,
            item: Item::new(label, note).found_by(&names),
            names: names.split_whitespace().map(String::from).collect(),
            models: Vec::new(),
        }
    }
}

/// What `/login <words>` means. A way's own name goes before the name of its models.
fn named(rows: &[Row], words: &str) -> Vec<Way> {
    let words: Vec<String> = words.split_whitespace().map(str::to_lowercase).collect();
    let those = |names: fn(&Row) -> &[String]| -> Vec<Way> {
        let rows = rows.iter();
        let named = rows.filter(|row| words.iter().all(|word| names(row).contains(word)));
        named.map(|row| row.way).collect()
    };
    let own = those(|row| &row.names);
    if own.is_empty() {
        those(|row| &row.models)
    } else {
        own
    }
}

/// Every way in, those that work right now first.
fn rows(here: &Here) -> Vec<Row> {
    let mut rows: Vec<(Standing, Row)> = Vec::new();
    for (id, standing) in &here.agents {
        let Some(program) = programs::find(id) else {
            continue;
        };
        let note = match standing {
            Standing::Ready => "signed in",
            Standing::Open => "not signed in",
            Standing::Missing => program.short,
        };
        let names = [program.id, program.name, program.maker];
        rows.push((
            *standing,
            Row::new(Way::Agent(id), program.name, note, &names),
        ));
    }
    let (standing, note) = match here.chatgpt {
        true => (Standing::Ready, "signed in"),
        false => (Standing::Open, "sign in with the browser"),
    };
    let names = ["openai", "chatgpt"];
    rows.push((
        standing,
        Row::new(Way::ChatGpt, "ChatGPT plan", note, &names),
    ));
    for free in [&ROUTER, &GEMINI] {
        let provider = providers::find(free.provider).map_or("", |known| known.name);
        let names = [free.provider, provider, "free"];
        let row = Row::new(Way::Free(free), free.label, free.note, &names);
        rows.push((Standing::Open, row));
    }
    let note = match here.ollama {
        Standing::Ready => "free, runs on this computer",
        Standing::Open => "free, runs on this computer, needs a model first",
        Standing::Missing => programs::find(OLLAMA).map_or("", |program| program.short),
    };
    let names = [OLLAMA, "local"];
    rows.push((here.ollama, Row::new(Way::Ollama, "Ollama", note, &names)));
    rows.extend(key_rows(here));
    rows.sort_by_key(|(standing, _)| *standing);
    rows.into_iter()
        .map(|(standing, mut row)| {
            let heading = match standing {
                Standing::Ready => NOW,
                Standing::Open => OPEN,
                Standing::Missing => LATER,
            };
            row.item = row.item.under(heading);
            row
        })
        .collect()
}

/// One for all keys, and one for each provider that only a search shows.
fn key_rows(here: &Here) -> Vec<(Standing, Row)> {
    let all = &here.providers;
    let names = all.iter().filter(|known| {
        // Those with a key say more than those without.
        here.saved.is_empty() || here.saved.iter().any(|saved| saved == known.id)
    });
    let names: Vec<&str> = names.map(|known| known.name).collect();
    let shown = names.iter().take(3).copied().collect::<Vec<_>>().join(", ");
    let more = names.len().saturating_sub(3);
    let more = (more > 0).then(|| format!(" and {more} more"));
    let saved = if here.saved.is_empty() { "" } else { "saved: " };
    let note = format!("{saved}{shown}{}", more.unwrap_or_default());
    let every = Row::new(Way::Keys, "API key", note, &["api", "key", "keys"]);
    let standing = |is_saved: bool| match is_saved {
        true => Standing::Ready,
        false => Standing::Open,
    };
    let single = all.iter().map(|known| {
        let is_saved = here.saved.iter().any(|saved| saved == known.id);
        let note = match is_saved {
            true => "API key, saved",
            false => "API key",
        };
        let names = [known.id, known.name];
        let mut row = Row::new(Way::Key(known.id), known.name, note, &names);
        row.item = row.item.found_by(known.terms()).only_found();
        row.models.clone_from(&known.models);
        (standing(is_saved), row)
    });
    let every = (standing(!here.saved.is_empty()), every);
    std::iter::once(every).chain(single).collect()
}

struct Known {
    id: &'static str,
    name: &'static str,
    /// What its models are called, such as `kimi`.
    models: Vec<String>,
}

impl Known {
    /// Words that find it, besides its name.
    fn terms(&self) -> String {
        let sign_in = in_browser(self.id).map_or("", |(label, _)| label);
        format!("{} {} {sign_in}", self.id, self.models.join(" "))
    }
}

/// The word that at least half of these models begin with. A provider with models of many makers has none.
fn first_words(models: &[String]) -> Vec<String> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for model in models {
        let name = model.rsplit('/').next().unwrap_or(model);
        let word = name.split(|c: char| !c.is_alphabetic()).next();
        let word = word.filter(|word| !word.is_empty());
        *counts
            .entry(word.unwrap_or(name).to_lowercase())
            .or_default() += 1;
    }
    counts.retain(|_, count| *count * 2 >= models.len());
    counts.into_keys().collect()
}

/// The providers that take a key: the popular ones first, the others by name.
async fn by_popularity(config: &Config) -> Vec<Known> {
    let mut all = Vec::new();
    for id in backends::model::providers() {
        all.push(Known {
            id,
            name: providers::find(id).map_or(id, |known| known.name),
            models: first_words(&backends::model::offered(id, config).await),
        });
    }
    all.sort_by_key(|known| {
        let place = FIRST.iter().position(|id| *id == known.id);
        (place.unwrap_or(FIRST.len()), known.name.to_lowercase())
    });
    all
}

/// Every way in. Returns who can be used now, or `None` when the user went back. `esc` says where that
/// leads, such as "esc goes back".
pub(super) async fn login(
    chat: &mut Chat,
    config: &Config,
    way: Option<&str>,
    esc: &str,
) -> Result<Option<Ready>> {
    let ready = find_way(chat, config, way, esc).await?;
    if ready.is_some() {
        start::show_agents(chat).await?;
    }
    Ok(ready)
}

async fn find_way(
    chat: &mut Chat,
    config: &Config,
    way: Option<&str>,
    esc: &str,
) -> Result<Option<Ready>> {
    let mut search = way.map(str::to_owned);
    loop {
        let mut rows = rows(&chat.wait(look_around(config)).await?);
        // A name for one way leads straight there, a name for several to a list of them.
        let found: Vec<Way> = match &search {
            Some(words) => named(&rows, words),
            None => Vec::new(),
        };
        if let (Some(word), []) = (&search, &found[..]) {
            let names = "claude, codex, antigravity, chatgpt, ollama, api, or a provider";
            return Err(Error::Config(format!(
                "there is no way in called '{}'. Try /login, or one of: {names}",
                plain(word)
            )));
        }
        if let [only] = found[..] {
            return begin(chat, config, only).await;
        }
        let items = rows.iter_mut().map(|row| std::mem::take(&mut row.item));
        let menu = Menu::new(items.collect(), 0)
            .searching(search.as_deref().unwrap_or_default())
            .with_messages();
        let title = format!("sign in   type to search   {esc}");
        let Some(at) = chat.pick(&title, menu).await else {
            return Ok(None);
        };
        let done = begin(chat, config, rows[at].way).await?;
        // Going back from there leads here again.
        if done.is_some() || chat.leaving {
            return Ok(done);
        }
        search = None;
    }
}

async fn begin(chat: &mut Chat, config: &Config, way: Way) -> Result<Option<Ready>> {
    match way {
        Way::Agent("claude") => claude_account(chat).await,
        Way::Agent(id) => vendor(chat, id).await,
        Way::ChatGpt => chatgpt(chat).await,
        Way::Free(models) => free(chat, config, models).await,
        Way::Ollama => ollama(chat, config).await,
        Way::Keys => keys(chat, config).await,
        Way::Key(id) => provider(chat, config, id).await,
    }
}

async fn look_around(config: &Config) -> Result<Here> {
    let agents = backends::agents().into_iter().filter_map(|agent| {
        let id = programs::find(agent.id())?.id;
        Some(async move { (id, standing(id).await) })
    });
    let agents = futures::future::join_all(agents);
    let (agents, ollama) = tokio::join!(agents, ollama_standing(config));
    let mut saved: Vec<String> = Vec::new();
    let mut chatgpt = false;
    for credential in blocking(auth::list).await? {
        if credential.id == CHATGPT {
            chatgpt = true;
        } else {
            saved.push(credential.provider);
        }
    }
    Ok(Here {
        agents,
        ollama,
        saved,
        chatgpt,
        providers: by_popularity(config).await,
    })
}

/// Whether this agent, or Ollama, can start working.
async fn standing(id: &str) -> Standing {
    /// Longer than this and the list would be late. The sign-in itself asks again.
    const LIMIT: Duration = Duration::from_millis(1500);
    if !backends::agent(id).is_some_and(|agent| agent.available()) {
        return Standing::Missing;
    }
    match tokio::time::timeout(LIMIT, agent::signed_in(id)).await {
        Ok(true) => Standing::Ready,
        _ => Standing::Open,
    }
}

async fn ollama_standing(config: &Config) -> Standing {
    if !choices::models(OLLAMA, config).await.is_empty() {
        return Standing::Ready;
    }
    match programs::located(OLLAMA.as_ref()) {
        Some(_) => Standing::Open,
        None => Standing::Missing,
    }
}

/// Sign in again with the program that just said it cannot work. `None` when the user went back.
pub(super) async fn again(chat: &mut Chat, id: &str) -> Result<Option<Ready>> {
    match id {
        "claude" => claude_account(chat).await,
        _ => sign_in(chat, id).await,
    }
}

/// Which Claude account. Work and private ones are the user's to tell apart, so none is picked for them.
pub(super) async fn claude_account(chat: &mut Chat) -> Result<Option<Ready>> {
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
    Ok(Some(Ready::any_of("claude")))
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

/// The vendor's own program does the sign-in, in this terminal. Varuna never sees the account.
async fn vendor(chat: &mut Chat, id: &str) -> Result<Option<Ready>> {
    let Some(agent) = backends::agent(id) else {
        return Err(Error::Config(format!("there is no agent called '{id}'")));
    };
    let is_new = !agent.available();
    if is_new && !installed(chat, id).await? {
        return Ok(None);
    }
    if chat.wait(async { Ok(agent::signed_in(id).await) }).await? {
        // Its installer can have done that.
        let keep = if is_new {
            Some(true)
        } else {
            keep(chat, id).await
        };
        match keep {
            Some(true) => return Ok(Some(Ready::any_of(id))),
            Some(false) => {}
            None => return Ok(None),
        }
    }
    sign_in(chat, id).await
}

/// Help with a program that is missing. `false` when the user goes back.
async fn installed(chat: &mut Chat, id: &str) -> Result<bool> {
    match programs::find(id) {
        Some(program) => install::program(chat, program).await,
        None => Err(Error::Config(format!("`{id}` is not installed"))),
    }
}

/// Whether to go on with the account that is signed in. `None` when the user went back.
async fn keep(chat: &mut Chat, name: &str) -> Option<bool> {
    let items = vec![Item::new("use it", ""), Item::new("sign in again", "")];
    let title = format!("{name} is signed in already");
    let at = chat.pick(&title, Menu::new(items, 0)).await?;
    Some(at == 0)
}

async fn sign_in(chat: &mut Chat, id: &str) -> Result<Option<Ready>> {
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
        return Ok(Some(Ready::any_of(id)));
    }
    Err(Error::Credential(format!(
        "{id} is still not signed in. /login tries again"
    )))
}

async fn browser(chat: &mut Chat, provider: &str) -> Result<Option<Ready>> {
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
    Ok(Some(Ready::any_of(provider)))
}

/// Open a page in the user's browser, or a file with the program for it. The address is on screen too, so
/// failing here is no problem.
pub(super) fn show(address: &str) {
    // A test must not open anything on the user's screen.
    if cfg!(test) {
        return;
    }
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

async fn chatgpt(chat: &mut Chat) -> Result<Option<Ready>> {
    let known = blocking(auth::list).await?;
    if known.iter().any(|credential| credential.id == CHATGPT) {
        match keep(chat, "ChatGPT").await {
            Some(true) => return Ok(Some(Ready::any_of("openai"))),
            Some(false) => {}
            None => return Ok(None),
        }
    }
    browser(chat, "openai").await
}

/// Say what a free way costs in other ways than money, and begin after a yes.
async fn free(chat: &mut Chat, config: &Config, free: &Free) -> Result<Option<Ready>> {
    let known = blocking(auth::list).await?;
    let has_key = known.iter().any(|saved| saved.provider == free.provider);
    let page = providers::find(free.provider).and_then(|known| known.keys);
    let start = match (has_key, in_browser(free.provider), page) {
        (true, ..) => "Use it, the key is saved already",
        (_, Some((sign_in, _)), _) => sign_in,
        (.., Some(_)) => "Open the page for keys and paste one",
        _ => "Paste a key",
    };
    let mut lines: Vec<Line> = free.about.iter().map(|text| Line::words(*text)).collect();
    let rules = format!("The rules: {}", free.rules);
    lines.push(Line::words(chat.paint.dim(&rules)));
    let choices = vec![
        Choice::new(start, "y yes"),
        Choice::new("Back", "n no b back"),
    ];
    let panel = Panel::new(free.label, choices).about(lines);
    if chat.ask(panel).await != Some(Reply::Picked(0)) {
        return Ok(None);
    }
    let ready = if has_key {
        Some(Ready::any_of(free.provider))
    } else if in_browser(free.provider).is_some() {
        browser(chat, free.provider).await?
    } else {
        page.into_iter().for_each(show);
        key(chat, config, free.provider).await?
    };
    Ok(ready.map(|ready| Ready {
        model: Some(free.model.into()),
        ..ready
    }))
}

/// Install Ollama and get it a first model, as far as that is needed.
async fn ollama(chat: &mut Chat, config: &Config) -> Result<Option<Ready>> {
    loop {
        let standing = async { Ok(ollama_standing(config).await) };
        let goes_on = match chat.wait(standing).await? {
            Standing::Ready => return Ok(Some(Ready::any_of(OLLAMA))),
            Standing::Missing => installed(chat, OLLAMA).await?,
            Standing::Open => first_model(chat, config).await?,
        };
        if !goes_on {
            return Ok(None);
        }
    }
}

async fn first_model(chat: &mut Chat, config: &Config) -> Result<bool> {
    let program = programs::located(OLLAMA.as_ref()).unwrap_or_else(|| OLLAMA.into());
    let step = install::Step {
        title: "Ollama has no model that can use tools".into(),
        about: vec![Line::words(format!(
            "{FIRST_LOCAL} by Google is a good first one. It takes about 10 GB, and works better the more memory this computer has. This command gets it:"
        ))],
        line: format!("{OLLAMA} pull {FIRST_LOCAL}"),
        after: "If Ollama does not answer, start it first: ollama serve, in another terminal"
            .into(),
        now: "Get it now",
        program,
        arguments: vec!["pull", FIRST_LOCAL],
    };
    let is_done = async || ollama_standing(config).await == Standing::Ready;
    install::walk(chat, &step, is_done).await
}

/// Whose key, among all the providers there are.
async fn keys(chat: &mut Chat, config: &Config) -> Result<Option<Ready>> {
    let all = by_popularity(config).await;
    loop {
        let saved = blocking(auth::list).await?;
        let saved: Vec<String> = saved.into_iter().map(|saved| saved.provider).collect();
        let menu = key_menu(&all, &saved).with_messages();
        let title = "whose key?   type to search   esc goes back";
        let Some(at) = chat.pick(title, menu).await else {
            return Ok(None);
        };
        let done = provider(chat, config, all[at].id).await?;
        if done.is_some() || chat.leaving {
            return Ok(done);
        }
    }
}

fn key_menu(all: &[Known], saved: &[String]) -> Menu {
    let items = all.iter().map(|known| {
        let heading = if FIRST.contains(&known.id) {
            POPULAR
        } else {
            OTHERS
        };
        let has_key = saved.iter().any(|saved| saved == known.id);
        Item::new(known.name, if has_key { "saved" } else { "" })
            .found_by(known.terms())
            .under(heading)
    });
    Menu::new(items.collect(), 0)
}

async fn provider(chat: &mut Chat, config: &Config, id: &str) -> Result<Option<Ready>> {
    let Some((sign_in, note)) = in_browser(id) else {
        return key(chat, config, id).await;
    };
    let items = vec![Item::new(sign_in, note), Item::new("Paste a key", "")];
    let name = providers::find(id).map_or(id, |known| known.name);
    match chat
        .pick(&format!("{name}   esc goes back"), Menu::new(items, 0))
        .await
    {
        Some(0) => browser(chat, id).await,
        Some(_) => key(chat, config, id).await,
        None => Ok(None),
    }
}

/// A key that the user pastes. It is saved, and then tried with one request.
async fn key(chat: &mut Chat, config: &Config, provider: &str) -> Result<Option<Ready>> {
    let known = providers::find(provider);
    let name = known.map_or(provider, |known| known.name);
    let paint = chat.paint;
    let page = known.and_then(|known| known.keys).map(|page| {
        vec![
            Line::words(format!("{name} makes keys on this page:")),
            Line::code(paint.accent(page)),
        ]
    });
    let title = format!("Paste your {name} key");
    let hint = "it goes into the system keyring";
    let panel = Panel::line(&title, hint, true).about(page.unwrap_or_default());
    let Some(Reply::Said(secret)) = chat.ask(panel).await else {
        return Ok(None);
    };
    let owned = provider.to_owned();
    // The keyring can wait for the user to unlock it.
    let save = blocking(move || auth::save(&owned, "default", Secret::Key(secret)));
    let saved = chat.wait(save).await?;
    if let Some(warning) = exposed(&saved, config) {
        chat.say(&paint.yellow(&format!("  {warning}")));
    }
    let id = saved.id;
    let work = async {
        let mut all = auth::resolve(provider, None).await?.into_iter();
        match all.find(|c| c.summary.id == id) {
            Some(saved) => probe(&saved, config).await,
            None => Ok(()),
        }
    };
    let answer = chat.wait(work).await;
    chat.say(&match tested(&id, answer)? {
        Tested::Works(line) => paint.green(&line),
        Tested::Unknown(line) => paint.yellow(&line),
    });
    Ok(Some(Ready::any_of(provider)))
}

/// What trying a saved key showed, in words.
enum Tested {
    Works(String),
    /// Not every provider can test one, and the network can be away.
    Unknown(String),
}

/// An error is a key that the provider refused.
fn tested(id: &str, answer: Result<()>) -> Result<Tested> {
    let why = match answer {
        Ok(()) => return Ok(Tested::Works(format!("  saved {id}, and it works"))),
        Err(error) if is_refused(&error) => {
            let text = format!("saved {id}, but it does not work: {error}");
            return Err(Error::Credential(text));
        }
        Err(Error::Cancelled) => String::new(),
        Err(Error::Backend { message, .. }) => format!(": {message}"),
        Err(error) => format!(": {error}"),
    };
    Ok(Tested::Unknown(plain(&format!(
        "  saved {id}, not tested yet{why}"
    ))))
}

/// The provider does not accept this key or sign-in. Any other error says nothing about it.
pub(super) fn is_refused(error: &Error) -> bool {
    match error {
        Error::Credential(_) => true,
        Error::Backend { kind, .. } => *kind == BackendErrorKind::Auth,
        _ => false,
    }
}

#[cfg(test)]
#[path = "login_tests.rs"]
mod tests;
