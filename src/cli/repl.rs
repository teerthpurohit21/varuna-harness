//! The interactive session: what each message and command does.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::chat::{Chat, Did, or_cancelled};
use super::commands::{self, first_words, short, signed_in};
use super::menu::{Item, Menu};
use super::ui::{Format, Paint, plain, visible, yes_or_no};
use super::{Context, OUTDATED, choose, logo, text};
use crate::backends::agent::account;
use crate::config::{self, Config, Mode};
use crate::engine::prompt::with_skill;
use crate::engine::router::Target;
use crate::engine::{Engine, Stop, TurnOutcome, installed, plan};
use crate::permissions::trust;
use crate::session::Event;
use crate::vcs::{forge::untrusted, git};
use crate::verify::Status;
use crate::workspace::slashed;
use crate::{BackendErrorKind, Error, Result, backends, extend, swarm};

const HELP: &[(&str, &str)] = &[
    ("/model", "pick who answers and how hard it thinks"),
    ("/effort", "only how hard it thinks"),
    (
        "/login",
        "sign in: Claude, OpenAI, Antigravity or an API key",
    ),
    ("/review", "another vendor's agent reviews the changes"),
    ("/undo", "put the files back to before the last change"),
    ("/verify", "run every check"),
    ("/plan", "plan first, change nothing: /plan add dark mode"),
    ("/approve", "carry out the last plan"),
    (
        "/swarm",
        "split one goal across agents: /swarm port the tests",
    ),
    ("/new", "start a fresh chat"),
    ("/resume", "go on with an earlier chat"),
    ("/cost", "what this chat has cost"),
    ("/help", "this list, and the keys"),
    ("/exit", "leave, like ctrl-d"),
];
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
    ("/undo", "puts your files back to before the last change"),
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
/// Longer than this and the box does without the branch.
const GIT_LIMIT: Duration = Duration::from_millis(300);
const KEYS: &[(&str, &str)] = &[
    ("shift-tab", "asks first, edits freely, or plan only"),
    ("esc", "stop"),
    ("ctrl-o", "thinking and whole outputs"),
    ("alt-enter", "new line"),
];
const TEAM_HELP: &str = "
  @claude fix X @codex test Y   gives work to several at once, also @claude:opus:high

  claude, codex and agy are agents: they do a whole task alone and Varuna checks the result.
  openai/... and ollama/... are models: Varuna runs every step and checks every edit.";
const MAX_FILES: usize = 5000;

/// Everything one chat keeps between messages.
struct Session {
    cx: Context,
    engine: Engine,
    last_plan: Option<String>,
}

fn need_terminal(instead: &str) -> Result<()> {
    let dumb = std::env::var("TERM").is_ok_and(|term| term == "dumb");
    if dumb || !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err(Error::Config(format!(
            "this needs a terminal. Use {instead} here"
        )));
    }
    Ok(())
}

/// `varuna login`: the sign-in menu without a chat, and then whose model to use.
pub(super) async fn login(cx: Context, way: Option<&str>) -> Result<ExitCode> {
    need_terminal("`varuna auth add <provider>`")?;
    let mut chat = Chat::open(&cx.workspace)?;
    let Some(source) = choose::login(&mut chat, &cx.config, way).await? else {
        return Ok(ExitCode::SUCCESS);
    };
    let now = cx.config.model.clone().unwrap_or_default();
    if let Some(name) = choose::model(&mut chat, &cx, &now, Some(&source)).await? {
        config::remember_model(&name)?;
        chat.say(&match set_elsewhere(&cx) {
            Some(line) => chat.paint.yellow(&line),
            None => format!("  varuna now uses {name}"),
        });
    }
    Ok(ExitCode::SUCCESS)
}

pub(super) async fn run(mut cx: Context) -> Result<ExitCode> {
    need_terminal("`varuna run \"task\"`")?;
    if cx.global.output_format == Format::Json {
        return Err(Error::Config(
            "--output-format json works with `varuna run`, not in the chat".into(),
        ));
    }
    let mut chat = Chat::open(&cx.workspace)?;
    let mut account = account::current();
    let engine = open(&mut chat, &mut cx).await?;
    let Some(engine) = engine else {
        return Ok(ExitCode::SUCCESS);
    };
    chat.names = names(&engine, &cx);
    let mut session = Session {
        cx,
        engine,
        last_plan: None,
    };
    let root = session.cx.workspace.root().to_path_buf();
    let mut late = Some(tokio::spawn(late_names(root, session.cx.config.clone())));
    let mut here = place(session.cx.workspace.root()).await;

    while !chat.leaving {
        if account != account::current() {
            account = account::current();
            session.engine.rescan_skills();
            rename(&mut chat, &session.engine, &session.cx);
        }
        chat.mode = session.engine.policy.mode;
        chat.cost = cost(&session.engine);
        let paint = chat.paint;
        chat.status = who(paint, &session.engine);
        chat.status.extend(here.iter().map(|fact| paint.dim(fact)));
        let message = match chat.waiting() {
            Some(message) => message,
            None => tokio::select! {
                did = chat.next() => match did {
                    Did::Sent(message) => message,
                    Did::Leave => break,
                    Did::NextMode => {
                        session.next_mode();
                        continue;
                    }
                    _ => continue,
                },
                found = async { late.as_mut().expect("checked").await }, if late.is_some() => {
                    late = None;
                    chat.names.extend(found.unwrap_or_default());
                    continue;
                }
            },
        };
        chat.say(&echo(&chat, &message));
        if matches!(message.as_str(), "/exit" | "/quit") {
            break;
        }
        // A failed command or turn is shown and the session goes on.
        if let Err(error) = session.step(&mut chat, &message).await {
            session.trouble(&mut chat, &message, &error);
        }
        here = place(session.cx.workspace.root()).await;
    }
    let said = |e: &Event| e.kind == "user_message";
    if session.engine.session.events().iter().any(said) {
        let id = session.engine.session.id();
        let there = session.cx.global.dir.as_ref();
        let there = there.map(|dir| format!("-C '{}' ", dir.display()));
        let line = format!("\nvaruna {}--resume {id}", there.unwrap_or_default());
        chat.say(&chat.paint.dim(&plain(&line)));
    }
    Ok(ExitCode::SUCCESS)
}

