//! The interactive session: what each message and command does.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::background;
use super::chat::{Chat, Did};
use super::commands::{self, ending, first_words, short};
use super::complete;
use super::consent::{self, Why};
use super::input::SHELL;
use super::line::Line;
use super::menu::{Item, Menu};
use super::panel::{Choice, Panel, Reply};
use super::recall::recall;
use super::start::{open, opening_words};
use super::ui::{Format, Paint, plain};
use super::window::Opening;
use super::{Context, back, choose, login, newer};
use crate::backends::agent::account;
use crate::config::{self, Config, Mode};
use crate::engine::prompt::with_skill;
use crate::engine::router::Target;
use crate::engine::{Client, Compacted, Engine, SUMMARY, Starts, Stop, in_a_line, installed};
use crate::session::back::{Now, WENT_BACK};
use crate::session::{Event, Origin};
use crate::vcs::{forge::untrusted, git};
use crate::verify::{Ladder, Status};
use crate::{Error, Result, backends, extend, swarm};

pub(super) const HELP: &[(&str, &str)] = &[
    ("/model", "pick who answers and how hard it thinks"),
    ("/effort", "only how hard it thinks"),
    (
        "/login",
        "another way in: an agent, an account, a key, a free model",
    ),
    ("/review", "another vendor's agent reviews the changes"),
    (
        "/undo",
        "take the last message back, and what it did to the files",
    ),
    ("/redo", "cancel that, until something new is sent"),
    (
        "/back",
        "the same for an earlier message, picked from a list",
    ),
    (
        "/compact",
        "shorten what the model has to read, with your words on what to keep",
    ),
    ("/verify", "run every check"),
    ("/plan", "plan first, change nothing: /plan add dark mode"),
    ("/approve", "carry out the last plan"),
    (
        "/permissions",
        "what you always allow here, and how to remove it",
    ),
    (
        "/swarm",
        "split one goal across agents: /swarm port the tests",
    ),
    (
        "/background",
        "what runs in the background, and how to end it",
    ),
    (
        "/btw",
        "ask about the chat without adding to it, also during work",
    ),
    (
        "/editor",
        "write the message in your own editor, $VISUAL or $EDITOR",
    ),
    ("/new", "start a fresh chat"),
    ("/resume", "go on with an earlier chat"),
    ("/cost", "what this chat has cost"),
    ("/help", "this list, and the keys"),
    ("/exit", "leave, like ctrl-d"),
];
/// Longer than this and the box does without the branch.
const GIT_LIMIT: Duration = Duration::from_millis(300);
const KEYS: &[(&str, &str)] = &[
    (
        "enter",
        "sends. A model that works reads it at its next step. Alone: the first that waits goes there",
    ),
    (
        "ctrl-x enter",
        "while something runs: sends it when that is done",
    ),
    (
        "!",
        "in an empty box: a command of your own, !git status. The model reads what it prints",
    ),
    ("ctrl-x e", "opens your editor with what is in the box"),
    ("up", "takes back the last message that waits"),
    (
        "ctrl-p",
        "finds everything that can be done here by its name",
    ),
    ("shift-tab", "asks first, edits freely, or plan only"),
    ("esc", "stop"),
    ("ctrl-o", "thinking and whole outputs"),
    ("ctrl-t", "opens and folds the list of tasks"),
    ("alt-enter", "new line"),
    (
        "ctrl-v",
        "pastes what you copied, also a picture. So does alt-v",
    ),
    (
        "@shot.png",
        "sends a picture or a PDF along, and so does dropping one here. A click on it opens it",
    ),
    (
        "pgup pgdn",
        "back and forth in the conversation, end goes back down",
    ),
    (
        "down",
        "opens an agent of a team, left and right go to the others",
    ),
    (
        "mouse",
        "the wheel scrolls, dragging copies, shift and drag selects as the terminal does",
    ),
];
const TEAM_HELP: &str = "
  @claude fix X @codex test Y   gives work to several at once, also @claude:opus:high

  claude, codex and agy are agents: they do a whole task alone and Varuna checks the result.
  openai/... and ollama/... are models: Varuna runs every step and checks every edit.";