/// The opening, the question about trust, and a sign-in when nothing can run yet.
async fn open(chat: &mut Chat, cx: &mut Context) -> Result<Option<Engine>> {
    let live = chat.live();
    let size = (chat.columns(), chat.rows());
    let agents = tokio::spawn(signed_in());
    let mut words = opening_words(chat.paint);
    let cancel = CancellationToken::new();
    let resumed = cx.global.resume.is_some();
    let light = |time| (!resumed).then(|| logo::moving(time, size, &words))?;
    let mut engine = if cx.trusted {
        let work = or_cancelled(&cancel, cx.engine(live.clone(), chat.approver()));
        Some(chat.play(&cancel, work, light).await)
    } else {
        chat.play(&cancel, async {}, light).await;
        None
    };
    if cancel.is_cancelled() {
        chat.say("  stopped before it was ready");
        return Ok(None);
    }
    let agents = agents.await.unwrap_or_default();
    if let Some(last) = words.facts.last_mut() {
        *last = agents_fact(chat.paint, &agents);
    }
    let card = logo::opening(logo::Colours::detect(), size, &words, 1.0);
    chat.say(&card.join("\n"));
    if engine.is_none() && !ask_trust(chat, cx).await? {
        return Ok(None);
    }
    loop {
        let result = match engine.take() {
            Some(result) => result,
            None => {
                let work = cx.engine(live.clone(), chat.approver());
                chat.wait(work).await
            }
        };
        if chat.leaving {
            return Ok(None);
        }
        match result {
            Ok(mut engine) => {
                if !settle(chat, cx, &mut engine, &agents).await? {
                    return Ok(None);
                }
                if cx.global.resume.is_some() {
                    recall(chat, cx, &engine)?;
                }
                return Ok(Some(engine));
            }
            // Nothing can run yet: no key, no agent, no local model.
            Err(Error::Credential(_)) if cx.config.model.is_none() => {
                chat.say("\nVaruna needs a model or an agent. Pick a way in, or start Ollama and come back.");
                match choose::login(chat, &cx.config, None).await {
                    Ok(Some(_)) => {}
                    Ok(None) => return Ok(None),
                    Err(error) => chat.say(&chat.paint.red(&plain(&error.to_string()))),
                }
            }
            Err(error) => return Err(error),
        }
    }
}

/// Ask whether this folder may run its own things. `false` when the user leaves instead.
async fn ask_trust(chat: &mut Chat, cx: &mut Context) -> Result<bool> {
    let root = visible(&home(cx.workspace.root()));
    let again = match trust::is_outdated(&cx.workspace) {
        true => format!("{OUTDATED}. Look at them first. "),
        false => String::new(),
    };
    let title = format!(
        "Do you trust {root}?\n{again}Claude, Codex and Antigravity only work in a folder you trust. Its own hooks, MCP servers and settings take effect too, also what runs without asking and where your API keys are sent."
    );
    let choices = "y yes   n no, only API and local models work here   esc leaves";
    loop {
        let Some(answer) = chat.ask(&title, choices, false).await else {
            return Ok(false);
        };
        let Some(yes) = yes_or_no(&answer) else {
            continue;
        };
        if yes {
            trust::set_trusted(&cx.workspace, true)?;
            *cx = Context::load(cx.global.clone())?;
        }
        return Ok(true);
    }
}