/// Everything one chat keeps between messages.
struct Session {
    cx: Context,
    engine: Engine,
    last_plan: Option<String>,
    /// Set by a message that cannot go on before the folder is trusted.
    need: Option<Need>,
    /// The user was asked about running the project's checks.
    asked_checks: bool,
    /// The last turn was stopped or failed, so the next one is for the user to begin.
    stopped: bool,
}

/// Something that waits for trust in this folder.
struct Need {
    why: Why,
    /// What to do after a yes: a command, or a message again.
    then: Option<String>,
    after_no: AfterNo,
}

enum AfterNo {
    /// Give the words back, or they would be lost.
    Hold,
    Forget,
    /// Do it all the same, as far as it goes without trust.
    GoOn,
}

impl Need {
    /// Words for an agent.
    fn task(name: &str, line: &str) -> Self {
        Self {
            why: Why::agent(name),
            then: Some(line.into()),
            after_no: AfterNo::Hold,
        }
    }

    /// Nothing but the trust, for files that are not those the user trusted, or after a yes in a question.
    /// What was going on is not done again without the user, since it may be half done.
    fn trust() -> Self {
        Self {
            why: Why::Files,
            then: None,
            after_no: AfterNo::Forget,
        }
    }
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
    let done = sign_in(&mut chat, &cx, way).await;
    // The window goes with the chat, and everything it said goes with the window.
    let said = chat.said();
    chat.parting = Some(said.trim_end().into()).filter(|said: &String| !said.is_empty());
    done.map(|()| ExitCode::SUCCESS)
}

async fn sign_in(chat: &mut Chat, cx: &Context, way: Option<&str>) -> Result<()> {
    let Some(ready) = login::login(chat, &cx.config, way, "esc leaves").await? else {
        return Ok(());
    };
    let now = cx.config.model.clone().unwrap_or_default();
    if let Some(name) = choose::after_login(chat, cx, &now, ready).await? {
        config::remember_model(&name)?;
        let line = match set_elsewhere(cx) {
            Some(line) => chat.paint.yellow(&line),
            None => format!("  varuna now uses {}", plain(&name)),
        };
        chat.say(&line);
    }
    Ok(())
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
    if cx.global.resume.is_some() {
        recall(&mut chat, &engine);
        if cx.global.model.is_some() {
            // Another model may have more room, or less.
            chat.view.context = None;
        }
    }
    chat.names = names(&engine, &cx);
    let mut session = Session {
        cx,
        last_plan: engine.open_plan(),
        engine,
        need: None,
        asked_checks: false,
        stopped: false,
    };
    // A message that goes on after a question, and is on screen already.
    let mut again: Option<String> = None;
    let root = session.cx.workspace.root().to_path_buf();
    let mut late = Some(tokio::spawn(late_names(session.cx.config.clone())));
    let look = move || {
        let root = root.clone();
        tokio::task::spawn_blocking(move || complete::files(&root))
    };
    let mut files = Some(look());
    let mut here = place(session.cx.workspace.root()).await;
    let config = session.cx.config.clone();
    let mut newer = Some(tokio::spawn(async move { newer::notice(&config).await }));

    while !chat.leaving {
        if account != account::current() {
            account = account::current();
            session.engine.rescan_skills();
            rename(&mut chat, &session.engine, &session.cx);
        }
        chat.mode = session.engine.policy.mode();
        chat.cost = cost(&session.engine);
        chat.gate = Some(session.engine.gate());
        chat.commands = Some(session.engine.commands().clone());
        session.engine.files = chat.input.files.clone();
        chat.aside = Some(session.engine.aside());
        // What a side question has cost. Without room to write that down, nothing else can be written either,
        // and the next message says so.
        let _ = session.engine.settle();
        let paint = chat.paint;
        chat.status = who(paint, &session.engine);
        chat.status.extend(here.iter().map(|fact| paint.dim(fact)));
        let is_new = again.is_none();
        let message = match again.take().or_else(|| chat.waiting()) {
            Some(message) => Some(message),
            None => tokio::select! {
                did = chat.next() => match did {
                    Did::Sent(message) => Some(message),
                    Did::Leave => break,
                    Did::Edit(words) => {
                        chat.write_in_editor(words).await;
                        continue;
                    }
                    Did::NextMode => {
                        session.engine.set_mode(session.engine.policy.mode().next());
                        continue;
                    }
                    _ => continue,
                },
                found = async { late.as_mut().expect("checked").await }, if late.is_some() => {
                    late = None;
                    chat.names.extend(found.unwrap_or_default());
                    continue;
                }
                () = session.engine.commands().news() => None,
                line = async { newer.as_mut().expect("checked").await }, if newer.is_some() => {
                    newer = None;
                    if let Ok(Some(line)) = line {
                        chat.say(&chat.paint.dim(&line));
                    }
                    continue;
                }
                found = async { files.as_mut().expect("checked").await }, if files.is_some() => {
                    files = None;
                    chat.files = found.unwrap_or_default();
                    continue;
                }
            },
        };
        if matches!(message.as_deref(), Some("/exit" | "/quit")) {
            break;
        }
        if message
            .as_deref()
            .is_some_and(|message| chat.ask_beside(message))
        {
            continue;
        }
        // A command shows itself.
        if let Some(message) = message.as_ref().filter(|_| is_new)
            && !message.starts_with(SHELL)
        {
            chat.echo(message);
        }
        // A failed command or turn is shown and the session goes on.
        let done = match &message {
            Some(message) => session.step(&mut chat, message).await,
            None => session.go_on(&mut chat).await,
        };
        if let Err(error) = done {
            session.trouble(&mut chat, message.as_deref().unwrap_or_default(), &error);
        }
        let trusted = std::mem::take(&mut chat.trusted);
        let need = session.need.take().or_else(|| trusted.then(Need::trust));
        if let Some(need) = need.filter(|_| !chat.leaving) {
            (session, again) = session.ask_for(&mut chat, need).await?;
            if trusted && session.cx.trusted {
                let text =
                    "  this folder is trusted from here on, so its settings and checks count";
                chat.say(&chat.paint.dim(text));
            }
        }
        if again.is_none() {
            chat.tell_the_end();
        }
        let said = |event: &Event| event.kind == "user_message";
        let begun = session.engine.session.events().iter().any(said);
        chat.parting = begun.then(|| session.way_back(chat.paint));
        here = place(session.cx.workspace.root()).await;
        // There may be new ones now.
        files.get_or_insert_with(&look);
    }
    let ended = session.engine.end_commands().await;
    if !ended.is_empty() {
        let ended = chat
            .paint
            .dim(&format!("ended with the chat: {}", list(&ended)));
        let parting = chat.parting.take().map(|line| format!("\n{line}"));
        chat.parting = Some(ended + &parting.unwrap_or_default());
    }
    Ok(ExitCode::SUCCESS)
}