/// Do not start with an agent that is signed out: the user would only learn it after the first task.
/// `false` when they want to leave.
async fn settle(
    chat: &mut Chat,
    cx: &Context,
    engine: &mut Engine,
    agents: &[(String, bool)],
) -> Result<bool> {
    let Target::Agent(name) = engine.router.main() else {
        return Ok(true);
    };
    let id = name.split(':').next().unwrap_or(name).to_owned();
    let now = name.clone();
    if !cx.trusted {
        let line = format!("\n{} only works in a folder you trust.", plain(&id));
        chat.say(&chat.paint.yellow(&line));
        if let Some(name) = choose::model(chat, cx, &now, None).await? {
            engine.router.set_main(Target::parse(&name)?);
        }
        return Ok(!chat.leaving);
    }
    if agents.iter().any(|(other, ready)| *other == id && *ready) {
        return Ok(true);
    }
    let known = agents.iter().any(|(known, _)| *known == id);
    if known && id == "claude" && account::all().await.len() > 1 {
        let line = "\n  claude's sign-in is gone or ran out, but you have more than one account.";
        chat.say(&chat.paint.yellow(line));
        match choose::claude_account(chat).await {
            Ok(Some(_)) => return Ok(true),
            Ok(None) if chat.leaving => return Ok(false),
            Ok(None) => {}
            Err(error) => chat.say(&chat.paint.red(&format!("  {}", plain(&error.to_string())))),
        }
    }
    let ready = agents.iter().find(|(_, ready)| *ready);
    if let (Some((other, _)), None) = (ready, &cx.config.model) {
        let level = backends::effort::split(&now).1;
        let other = backends::effort::set(other, level);
        engine.router.set_main(Target::Agent(other));
        return Ok(true);
    }
    let how = match known {
        true => "signed in",
        false => "installed",
    };
    let line = format!("\n{} is not {how}. Pick a way in:", plain(&id));
    chat.say(&chat.paint.yellow(&line));
    match choose::login(chat, &cx.config, None).await {
        Ok(Some(source)) if source != id => {
            if let Some(name) = choose::model(chat, cx, &now, Some(&source)).await? {
                engine.router.set_main(Target::parse(&name)?);
                config::remember_model(&name)?;
            }
        }
        Ok(_) => {}
        Err(error) => chat.say(&chat.paint.red(&format!("  {}", plain(&error.to_string())))),
    }
    Ok(!chat.leaving)
}

/// Who is here, each with a light in its colour: on when it can start working.
fn agents_fact(paint: Paint, agents: &[(String, bool)]) -> String {
    let names = agents.iter().map(|(id, ready)| match ready {
        true => format!("{} {id}", paint.agent(id, "●")),
        false => paint.dim(&format!("○ {id} signed out")),
    });
    names.collect::<Vec<_>>().join("  ")
}

/// The last fact is written again once the agents have answered.
fn opening_words(paint: Paint) -> logo::Words {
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

/// The folder, its branch, and whether something in it is not committed.
async fn place(root: &Path) -> Vec<String> {
    let name = root.file_name().unwrap_or(root.as_os_str());
    let mut place = vec![plain(&name.to_string_lossy())];
    let git = async {
        let branch = git::current_branch(root).await?;
        Ok::<_, Error>((branch, git::changed_files(root).await?.len()))
    };
    if let Ok(Ok((branch, changed))) = tokio::time::timeout(GIT_LIMIT, git).await {
        place.push(plain(&branch));
        place.extend((changed > 0).then(|| format!("{changed} changed")));
    }
    place
}

/// Where an earlier session stopped.
fn recall(chat: &mut Chat, cx: &Context, engine: &Engine) -> Result<()> {
    let events = cx.store().read(engine.session.id())?;
    let (question, answer) = last_exchange(&events);
    if let Some(question) = question {
        chat.say(&echo(chat, first_words(&question, 400).as_str()));
    }
    if let Some(answer) = answer {
        let shown = chat.view.reply(&answer);
        chat.say(&shown);
    }
    Ok(())
}

fn last_exchange(events: &[Event]) -> (Option<String>, Option<String>) {
    let last = |kind: &str, wanted: &dyn Fn(&Event) -> bool| {
        let found = events.iter().rev().find(|e| e.kind == kind && wanted(e))?;
        found.payload["text"].as_str().map(String::from)
    };
    (
        last("user_message", &|e| e.payload["source"] == "user"),
        last("assistant_message", &|e| e.payload["text"] != ""),
    )
}

impl Session {
    async fn step(&mut self, chat: &mut Chat, line: &str) -> Result<()> {
        let Some(command) = line.strip_prefix('/') else {
            self.talk(chat, line, Order::Typed(line)).await?;
            return Ok(());
        };
        let (name, rest) = command
            .split_once(char::is_whitespace)
            .unwrap_or((command, ""));
        let rest = rest.trim();
        match name {
            "help" => {
                /// Where the explanations begin.
                const COLUMN: usize = 13;
                let paint = chat.paint;
                for list in [HELP, KEYS] {
                    chat.say("");
                    for (key, what) in list {
                        let key = paint.accent(&format!("{key:<10}"));
                        let line = format!("  {key} {}", paint.dim(what));
                        chat.say(&text::wrap(&line, chat.columns(), COLUMN).join("\n"));
                    }
                }
                chat.say(&paint.dim(TEAM_HELP));
            }
            "model" => {
                let now = self.engine.router.main().label().to_owned();
                let picked = match rest {
                    "" => choose::model(chat, &self.cx, &now, None).await?,
                    name => Some(name.to_owned()),
                };
                if let Some(name) = picked {
                    self.switch(chat, &name).await?;
                }
            }
            "effort" => {
                let now = self.engine.router.main().label().to_owned();
                let picked = match rest {
                    "" => choose::effort(chat, &self.cx, &now).await?,
                    level => Some(self.effort(chat, &now, level).await?),
                };
                if let Some(name) = picked {
                    self.switch(chat, &name).await?;
                }
            }
            "login" => {
                let way = (!rest.is_empty()).then_some(rest);
                if let Some(source) = choose::login(chat, &self.cx.config, way).await? {
                    let now = self.engine.router.main().label().to_owned();
                    let picked = choose::model(chat, &self.cx, &now, Some(&source)).await?;
                    if let Some(name) = picked {
                        self.switch(chat, &name).await?;
                    }
                }
            }
            "mode" => {
                let mode = match rest {
                    "plan" => Mode::Plan,
                    "ask" => Mode::Ask,
                    "accept-edits" | "edits" => Mode::AcceptEdits,
                    _ => return Err(Error::Config("modes: plan, ask, accept-edits".into())),
                };
                self.engine.set_mode(mode);
            }
            "plan" if rest.is_empty() => {
                return Err(Error::Config(
                    "say what to plan: /plan add dark mode".into(),
                ));
            }
            "plan" => self.plan(chat, rest).await?,
            "approve" => self.approve(chat).await?,
            "swarm" => self.swarm(chat, rest).await?,
            "review" => self.review(chat, rest).await?,
            "verify" => {
                let cancel = CancellationToken::new();
                let live = chat.live();
                let work = commands::verify_now(&self.cx, &live, &cancel);
                let result = chat.during(&cancel, work).await;
                chat.say(match result {
                    Status::Passed => "  all checks passed",
                    Status::Failed => "  checks failed",
                    Status::Skipped => "  there is nothing to check here",
                    _ => "  not a clean pass",
                });
            }
            "undo" => {
                let undone = self.engine.undo((!rest.is_empty()).then_some(rest)).await?;
                chat.say(&format!("  {}", plain(&undone.to_string())));
            }
            "resume" | "sessions" => self.resume(chat, rest).await?,
            "new" => {
                let mut global = self.cx.global.clone();
                global.resume = None;
                global.model = Some(self.engine.router.main().label().to_owned());
                self.restart(chat, global).await?;
                chat.say(
                    &chat
                        .paint
                        .dim("  a fresh chat. /resume goes back to an earlier one"),
                );
            }
            "details" => {
                let shown = chat.view.toggle_details();
                chat.say(&shown);
                chat.hint(if chat.view.details {
                    "showing everything"
                } else {
                    "showing the short form"
                });
            }
            "todos" => {
                let todos = self.engine.todos();
                if todos.is_empty() {
                    chat.say("  there is no list now");
                }
                for todo in todos {
                    chat.say(&format!("  [{}] {}", todo.status, plain(&todo.text)));
                }
            }
            "cost" => {
                let session = &self.engine.session;
                let mut line = format!(
                    "  ${} paid by the token. Subscriptions are not counted.",
                    session.total_cost_usd()
                );
                if session.unpriced() > 0 {
                    line += &format!(
                        " {} replies have no known price, so the real cost is higher.",
                        session.unpriced()
                    );
                }
                chat.say(&line);
            }
            _ => {
                let prompt = self.expand(name, rest)?;
                self.talk(chat, line, Order::Written(&prompt)).await?;
            }
        }
        Ok(())
    }

    /// The project's own commands and the installed skills.
    fn expand(&self, name: &str, rest: &str) -> Result<String> {
        if let Some(text) =
            extend::commands::expand(&self.cx.workspace, name, rest, self.cx.trusted)
        {
            return Ok(text);
        }
        if self.engine.skills.get(name).is_none() {
            return Err(Error::Other(format!(
                "there is no /{name}. Type / to see what there is"
            )));
        }
        let body = self.engine.skills.load(name)?;
        Ok(with_skill(name, &body, rest))
    }

    /// One turn. When it cannot even begin, `line` is held, so it must be what the user would type to
    /// get the same again. `false` then.
    async fn talk(&mut self, chat: &mut Chat, line: &str, order: Order<'_>) -> Result<bool> {
        let cancel = CancellationToken::new();
        let outcome = match order {
            Order::Typed(text) => chat.during(&cancel, self.engine.turn(text, &cancel)).await,
            Order::Written(text) => {
                chat.during(&cancel, self.engine.follow(text, &cancel))
                    .await
            }
        };
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                chat.give_back(line);
                // The engine has already shown it as an event.
                if let (true, Target::Agent(name)) = (signed_out(&error), self.engine.router.main())
                {
                    let id = backends::split(name).0.to_owned();
                    if choose::again(chat, &id).await?.is_some() {
                        chat.release();
                        return Ok(false);
                    }
                }
                if let Some(hint) = way_out(&error) {
                    chat.say(&chat.paint.yellow(hint));
                }
                return Ok(false);
            }
        };
        if outcome.stop != Stop::Done {
            chat.hold();
        }
        // Why an agent failed is on screen already.
        if !chat.view.spoke() && outcome.stop != Stop::AgentFailed {
            let shown = chat.view.reply(&outcome.text);
            chat.say(&shown);
        }
        let planning = self.engine.policy.mode == Mode::Plan || self.engine.policy.plan_pending;
        let planned = outcome.stop == Stop::Done && !outcome.text.trim().is_empty();
        if planning && planned {
            self.last_plan = Some(outcome.text.clone());
            chat.hint("/approve carries out this plan");
        }
        if let Some(line) = ending(chat, &self.cx, &outcome) {
            chat.say(&line);
        }
        Ok(true)
    }

    /// Also for the line under the box, which else changes only between messages.
    fn set_mode(&mut self, chat: &mut Chat, mode: Mode) {
        self.engine.set_mode(mode);
        chat.mode = mode;
    }

    async fn plan(&mut self, chat: &mut Chat, task: &str) -> Result<()> {
        let before = self.engine.policy.mode;
        self.set_mode(chat, Mode::Plan);
        let mut task = task.to_owned();
        let agreed = loop {
            let earlier = self.last_plan.take();
            let line = format!("/plan {task}");
            let talked = self.talk(chat, &line, Order::Typed(&task)).await;
            if talked.is_err() || self.last_plan.is_none() || chat.leaving {
                self.last_plan = self.last_plan.take().or(earlier);
                self.set_mode(chat, before);
                return talked.map(drop);
            }
            let answer = chat.ask(
                "Carry out this plan?",
                "y yes   n not now   or type what to change",
                false,
            );
            let Some(answer) = answer.await else {
                break false;
            };
            if let Some(yes) = yes_or_no(&answer) {
                break yes;
            }
            chat.say(&echo(chat, &answer));
            task = answer;
        };
        self.set_mode(chat, before);
        if agreed {
            return self.approve(chat).await;
        }
        chat.say(&chat.paint.dim("  /approve carries it out later"));
        Ok(())
    }

    async fn approve(&mut self, chat: &mut Chat) -> Result<()> {
        let text = self
            .last_plan
            .take()
            .ok_or_else(|| Error::Config("there is no plan yet. Start with /plan <task>".into()))?;
        plan::approve(&self.cx.workspace, &text)?;
        self.engine.policy.plan_pending = false;
        if self.engine.policy.mode == Mode::Plan {
            self.set_mode(chat, Mode::Ask);
        }
        let order = format!("The plan is approved. Carry it out.\n\n{text}");
        if !self.talk(chat, "/approve", Order::Written(&order)).await? {
            self.last_plan = Some(text);
        }
        Ok(())
    }

    async fn swarm(&mut self, chat: &mut Chat, goal: &str) -> Result<()> {
        if goal.is_empty() {
            return Err(Error::Config(
                "say what the swarm should do: /swarm port the tests".into(),
            ));
        }
        commands::require_trust(&self.cx)?;
        let planner = match self.engine.router.main() {
            Target::Agent(name) => backends::split(name).0.to_owned(),
            Target::Model(_) => commands::swarm_planner()?,
        };
        chat.say(
            &chat
                .paint
                .dim(&format!("  {planner} is splitting the goal into tasks")),
        );
        let (cancel, live) = (CancellationToken::new(), chat.live());
        let cx = &self.cx;
        let work = swarm::plan(
            goal,
            &planner,
            &cx.workspace,
            &cx.config,
            live.clone(),
            cancel.clone(),
        );
        let plan = chat.during(&cancel, work).await?;
        chat.say(&commands::plan_text(&plan));
        let title = format!("Start these agents?{}", chat.too_tall());
        let answer = chat.ask(&title, "y yes   n no", false).await;
        if answer.as_deref().and_then(yes_or_no) != Some(true) {
            return Ok(());
        }
        let cancel = CancellationToken::new();
        let work = swarm::run(plan, &cx.workspace, &cx.config, live, cancel.clone());
        let report = chat.during(&cancel, work).await?;
        chat.say(&commands::swarm_text(&report));
        Ok(())
    }

    async fn review(&mut self, chat: &mut Chat, by: &str) -> Result<()> {
        let by = (!by.is_empty()).then(|| by.to_owned());
        let author = self.engine.router.main().label().to_owned();
        let in_charge = [author.clone()];
        let mut used = self.workers();
        if used.is_empty() {
            used = in_charge.to_vec();
        }
        let independent = chat.wait(commands::reviewer(&self.cx, by.clone(), &used));
        let reviewer = match independent.await {
            Ok(reviewer) => reviewer,
            // Everyone has worked on it. Still another vendor than the one in charge.
            Err(Error::Config(_)) if by.is_none() => {
                let other = commands::reviewer(&self.cx, by, &in_charge);
                let reviewer = chat.wait(other).await?;
                let line = format!(
                    "  every agent worked in this chat, {reviewer} too, so this review is not independent"
                );
                chat.say(&chat.paint.yellow(&line));
                reviewer
            }
            Err(error) => return Err(error),
        };
        chat.say(
            &chat
                .paint
                .dim(&format!("  running the checks, then {reviewer} reviews")),
        );
        let (cancel, live) = (CancellationToken::new(), chat.live());
        let work = commands::review_now(&self.cx, &reviewer, None, live, cancel.clone());
        let review = chat.during(&cancel, work).await?;
        if !chat.view.spoke() {
            let shown = chat.view.reply(&review.report);
            chat.say(&shown);
        }
        chat.say(&format!("\n{}", commands::review_notes(&review)));
        let title = format!("Send this to {author} to fix?");
        let answer = chat
            .ask(&title, "y yes   n no   or say what to fix", false)
            .await;
        let wish = match answer {
            None => return Ok(()),
            Some(answer) => match yes_or_no(&answer) {
                Some(false) => return Ok(()),
                Some(true) => String::new(),
                None => format!("\n\nThe user adds: {answer}"),
            },
        };
        // Marked as a report, so it can also be held and sent again without starting whoever it names.
        let order = format!(
            "Another agent, {reviewer}, reviewed the changes. Confirm each point in the code first; fix the real ones and say which are wrong.\n\n{}{wish}",
            untrusted("review", &review.report)
        );
        self.talk(chat, &order, Order::Written(&order)).await?;
        Ok(())
    }

    /// Every agent and model that worked in this chat, also for another one.
    fn workers(&self) -> Vec<String> {
        let events = self.engine.session.events().iter();
        let mut names: Vec<String> = events
            .filter(|e| matches!(e.kind.as_str(), "routing" | "cost_recorded"))
            .filter_map(|e| e.payload["backend"].as_str())
            .flat_map(|names| names.split(" + ").map(String::from))
            .collect();
        names.sort();
        names.dedup();
        names
    }

    async fn resume(&mut self, chat: &mut Chat, id: &str) -> Result<()> {
        let id = if id.is_empty() {
            let now = self.engine.session.id().to_owned();
            let mut sessions = self.cx.store().list()?;
            sessions.retain(|s| s.id != now && !s.unreadable && !s.title.is_empty());
            if sessions.is_empty() {
                return Err(Error::Other("there is no earlier session here".into()));
            }
            let items = sessions.iter().map(|s| {
                let when = s.updated_at.with_timezone(&chrono::Local);
                let note = format!("{}  {}", when.format("%d %b %H:%M"), short(&s.id));
                Item::new(first_words(&s.title, 60), note)
            });
            let menu = Menu::new(items.collect(), 0);
            let title = "earlier sessions   type to search   esc goes back";
            match chat.pick(title, menu).await {
                Some(at) => sessions.swap_remove(at).id,
                None => return Ok(()),
            }
        } else if id == self.engine.session.id() {
            return Err(Error::Other("that is this chat".into()));
        } else {
            id.to_owned()
        };
        let mut global = self.cx.global.clone();
        global.resume = Some(id);
        // The session's own model, not the one this chat was started with.
        global.model = None;
        self.restart(chat, global).await?;
        recall(chat, &self.cx, &self.engine)
    }

    async fn restart(&mut self, chat: &mut Chat, mut global: super::Global) -> Result<()> {
        let mode = self.engine.policy.mode;
        // It was for the start. By now it is part of the model's name, if the user kept it.
        global.effort = None;
        let mut cx = Context::load(global)?;
        // Said no before, or the folder's settings have changed. Leaving the question is no as well.
        if !cx.trusted {
            ask_trust(chat, &mut cx).await?;
        }
        self.engine = chat.wait(cx.engine(chat.live(), chat.approver())).await?;
        chat.view.context = None;
        self.engine.set_mode(mode);
        rename(chat, &self.engine, &cx);
        self.cx = cx;
        self.last_plan = None;
        Ok(())
    }

    async fn effort(&self, chat: &mut Chat, current: &str, level: &str) -> Result<String> {
        let (name, _) = backends::effort::split(current);
        let levels = choose::efforts(chat, &self.cx, name).await?;
        if levels.iter().any(|l| l == level) {
            return Ok(backends::effort::set(name, Some(level)));
        }
        Err(Error::Config(format!(
            "{name} takes: {}",
            levels.join(", ")
        )))
    }

    /// Use another model from now on, and next time too.
    async fn switch(&mut self, chat: &mut Chat, name: &str) -> Result<()> {
        let target = Target::parse(name)?;
        // Fail now, not on the next message.
        match &target {
            Target::Model(spec) => {
                backends::model(spec, &self.cx.config).await?;
                self.on_this_computer(spec).await?;
            }
            Target::Agent(name) => installed(backends::split(name).0).map(drop)?,
        }
        self.cx.config.model = Some(name.to_owned());
        self.engine.router.set_main(target);
        chat.view.context = None;
        config::remember_model(name)?;
        chat.hint(&format!("now using {name}"));
        if let Some(line) = set_elsewhere(&self.cx) {
            chat.say(&chat.paint.dim(&line));
        }
        Ok(())
    }

    /// A name for Ollama can be anything, and is wrong only when it is used.
    async fn on_this_computer(&self, spec: &str) -> Result<()> {
        let (name, _) = backends::effort::split(spec);
        if !name.starts_with("ollama/") {
            return Ok(());
        }
        let known = backends::choices::models("ollama", &self.cx.config).await;
        if known.iter().any(|choice| choice.name == name) {
            return Ok(());
        }
        let names: Vec<String> = known.into_iter().map(|choice| choice.name).collect();
        Err(Error::Other(match names.is_empty() {
            true => "Ollama is not running here, or has no model that can use tools".into(),
            false => format!(
                "Ollama has no such model with tools. It has {}",
                names.join(", ")
            ),
        }))
    }

    fn next_mode(&mut self) {
        self.engine.set_mode(match self.engine.policy.mode {
            Mode::Ask => Mode::AcceptEdits,
            Mode::AcceptEdits => Mode::Plan,
            Mode::Plan => Mode::Ask,
        });
    }

    fn trouble(&self, chat: &mut Chat, line: &str, error: &Error) {
        let text = match error {
            Error::Cancelled => return chat.say(&chat.paint.yellow("  stopped")),
            // A slip in a command is not a broken settings file.
            Error::Config(text) | Error::Credential(text) => text.clone(),
            other => other.to_string(),
        };
        chat.say(&chat.paint.red(&format!("  {}", plain(&text))));
        if let Some(hint) = way_out(error).filter(|_| !line.starts_with("/login")) {
            chat.say(&chat.paint.yellow(hint));
        }
    }
}