/// Commands in the background, for one line.
fn list(commands: &[String]) -> String {
    let each = commands
        .iter()
        .map(|command| format!("`{}`", plain(&in_a_line(command))));
    each.collect::<Vec<_>>().join(", ")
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

/// How many messages of the user are in these events.
fn written(events: &[Event]) -> usize {
    let written = |e: &&Event| e.kind == "user_message" && e.payload["source"] == "user";
    events.iter().filter(written).count()
}

/// Every agent and model that worked in this chat, also for another one.
fn workers(events: &[Event]) -> Vec<String> {
    // Work that was taken back in the chat only can still be in the files.
    let stays = events.iter().any(|e| {
        let left = e.payload["left"].as_array();
        e.kind == WENT_BACK
            && (e.payload["with_files"] == false || left.is_some_and(|left| !left.is_empty()))
    });
    let events = match stays {
        true => events.iter().collect(),
        false => Now::of(events).events,
    };
    let mut names: Vec<String> = events
        .into_iter()
        .filter(|e| matches!(e.kind.as_str(), "routing" | "cost_recorded"))
        .filter_map(|e| e.payload["backend"].as_str())
        .flat_map(|names| names.split(" + ").map(String::from))
        .collect();
    names.sort();
    names.dedup();
    names
}

impl Session {
    /// How to go on with this chat after leaving it.
    fn way_back(&self, paint: Paint) -> String {
        let id = self.engine.session.id();
        let there = self.cx.global.dir.as_ref();
        let there = there.map(|dir| format!("-C '{}' ", dir.display()));
        let command = format!("varuna {}--resume {id}", there.unwrap_or_default());
        format!("{} {}", paint.dim("go on with this chat:"), plain(&command))
    }

    async fn step(&mut self, chat: &mut Chat, line: &str) -> Result<()> {
        self.engine.settle()?;
        if let Some(command) = line.strip_prefix(SHELL) {
            let cancel = CancellationToken::new();
            let work = self.engine.run_own(command, &cancel);
            return chat.during(&cancel, work).await;
        }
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
                /// Below the key, where the explanations go on.
                const COLUMN: &str = "               ";
                let paint = chat.paint;
                for list in [HELP, KEYS] {
                    chat.say("");
                    for (key, what) in list {
                        let key = paint.accent(&format!("{key:<12}"));
                        let line = Line::words(paint.dim(what));
                        chat.show(vec![line.behind(&format!("  {key} "), COLUMN)]);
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
                if let Some(ready) =
                    login::login(chat, &self.cx.config, way, "esc goes back").await?
                {
                    let now = self.engine.router.main().label().to_owned();
                    let picked = choose::after_login(chat, &self.cx, &now, ready).await?;
                    if let Some(name) = picked {
                        self.switch(chat, &name).await?;
                    }
                }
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
            "verify" if self.checks_need_trust(&[]) => {
                self.need = Some(Need {
                    why: Why::Checks,
                    then: Some(line.into()),
                    after_no: AfterNo::GoOn,
                });
            }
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
                back::undo(chat, &mut self.engine, rest).await?;
                self.last_plan = self.engine.open_plan();
                let running = self.engine.commands().running();
                if !running.is_empty() {
                    let running: Vec<String> = running.into_iter().map(|(_, it)| it).collect();
                    let line = format!("  still running: {}", list(&running));
                    chat.say(&chat.paint.dim(&line));
                }
            }
            "redo" => {
                back::redo(chat, &mut self.engine).await?;
                self.last_plan = self.engine.open_plan();
            }
            "back" => {
                back::pick(chat, &mut self.engine).await?;
                self.last_plan = self.engine.open_plan();
            }
            "compact" => {
                let cancel = CancellationToken::new();
                let work = self.engine.compact(rest, &cancel);
                match chat.during(&cancel, work).await? {
                    // The engine says so itself, with what it cost.
                    Compacted::Done => {}
                    Compacted::Nothing => chat.say("  There is nothing to shorten yet."),
                    Compacted::Alone(agent) => chat.say(&format!(
                        "  {agent} keeps this conversation on its own side, and decides itself when to shorten it."
                    )),
                }
            }
            "permissions" => chat.say(&commands::permissions(&self.engine.gate(), rest)?),
            "resume" | "sessions" => self.resume(chat, rest).await?,
            "new" => {
                let mut global = self.cx.global.clone();
                global.resume = None;
                global.model = Some(self.engine.router.main().label().to_owned());
                let ended = self.restart(chat, global).await?;
                chat.clear();
                let mut words = opening_words(chat.paint);
                words.tip = chat
                    .paint
                    .dim("a fresh chat. /resume goes back to an earlier one");
                chat.opening = Some(Opening::new(words));
                if let Some(line) = ended {
                    chat.say(&chat.paint.dim(&line));
                }
            }
            "background" => {
                if background::look(chat, self.engine.commands()).await {
                    // The user has ended it, so nothing has to begin for that.
                    self.engine.hear_commands().await?;
                }
            }
            "cost" => {
                let session = &self.engine.session;
                let mut line = format!(
                    "  ${} paid by the token. Subscriptions are not counted.",
                    session.total_cost_usd()
                );
                if let Some(cost) = session.cost_of(SUMMARY) {
                    line += &format!(" ${cost} of it was for shortening the conversation.");
                }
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

    /// A command in the background has ended.
    async fn go_on(&mut self, chat: &mut Chat) -> Result<()> {
        if self.stopped || !self.engine.may_go_on() {
            return self.engine.hear_commands().await;
        }
        self.talk(chat, "", Order::Background).await.map(drop)
    }

    /// One turn. When it cannot even begin, `line` is held, so it must be what the user would type to
    /// get the same again. `false` then.
    async fn talk(&mut self, chat: &mut Chat, line: &str, order: Order<'_>) -> Result<bool> {
        let starts = match &order {
            Order::Typed(text) => self.engine.starts(text).await,
            Order::Written(_) | Order::Background => self.engine.leader(),
        };
        let agent = match &starts {
            Starts::Nobody => None,
            Starts::One(name) => Some(name.as_str()),
            // The message says which.
            Starts::Several => Some("An agent"),
        };
        if let Some(name) = agent.filter(|_| !self.cx.trusted) {
            self.need = Some(Need::task(name, line));
            return Ok(false);
        }
        let cancel = CancellationToken::new();
        self.engine.pending = chat.pending.clone();
        // Before the turn, which a second ctrl-c or a crash can end at any time.
        chat.parting = Some(self.way_back(chat.paint));
        let begun = self.engine.session.events().len();
        chat.begin_turn(begun);
        self.stopped = true;
        if !line.is_empty() {
            self.engine.typed(line);
        }
        let planning = self.engine.policy.only_reads();
        let outcome = match order {
            Order::Background => chat.during(&cancel, self.engine.go_on(&cancel)).await,
            Order::Typed(text) => chat.during(&cancel, self.engine.turn(text, &cancel)).await,
            Order::Written(text) => {
                chat.during(&cancel, self.engine.follow(text, &cancel))
                    .await
            }
        };
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                if !line.is_empty() {
                    chat.give_back(line);
                }
                chat.cut_short();
                // The engine has already shown it as an event.
                if let (true, Starts::One(name)) = (login::is_refused(&error), &starts) {
                    let id = backends::split(name).0;
                    chat.tell("You have to sign in again.");
                    if login::again(chat, id).await?.is_some() {
                        chat.release();
                        return Ok(false);
                    }
                }
                if matches!(error, Error::Trust(_)) {
                    self.need = Some(Need::trust());
                }
                if let Some(hint) = way_out(&error) {
                    chat.say(&chat.paint.yellow(hint));
                }
                return Ok(false);
            }
        };
        self.stopped = outcome.stop != Stop::Done;
        if self.stopped {
            chat.hold();
            chat.cut_short();
        }
        // Why an agent failed is on screen already.
        if !chat.view.spoke() && outcome.stop != Stop::AgentFailed {
            chat.answer(&outcome.text);
        }
        let planning = planning && self.engine.policy.only_reads();
        let planned = outcome.stop == Stop::Done && !outcome.text.trim().is_empty();
        if planning && planned {
            self.last_plan = Some(outcome.text.clone());
            chat.hint("/approve carries out this plan");
        }
        let turn = self.engine.session.events().get(begun..);
        let written = written(turn.unwrap_or_default());
        let unchecked = chat.view.unchecked();
        let line = ending(
            chat.paint,
            &self.cx.workspace,
            &outcome,
            Some(written),
            unchecked,
        );
        if let Some(line) = line {
            chat.say(&line);
        }
        let changed = &outcome.changed;
        if outcome.stop == Stop::Done && !changed.is_empty() && self.checks_need_trust(changed) {
            self.need = Some(Need {
                why: Why::Checks,
                then: Some("/verify".into()),
                after_no: AfterNo::Forget,
            });
        }
        Ok(true)
    }

    /// Whether this project has checks that only trust would let run, and the user can still be asked.
    fn checks_need_trust(&self, changed: &[PathBuf]) -> bool {
        let ladder = || Ladder::new(self.cx.workspace.clone(), self.cx.config.verify.clone());
        !self.cx.trusted && !self.asked_checks && ladder().has_programs(changed)
    }

    /// Ask for the trust that something waits for. Returns the session, which a yes opens again, and
    /// what to do next.
    async fn ask_for(mut self, chat: &mut Chat, need: Need) -> Result<(Self, Option<String>)> {
        self.asked_checks |= need.why == Why::Checks;
        let trusted = match consent::ask(chat, &self.cx, &need.why).await {
            Ok(trusted) => trusted,
            Err(error) => {
                self.trouble(chat, "", &error);
                None
            }
        };
        let Some(trusted) = trusted else {
            let then = match (need.after_no, need.then) {
                (AfterNo::GoOn, then) => then,
                (AfterNo::Hold, Some(line)) => {
                    chat.give_back(&line);
                    let hint = "  /model picks somebody who works here without that";
                    chat.say(&chat.paint.yellow(hint));
                    None
                }
                _ => None,
            };
            return Ok((self, then));
        };
        self.engine = consent::reopen(chat, &mut self.cx, trusted, self.engine).await?;
        rename(chat, &self.engine, &self.cx);
        Ok((self, need.then))
    }

    /// Also for the line under the box, which else changes only between messages.
    fn set_mode(&mut self, chat: &mut Chat, mode: Mode) {
        self.engine.set_mode(mode);
        chat.mode = mode;
    }

    async fn plan(&mut self, chat: &mut Chat, task: &str) -> Result<()> {
        let before = self.engine.policy.mode();
        self.set_mode(chat, Mode::Plan);
        let mut task = task.to_owned();
        let agreed = loop {
            let earlier = self.last_plan.take();
            let line = format!("/plan {task}");
            let talked = self.talk(chat, &line, Order::Typed(&task)).await;
            if talked.is_err() || self.last_plan.is_none() || chat.leaving {
                self.last_plan = self.last_plan.take().or(earlier);
                self.stop_planning(chat, before);
                return talked.map(drop);
            }
            let choices = vec![
                Choice::new("Carry it out", "y yes"),
                Choice::new("Not now", "n no"),
                Choice::new("Change it", "c change").say("what should be different?"),
            ];
            match chat.ask(Panel::new("Carry out this plan?", choices)).await {
                Some(Reply::Said(wish)) => {
                    chat.echo(&wish);
                    task = wish;
                }
                answer => break answer == Some(Reply::Picked(0)),
            }
        };
        self.stop_planning(chat, before);
        if agreed {
            return self.approve(chat).await;
        }
        chat.say(&chat.paint.dim("  /approve carries it out later"));
        Ok(())
    }

    /// The mode from before the plan again, unless the user has picked another one meanwhile.
    fn stop_planning(&mut self, chat: &mut Chat, before: Mode) {
        if self.engine.policy.mode() == Mode::Plan {
            self.set_mode(chat, before);
        }
    }

    async fn approve(&mut self, chat: &mut Chat) -> Result<()> {
        let text = self
            .last_plan
            .take()
            .ok_or_else(|| Error::Config("there is no plan yet. Start with /plan <task>".into()))?;
        self.engine.approve_plan(&text)?;
        if self.engine.policy.mode() == Mode::Plan {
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
        let planner = match self.engine.router.main() {
            Target::Agent(name) => backends::split(name).0.to_owned(),
            Target::Model(_) => commands::swarm_planner(&self.cx.config.permissions.deny)?,
        };
        if !self.cx.trusted {
            self.need = Some(Need::task(&planner, &format!("/swarm {goal}")));
            return Ok(());
        }
        chat.say(
            &chat
                .paint
                .dim(&format!("  {planner} is splitting the goal into tasks")),
        );
        let (cancel, live) = (CancellationToken::new(), chat.live());
        let cx = &self.cx;
        let goal = self.engine.with_files(goal)?;
        let work = swarm::plan(
            &goal,
            &planner,
            &cx.workspace,
            &cx.config,
            live.clone(),
            cancel.clone(),
        );
        let plan = chat.during(&cancel, work).await?;
        let text = async { Ok(commands::plan_text(&plan).await) };
        let text = chat.wait(text).await?;
        let choices = vec![
            Choice::new("Start them", "y yes"),
            Choice::new("No", "n no"),
        ];
        let panel = Panel::new("Start these agents?", choices);
        let panel = panel.about(text.trim_matches('\n').lines().map(Line::said).collect());
        let answer = chat.ask(panel).await;
        // It stays to be read while they work.
        chat.say(&text);
        if answer != Some(Reply::Picked(0)) {
            chat.say(&chat.paint.dim("  nothing was started"));
            return Ok(());
        }
        let cancel = CancellationToken::new();
        let agents = self.engine.agents();
        let work = swarm::run(
            plan,
            &cx.workspace,
            &cx.config,
            agents,
            live,
            cancel.clone(),
        );
        let report = chat.during(&cancel, work).await?;
        chat.say(&commands::swarm_text(&report));
        Ok(())
    }

    async fn review(&mut self, chat: &mut Chat, by: &str) -> Result<()> {
        if !self.cx.trusted {
            self.need = Some(Need {
                after_no: AfterNo::Forget,
                ..Need::task("An agent", format!("/review {by}").trim_end())
            });
            return Ok(());
        }
        let by = (!by.is_empty()).then(|| by.to_owned());
        let author = self.engine.router.main().label().to_owned();
        let in_charge = [author.clone()];
        let mut used = workers(self.engine.session.events());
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
            chat.answer(&review.report);
        }
        chat.say(&format!("\n{}", commands::review_notes(&review)));
        let choices = vec![
            Choice::new("Send it", "y yes"),
            Choice::new("No", "n no"),
            Choice::new("Say what to fix", "s say").say("what should be fixed?"),
        ];
        let title = format!("Send this to {} to fix?", plain(&author));
        let wish = match chat.ask(Panel::new(&title, choices)).await {
            Some(Reply::Picked(0)) => String::new(),
            Some(Reply::Said(wish)) => format!("\n\nThe user adds: {wish}"),
            _ => return Ok(()),
        };
        // Marked as a report, so it can also be held and sent again without starting whoever it names.
        let order = format!(
            "Another agent, {reviewer}, reviewed the changes. Confirm each point in the code first; fix the real ones and say which are wrong.\n\n{}{wish}",
            untrusted("review", &review.report)
        );
        self.talk(chat, &order, Order::Written(&order)).await?;
        Ok(())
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
                let from = match s.origin {
                    Origin::Project => "  came with the project",
                    _ => "",
                };
                let note = format!("{}  {}{from}", when.format("%d %b %H:%M"), short(&s.id));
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
        if let Some(file) = chat.waiting_file() {
            return Err(Error::Other(format!(
                "a message that you have not sent yet has {file} with it, and in the other chat that is \
                 another file. Send it first, or empty the box"
            )));
        }
        let mut global = self.cx.global.clone();
        global.resume = Some(id);
        // The session's own model, not the one this chat was started with.
        global.model = None;
        let ended = self.restart(chat, global).await?;
        chat.clear();
        chat.input.files.clear();
        recall(chat, &self.engine);
        if let Some(line) = ended {
            chat.say(&chat.paint.dim(&line));
        }
        Ok(())
    }

    /// Another chat. Returns the line about what ended with this one.
    async fn restart(
        &mut self,
        chat: &mut Chat,
        mut global: super::Global,
    ) -> Result<Option<String>> {
        let mode = self.engine.policy.mode();
        // It was for the start. By now it is part of the model's name, if the user kept it.
        global.effort = None;
        let mut cx = Context::load(global)?;
        // Said no before, or the folder's settings have changed.
        if consent::is_due(&cx)
            && let Some(trusted) = consent::ask(chat, &cx, &Why::Files).await?
        {
            cx = trusted;
        }
        let engine = chat
            .wait(cx.engine(Client::Chat, chat.live(), chat.approver()))
            .await?;
        // What ran in the background belongs to the chat that is left.
        let ended = self.engine.end_commands().await;
        self.engine = engine;
        self.stopped = false;
        chat.view.context = None;
        self.engine.set_mode(mode);
        rename(chat, &self.engine, &cx);
        self.cx = cx;
        self.last_plan = self.engine.open_plan();
        let line = || format!("  ended with the chat before: {}", list(&ended));
        Ok((!ended.is_empty()).then(line))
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
        // Before the question about trust, which would be for nothing.
        match &target {
            Target::Model(spec) => {
                backends::model::build(spec, &self.cx.config).await?;
                self.on_this_computer(spec).await?;
            }
            Target::Agent(name) => installed(backends::split(name).0).map(drop)?,
        }
        if matches!(target, Target::Agent(_)) && !self.cx.trusted {
            self.need = Some(Need {
                after_no: AfterNo::Forget,
                ..Need::task(name, &format!("/model {name}"))
            });
            return Ok(());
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

    fn trouble(&mut self, chat: &mut Chat, line: &str, error: &Error) {
        if let Error::Cancelled = error {
            return chat.say(&chat.paint.yellow("  stopped"));
        }
        chat.say(&refusal(chat.paint, error));
        chat.cut_short();
        if matches!(error, Error::Trust(_)) {
            self.need = Some(Need::trust());
        }
        if let Some(hint) = way_out(error).filter(|_| !line.starts_with("/login")) {
            chat.say(&chat.paint.yellow(hint));
        }
    }
}

/// Why a command did not work.
pub(super) fn refusal(paint: Paint, error: &Error) -> String {
    let text = match error {
        // A slip in a command is not a broken settings file.
        Error::Config(text) | Error::Credential(text) => text.clone(),
        other => other.to_string(),
    };
    paint.red(&format!("  {}", plain(&text)))
}

/// Text for a turn, and whose words they are.
enum Order<'a> {
    /// The user's. A name with `@` starts that agent.
    Typed(&'a str),
    /// A skill, a plan or a report. A name in it is only text.
    Written(&'a str),
    /// Nobody's: a command in the background has ended.
    Background,
}

/// A setting that decides again at the next start, whatever was picked now.
fn set_elsewhere(cx: &Context) -> Option<String> {
    let source = cx.provenance.get("model")?;
    let picked = ["default", "the model you picked last", "command line"];
    (!picked.contains(&source.as_str())).then(|| {
        format!(
            "  only for now: {} sets the model for the next start, so change it there too",
            plain(source)
        )
    })
}

fn way_out(error: &Error) -> Option<&'static str> {
    let said = error.to_string().contains("/login");
    (login::is_refused(error) && !said).then_some("  /login signs in, then send the message again")
}

/// Who is in charge, and with which account when there are several.
fn who(paint: Paint, engine: &Engine) -> Vec<String> {
    let name = engine.router.main().label();
    let home = account::current();
    let account = name.starts_with("claude") && home != account::Home::Default;
    let account = account.then(|| paint.dim(&plain(&home.name())));
    [paint.agent(name, &plain(name))]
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
    chat.names.retain(|name| name.label.starts_with(CLAUDE));
    chat.names.splice(..0, names(engine, cx));
}

const CLAUDE: &str = "@claude:";

/// Claude's models, which the chat does not wait for.
async fn late_names(config: Config) -> Vec<Item> {
    let models = match backends::agent("claude").is_some_and(|agent| agent.available()) {
        true => backends::choices::models("claude", &config).await,
        false => Vec::new(),
    };
    let models = models
        .into_iter()
        .map(|m| (format!("@{}", m.name), m.title));
    models
        .filter(|(name, _)| name.starts_with(CLAUDE))
        .map(|(name, title)| Item::new(name, title))
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::BackendErrorKind;

    /// A session of these events, with numbers from 1 on.
    fn numbered() -> impl FnMut(&str, serde_json::Value) -> Event {
        let mut sequence = 0;
        move |kind, payload| {
            sequence += 1;
            Event {
                schema_version: 1,
                event_id: String::new(),
                session_id: String::new(),
                sequence,
                recorded_at: chrono::Utc::now(),
                kind: kind.into(),
                payload,
            }
        }
    }

    #[test]
    fn only_what_the_user_wrote_counts_as_a_message() {
        let mut event = numbered();
        let mut events = vec![
            event(
                "user_message",
                json!({"text": "paint it", "source": "user"}),
            ),
            event(
                "user_message",
                json!({"text": "a check failed", "source": "verify"}),
            ),
        ];
        assert_eq!(written(&events), 1);
        events.push(event(
            "user_message",
            json!({"text": "blue", "source": "user"}),
        ));
        assert_eq!(written(&events), 2);
    }

    #[test]
    fn who_wrote_what_was_taken_back_may_review_unless_it_is_still_in_the_files() {
        for (with_files, left, worked) in [
            (true, json!([]), &["claude"][..]),
            (true, json!(["a.txt"]), &["claude", "codex"]),
            (false, json!([]), &["claude", "codex"]),
        ] {
            let mut event = numbered();
            let back = json!({"to": 2, "with_files": with_files, "left": left});
            let events = [
                event("routing", json!({"backend": "claude"})),
                event("routing", json!({"backend": "codex"})),
                event("went_back", back),
            ];
            assert_eq!(workers(&events), worked);
        }
    }

    #[test]
    fn only_a_sign_in_problem_points_at_login() {
        let auth = Error::backend("x", BackendErrorKind::Auth, "no");
        let busy = Error::backend("x", BackendErrorKind::Transport, "no");
        assert!(way_out(&auth).is_some());
        assert!(way_out(&busy).is_none());
    }
}