/// Text for a turn, and whose words they are.
enum Order<'a> {
    /// The user's. A name with `@` starts that agent.
    Typed(&'a str),
    /// A skill, a plan or a report. A name in it is only text.
    Written(&'a str),
}

/// A setting that decides again at the next start, whatever was picked now.
fn set_elsewhere(cx: &Context) -> Option<String> {
    let source = cx.provenance.get("model")?;
    let picked = ["default", "the model you picked last", "command line"];
    (!picked.contains(&source.as_str())).then(|| {
        format!(
            "  only for now: {source} sets the model for the next start, so change it there too"
        )
    })
}

fn signed_out(error: &Error) -> bool {
    match error {
        Error::Credential(_) => true,
        Error::Backend { kind, .. } => *kind == BackendErrorKind::Auth,
        _ => false,
    }
}

fn way_out(error: &Error) -> Option<&'static str> {
    if matches!(error, Error::Trust(_)) {
        return Some("  /new asks about this folder again");
    }
    let said = error.to_string().contains("/login");
    (signed_out(error) && !said).then_some("  /login signs in, then send the message again")
}

/// One line on what the turn did, or nothing when it only talked.
fn ending(chat: &Chat, cx: &Context, outcome: &TurnOutcome) -> Option<String> {
    let paint = chat.paint;
    let mut parts = Vec::new();
    let changed = &outcome.changed;
    if !changed.is_empty() {
        let names = changed.iter().take(4);
        let names = names.map(|p| cx.workspace.relative(p).display().to_string());
        let mut names = names.collect::<Vec<_>>().join(", ");
        if changed.len() > 4 {
            names += &format!(" and {} more", changed.len() - 4);
        }
        parts.push(plain(&names));
        parts.push(match outcome.checks {
            _ if outcome.stop == Stop::VerifyFailed => String::new(),
            Status::Passed => paint.green("checks passed"),
            Status::Failed => paint.red("checks failed"),
            Status::Skipped => paint.yellow("nothing checked it"),
            _ => paint.yellow("not fully checked"),
        });
    }
    parts.push(match outcome.stop {
        Stop::Done => String::new(),
        Stop::VerifyFailed => {
            paint.red("checks still fail. Say what to try, or pick a stronger one with /model")
        }
        Stop::StepLimit => paint.yellow("stopped at the step limit. Say go on to continue"),
        Stop::Budget => paint.yellow("stopped at the spending limit for one task"),
        Stop::Refused => {
            paint.yellow("the model declined. Say it differently, or pick another with /model")
        }
        Stop::CutOff => paint.yellow("the reply was cut off. Say go on to continue"),
        Stop::NoProgress => {
            paint.yellow("stopped, it was going round in circles. Say what to do differently")
        }
        // The reason stands right above.
        Stop::AgentFailed => String::new(),
        Stop::Cancelled => paint.yellow("stopped"),
    });
    if !changed.is_empty() {
        parts.push(paint.dim("/undo puts them back"));
    }
    parts.retain(|part| !part.is_empty());
    (!parts.is_empty()).then(|| format!("\n  {}", parts.join("  ")))
}

fn echo(chat: &Chat, message: &str) -> String {
    // The screen keeps the last column free, and the band as much on its right as on its left.
    let wide = chat.columns().saturating_sub(1);
    let message = plain(message);
    let rows = message
        .lines()
        .flat_map(|line| text::wrap(line, wide.saturating_sub(4), 0));
    let rows = rows.enumerate().map(|(n, row)| match n {
        0 => format!("❯ {row}"),
        _ => format!("  {row}"),
    });
    let rows: Vec<String> = rows.collect();
    format!("\n{}\n", chat.paint.band(&rows, wide).join("\n"))
}

/// Who is in charge, and with which account when there are several.
fn who(paint: Paint, engine: &Engine) -> Vec<String> {
    let name = engine.router.main().label();
    let home = account::current();
    let account = name.starts_with("claude") && home != account::Home::Default;
    let account = account.then(|| paint.dim(&plain(&home.name())));
    [paint.agent(name, name)]
        .into_iter()
        .chain(account)
        .collect()
}

fn cost(engine: &Engine) -> String {
    let main = engine.router.main();
    let spent = engine.session.total_cost_usd();
    let paid = !spent.trim_matches(['0', '.', '+']).is_empty();
    // Who pays for a model is known from its last reply: one provider can have a plan and a key.
    let last = engine.session.events().iter().rev();
    let last = last.filter(|e| e.kind == "cost_recorded" && e.payload["backend"] == main.label());
    let billing = last.map(|e| e.payload["billing"].as_str().unwrap_or_default());
    let billing = billing.clone().next().unwrap_or_default();
    let subscription = matches!(main, Target::Agent(_)) || billing == "subscription";
    let least = if engine.session.unpriced() > 0 && paid {
        "at least "
    } else {
        ""
    };
    match (paid, subscription) {
        (true, true) => format!("{least}${spent} + subscription"),
        (true, false) => format!("{least}${spent}"),
        (false, true) => "subscription".into(),
        (false, false) if billing == "local" => "free, on this computer".into(),
        (false, false) if !billing.is_empty() => "paid by the token".into(),
        (false, false) => String::new(),
    }
}

fn home(path: &Path) -> String {
    let short = dirs::home_dir().and_then(|home| {
        let rest = path.strip_prefix(home).ok()?;
        Some(format!("~/{}", slashed(rest)))
    });
    short.unwrap_or_else(|| path.display().to_string())
}

/// What `/` and `@` complete to.
fn names(engine: &Engine, cx: &Context) -> Vec<Item> {
    let mut names: Vec<Item> = HELP
        .iter()
        .map(|(name, what)| Item::new(*name, *what))
        .collect();
    for (name, what) in extend::commands::list(&cx.workspace, cx.trusted) {
        names.push(Item::new(format!("/{name}"), first_words(&what, 60)));
    }
    for skill in &engine.skills.skills {
        let what = first_words(&skill.description, 60);
        names.push(Item::new(format!("/{}", skill.name), what));
    }
    for agent in backends::agents().iter().filter(|a| a.available()) {
        names.push(Item::new(format!("@{}", agent.id()), "agent"));
    }
    names
}

/// Names again, with those that took long to find kept.
fn rename(chat: &mut Chat, engine: &Engine, cx: &Context) {
    let late = |name: &Item| name.note == FILE || name.label.starts_with(CLAUDE);
    chat.names.retain(late);
    chat.names.splice(..0, names(engine, cx));
}

const FILE: &str = "file";
const CLAUDE: &str = "@claude:";

/// Claude's models and the project's files, which the chat does not wait for.
async fn late_names(root: PathBuf, config: Config) -> Vec<Item> {
    let files = tokio::task::spawn_blocking(move || files(&root));
    let models = async {
        match backends::agent("claude").is_some_and(|agent| agent.available()) {
            true => backends::choices::models("claude", &config).await,
            false => Vec::new(),
        }
    };
    let (files, models) = tokio::join!(files, models);
    let models = models
        .into_iter()
        .map(|m| (format!("@{}", m.name), m.title));
    models
        .filter(|(name, _)| name.starts_with(CLAUDE))
        .map(|(name, title)| Item::new(name, title))
        .chain(files.unwrap_or_default())
        .collect()
}

fn files(root: &Path) -> Vec<Item> {
    let found = ignore::WalkBuilder::new(root).build().flatten();
    found
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .filter_map(|entry| Some(slashed(entry.path().strip_prefix(root).ok()?)))
        .take(MAX_FILES)
        .map(|path| Item::new(format!("@{}", plain(&path)), FILE))
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_resumed_chat_shows_where_it_stopped() {
        let event = |kind: &str, payload| Event {
            schema_version: 1,
            event_id: String::new(),
            session_id: String::new(),
            sequence: 0,
            recorded_at: chrono::Utc::now(),
            kind: kind.into(),
            payload,
        };
        let events = [
            event("user_message", json!({"text": "first", "source": "user"})),
            event("assistant_message", json!({"text": "one"})),
            event("user_message", json!({"text": "second", "source": "user"})),
            event("assistant_message", json!({"text": "two"})),
            event(
                "user_message",
                json!({"text": "checks failed", "source": "verify"}),
            ),
            event("assistant_message", json!({"text": ""})),
        ];
        let (question, answer) = last_exchange(&events);
        assert_eq!(question.as_deref(), Some("second"));
        assert_eq!(answer.as_deref(), Some("two"));
    }

    #[test]
    fn only_a_sign_in_problem_points_at_login() {
        let auth = Error::backend("x", BackendErrorKind::Auth, "no");
        let busy = Error::backend("x", BackendErrorKind::Transport, "no");
        assert!(way_out(&auth).is_some());
        assert!(way_out(&busy).is_none());
    }
}
