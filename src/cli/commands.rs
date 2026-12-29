//! One function per command.

use std::collections::BTreeMap;
use std::io::{IsTerminal, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::login::is_refused;
use super::ui::{Format, Paint, Settled, Ui, can_ask, confirm, one_line, plain, visible};
use super::{
    AuthCommand, Command, Context, McpCommand, cancel_on_ctrl_c, deny_all, repl, stop_signal,
};
use crate::agents::shani;
use crate::auth::Secret;
use crate::engine::router::Target;
use crate::engine::{self, Client, Gate, Stop, TurnOutcome, UNASKED_IN_COPY, review, undo};
use crate::extend::skills::SkillSet;
use crate::graph::Graph;
use crate::permissions::{Approver, Holds, Policy, check_agent, checkpoint, trust};
use crate::protocol::{AgentBackend, Asks, LiveSink};
use crate::session::Origin;
use crate::swarm::{self, SwarmReport, TaskReport, TaskState};
use crate::vcs::forge::{self, Forge};
use crate::vcs::git;
use crate::verify::{Ladder, Status, verdict};
use crate::workspace::Workspace;
use crate::{Error, Result, acp, auth, backends, config, eval, mcp, tools};

const STARTER_CONFIG: &str = "\
# Varuna project settings. Every line is optional.

# model = \"claude:opus:high\"            # an agent (claude, codex, agy); model and effort are optional
# model = \"openrouter/deepseek/deepseek-v3.2\"  # or provider/model
mode = \"ask\"                            # plan, ask or accept-edits
# require_plan = true                    # refuse edits until a plan is approved
# swarm_review = true                    # another vendor's agent approves each swarm task

[permissions]
allow = []                               # e.g. \"bash(cargo test*)\", \"edit(src/**)\"
deny = []

[verify]                                 # leave empty to detect from the project
# test = \"cargo test\"

# [roles]
# escalate = \"anthropic/claude-opus-5-6\" # tried only after repeated failing tests

# [mcp.docs]
# command = \"npx\"
# args = [\"-y\", \"some-mcp-server\"]
";

pub(super) async fn run(command: Command, cx: Context) -> Result<ExitCode> {
    match command {
        Command::Run { prompt, file } => return run_task(prompt, &file, cx).await,
        Command::Swarm {
            goal,
            tasks,
            planner,
            dry_run,
            yes,
        } => {
            let Some(saved) = cx.global.resume.as_deref() else {
                return start_swarm(&cx, &goal.join(" "), tasks, planner, dry_run, yes).await;
            };
            if !goal.is_empty() || tasks.is_some() || planner.is_some() {
                return Err(Error::Config("--resume continues a saved swarm as it was planned; leave out the goal, --tasks and --planner".into()));
            }
            return resume_swarm(&cx, saved, dry_run, yes).await;
        }
        Command::Review { by, base } => run_review(&cx, by, base.as_deref()).await?,
        Command::Verify => return run_checks(&cx).await,
        Command::Security => {
            let changed = git::changed_files(cx.workspace.root()).await?;
            let found = shani::scan(&cx.workspace, &changed);
            println!("{}", serde_json::to_string_pretty(&found)?);
        }
        Command::Undo { list: true, .. } => print_checkpoints(&cx).await?,
        Command::Undo { checkpoint, .. } => undo_change(&cx, checkpoint.as_deref()).await?,
        Command::Redo => redo_change(&cx).await?,
        Command::Graph { question } => ask_graph(&cx, &question.join(" "))?,
        Command::Commit { message, paths } => commit(&cx, &message, &paths).await?,
        Command::Pr {
            number: Some(number),
            ..
        } => show_pull_request(&cx, number).await?,
        Command::Pr {
            title: Some(title),
            body,
            base,
            ready,
            ..
        } => {
            let forge = forge::github(cx.workspace.root());
            let body = body.unwrap_or_default();
            let opened = forge.create_pull_request(&title, &body, &base, !ready);
            println!("{}", plain(&opened.await?));
        }
        Command::Pr { .. } => {
            return Err(Error::Config(
                "pass a pull request number, or --title and --body to open one".into(),
            ));
        }
        Command::Issue { number } => show_issue(&cx, number).await?,
        Command::Auth(command) => auth_command(command, &cx.config).await?,
        Command::Models => print_models(&cx).await,
        Command::Agents => print_agents(),
        Command::Skills { name } => show_skills(&cx, name.as_deref())?,
        Command::Sessions { id: Some(id) } => {
            for event in cx.store().read(&id)? {
                println!("{}", serde_json::to_string(&event)?);
            }
        }
        Command::Sessions { id: None } => print_sessions(&cx)?,
        Command::Trace { id } => show_traces(&cx, id.as_deref()).await?,
        Command::Trust { revoke } => set_trust(&cx, !revoke)?,
        Command::Mcp(McpCommand::List) => {
            for (name, server) in mcp::client::servers(&cx.workspace, &cx.config, cx.trusted) {
                let from = server.url.or(server.command).unwrap_or_default();
                println!("{:<20} {}", plain(&name), plain(&from));
            }
        }
        Command::Mcp(McpCommand::Connect { .. }) => {}
        Command::Mcp(McpCommand::Serve { write }) => serve_mcp(&cx, write).await?,
        Command::Acp => acp::serve_stdio(cx.global.overrides()).await?,
        Command::Eval(args) => return run_eval(&cx, args).await,
        Command::Init => write_starter_config(&cx)?,
        Command::Config => print_config(&cx)?,
        Command::Login { way } => return repl::login(cx, way.as_deref()).await,
        Command::Doctor => doctor(&cx).await?,
    }
    Ok(ExitCode::SUCCESS)
}

async fn resume_swarm(cx: &Context, id: &str, dry_run: bool, yes: bool) -> Result<ExitCode> {
    require_trust(cx)?;
    let saved = swarm::interrupted(id, &cx.workspace)?;
    // Not on stdout, which may have to be JSON.
    eprintln!("Swarm {}:", saved.id());
    let tasks = saved.describe();
    tasks
        .iter()
        .for_each(|line| eprintln!("  {}", visible(line)));
    if let Some(begin) = saved.origin().told("swarm") {
        eprintln!(
            "{begin} Somebody else can have written its commands above, and what its agents are told:"
        );
        for (task, order) in saved.orders() {
            eprintln!("  {}:", visible(&task));
            order
                .lines()
                .for_each(|line| eprintln!("    {}", visible(line)));
        }
    }
    if dry_run || (!yes && !confirm("Continue this swarm?").await?) {
        return Ok(ExitCode::SUCCESS);
    }
    let report = watch_swarm(cx, |agents, live, cancel| {
        swarm::resume(saved, &cx.workspace, &cx.config, agents, live, cancel)
    });
    show_swarm(cx, &report.await?)
}

async fn start_swarm(
    cx: &Context,
    goal: &str,
    tasks: Option<PathBuf>,
    planner: Option<String>,
    dry_run: bool,
    yes: bool,
) -> Result<ExitCode> {
    let plan = match tasks {
        Some(file) => toml::from_str(&std::fs::read_to_string(&file)?)
            .map_err(|e| Error::Config(format!("{}: {e}", file.display())))?,
        None if goal.trim().is_empty() => {
            return Err(Error::Config(
                "say what the swarm should do, or pass --tasks FILE".into(),
            ));
        }
        None => plan_swarm(cx, goal, planner.as_deref()).await?,
    };
    swarm::validate(&plan)?;
    if dry_run {
        let text = toml::to_string_pretty(&plan).map_err(|e| Error::Other(e.to_string()))?;
        print!("{text}");
        return Ok(ExitCode::SUCCESS);
    }
    eprint!("{}", plan_text(&plan).await);
    if !yes && !confirm("Start these agents?").await? {
        return Ok(ExitCode::SUCCESS);
    }
    let start =
        |agents, live, cancel| swarm::run(plan, &cx.workspace, &cx.config, agents, live, cancel);
    show_swarm(cx, &watch_swarm(cx, start).await?)
}

async fn run_checks(cx: &Context) -> Result<ExitCode> {
    let ui = Ui::start(cx.global.output_format, cx.workspace.root());
    let (cancel, _guard) = cancel_on_ctrl_c(Some(&ui));
    let result = verify_now(cx, &ui.live, &cancel).await;
    ui.settle().await;
    if cx.global.output_format == Format::Text {
        println!(
            "{}",
            match result {
                Status::Passed => "All checks passed.",
                Status::Failed => "Checks failed.",
                Status::Skipped => "There was nothing to check here.",
                _ => "Some checks could not run, so this is not a pass.",
            }
        );
    }
    Ok(code(matches!(result, Status::Passed | Status::Skipped)))
}

async fn print_checkpoints(cx: &Context) -> Result<()> {
    for p in checkpoint::list(&cx.workspace).await? {
        println!(
            "{}  {}  {:<8} {}",
            short(&p.id),
            p.created_at.format("%Y-%m-%d %H:%M"),
            p.health,
            plain(&p.label)
        );
    }
    Ok(())
}

async fn undo_change(cx: &Context, checkpoint: Option<&str>) -> Result<()> {
    let store = cx.store();
    let latest = store.latest()?;
    let undone = undo::undo(&cx.workspace, &mut store.resume(&latest.id)?, checkpoint).await?;
    println!("{}", plain(&undone.told("varuna undo")));
    if undone.message.is_some() {
        println!("`varuna redo` cancels that");
    }
    Ok(())
}

async fn redo_change(cx: &Context) -> Result<()> {
    let store = cx.store();
    let latest = store.latest()?;
    let undone = undo::redo(&cx.workspace, &mut store.resume(&latest.id)?).await?;
    println!("{}", plain(&undone.told("varuna undo")));
    Ok(())
}

fn ask_graph(cx: &Context, question: &str) -> Result<()> {
    cx.prepare_state()?;
    let graph = Graph::open(&cx.workspace)?;
    let found = match question {
        "" => graph.repo_map(&[], 4_000),
        _ => graph.query(question, &[], 4_000),
    };
    println!("{}", plain(&found));
    Ok(())
}

async fn commit(cx: &Context, message: &str, paths: &[PathBuf]) -> Result<()> {
    let paths = paths
        .iter()
        .map(|p| cx.workspace.resolve(std::path::absolute(p)?))
        .collect::<Result<Vec<_>>>()?;
    let done = git::commit_paths(cx.workspace.root(), &paths, message).await?;
    println!("{}", plain(&done));
    Ok(())
}

async fn show_pull_request(cx: &Context, number: u64) -> Result<()> {
    let forge = forge::github(cx.workspace.root());
    let pr = forge.pull_request(number).await?;
    println!(
        "#{} {} [{}]\n{}\n",
        pr.number,
        plain(&pr.title),
        plain(&pr.state),
        plain(&pr.url)
    );
    for check in forge.checks(number).await? {
        println!("  {:<8} {}", plain(&check.status), plain(&check.name));
    }
    Ok(())
}

async fn show_issue(cx: &Context, number: u64) -> Result<()> {
    let issue = forge::github(cx.workspace.root()).issue(number).await?;
    println!(
        "#{} {} [{}]\n{}\n\n{}",
        issue.number,
        plain(&issue.title),
        plain(&issue.state),
        plain(&issue.url),
        plain(&issue.body)
    );
    Ok(())
}

async fn print_models(cx: &Context) {
    let usable = backends::model::usable(&cx.config).await;
    if usable.is_empty() {
        println!(
            "No model can run yet. Run `varuna login`, or start Ollama. The agents claude, codex and agy need no model here."
        );
    }
    usable.iter().for_each(|spec| println!("{}", plain(spec)));
}

fn print_agents() {
    for agent in backends::agents() {
        let found = match agent.available() {
            true => "installed",
            false => "not found",
        };
        println!("{:<8} {:<10} {found}", agent.id(), agent.family());
    }
}

fn show_skills(cx: &Context, name: Option<&str>) -> Result<()> {
    let set = SkillSet::discover(&cx.workspace, &cx.config, cx.trusted);
    if let Some(name) = name {
        println!("{}", plain(&set.load(name)?));
        return Ok(());
    }
    for skill in &set.skills {
        println!(
            "{:<44} {:<24} {}",
            plain(&skill.name),
            plain(&skill.source),
            first_words(&skill.description, 80)
        );
    }
    println!("\n{} skills", set.skills.len());
    Ok(())
}

async fn show_traces(cx: &Context, id: Option<&str>) -> Result<()> {
    let root = cx.workspace.root();
    match id {
        Some(id) => print!("{}", plain(&backends::agent::read_trace(root, id).await?)),
        None => {
            let ids = backends::agent::traces(root).await?;
            ids.iter().for_each(|id| println!("{}", plain(id)));
        }
    }
    Ok(())
}

fn set_trust(cx: &Context, trusted: bool) -> Result<()> {
    trust::set_trusted(&cx.workspace, trusted)?;
    let now = match trusted {
        true => {
            "trusted: agents may work there, and its own hooks, MCP servers and settings take effect. Settings can say what runs without asking and where your API keys are sent"
        }
        false => "no longer trusted",
    };
    let root = visible(&cx.workspace.root().display().to_string());
    println!("{root} is {now}.");
    Ok(())
}

async fn serve_mcp(cx: &Context, write: bool) -> Result<()> {
    // As if not trusted: the project's files add to the user's rules and allow nothing by themselves.
    let strict = config::load(&cx.workspace, &cx.global.overrides(), false)?.config;
    let registry = tools::builtin(&strict.permissions, &strict.research);
    let registry = match write {
        true => registry,
        false => registry.read_only(),
    };
    // No session can approve a plan here.
    let policy = Policy::new(strict.mode, strict.permissions, strict.require_plan);
    mcp::server::serve_stdio(registry, cx.workspace.clone(), policy).await
}

async fn run_eval(cx: &Context, args: eval::Args) -> Result<ExitCode> {
    cx.prepare_state()?;
    let (cancel, _guard) = cancel_on_ctrl_c(None);
    let results = cx.workspace.state_dir().join("eval");
    let passed = eval::run(args, &cx.global.overrides(), &results, &cancel).await?;
    Ok(if cancel.is_cancelled() {
        ExitCode::from(130)
    } else {
        code(passed)
    })
}

fn write_starter_config(cx: &Context) -> Result<()> {
    let path = cx.workspace.root().join(config::SHARED_FILE);
    // Not through a link that leads to nothing yet either.
    let mut file = match std::fs::File::create_new(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(Error::Config(format!("{} already exists", path.display())));
        }
        file => file?,
    };
    file.write_all(STARTER_CONFIG.as_bytes())?;
    // Our own template is no reason to ask for trust again.
    if cx.trusted {
        trust::set_trusted(&cx.workspace, true)?;
    }
    println!("Wrote {}", visible(&path.display().to_string()));
    Ok(())
}

fn print_config(cx: &Context) -> Result<()> {
    let text = toml::to_string_pretty(&cx.config).map_err(|e| Error::Other(e.to_string()))?;
    println!("{}", plain(&text));
    for (field, source) in &cx.provenance {
        println!("# {}: {}", plain(field), plain(source));
    }
    Ok(())
}

fn code(ok: bool) -> ExitCode {
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

pub(super) fn short(id: &str) -> &str {
    id.get(..10).unwrap_or(id)
}

pub(super) fn first_words(text: &str, max: usize) -> String {
    let line = plain(&text.split_whitespace().collect::<Vec<_>>().join(" "));
    if line.chars().count() > max {
        format!("{}...", line.chars().take(max).collect::<String>())
    } else {
        line
    }
}

/// What to do, from the command line or from the input.
fn task(words: &[String]) -> Result<String> {
    let mut task = words.join(" ");
    if matches!(task.trim(), "" | "-") {
        task.clear();
        if !std::io::stdin().is_terminal() {
            std::io::stdin().read_to_string(&mut task)?;
        }
    }
    if task.trim().is_empty() {
        let text = "say what to do: varuna run \"fix the failing test\"";
        return Err(Error::Config(text.into()));
    }
    Ok(task)
}

/// The last line of `varuna run` for a script, when the task ended with an error.
pub(super) fn failed(error: &Error, session: Option<&str>) -> Value {
    json!({"type": "result", "session_id": session, "stop": "error", "error": error.to_string()})
}

fn approver(cx: &Context, ui: &Ui) -> Arc<dyn Approver> {
    match cx.global.output_format {
        Format::Text if can_ask() => ui.approver(),
        _ => deny_all(),
    }
}

async fn run_task(prompt: Vec<String>, files: &[PathBuf], cx: Context) -> Result<ExitCode> {
    let prompt = task(&prompt)?;
    let ui = Ui::start(cx.global.output_format, cx.workspace.root());
    let mut engine = cx
        .engine(Client::Once, ui.live.clone(), approver(&cx, &ui))
        .await?;
    if let Some(warning) = engine.warning() {
        ui.live.notice(warning);
    }
    let earlier = engine.session.events().len();
    let (cancel, _guard) = cancel_on_ctrl_c(Some(&ui));
    engine.attach_files(files, &cancel).await?;
    let outcome = engine.turn(&prompt, &cancel).await;
    let Settled { spoke, unchecked } = ui.settle().await;
    let outcome = match outcome {
        Ok(outcome) => outcome,
        // Already shown as an event.
        Err(error) => {
            if cx.global.output_format == Format::Json {
                println!("{}", failed(&error, Some(engine.session.id())));
            }
            return Ok(ExitCode::from(error.exit_code()));
        }
    };
    if cx.global.output_format == Format::Json {
        // From the ledger, because a wrapped agent reports a refused step like any other failed one.
        let events = engine.session.events().iter().skip(earlier);
        let decisions = events.filter(|e| e.kind == "permission");
        let refused = decisions.filter(|e| {
            let decision = e.payload["decision"].as_str().unwrap_or_default();
            decision.to_lowercase().starts_with("den")
        });
        let cost = engine.session.whole_cost_usd();
        let mut result = json!({
            "type": "result", "session_id": engine.session.id(), "stop": outcome.stop, "text": outcome.text,
            "changed": outcome.changed, "uncovered": outcome.uncovered, "checks": outcome.checks, "cost_usd": cost,
            "refused": refused.count(), "ended_commands": engine.ended_with_turn,
        });
        if cost.is_none() {
            result["cost_usd_at_least"] = engine.session.total_cost_usd().into();
        }
        println!("{result}");
    } else {
        // Why an agent failed is on screen already.
        if !spoke && outcome.stop != Stop::AgentFailed {
            ui.reply(&outcome.text).await;
        }
        let paint = Paint::on_stderr();
        let nothing = || format!("\n  {}", paint.dim("no files changed"));
        eprintln!(
            "{}",
            ending(paint, &cx.workspace, &outcome, None, unchecked).unwrap_or_else(nothing)
        );
    }
    Ok(if outcome.stop == Stop::Cancelled {
        ExitCode::from(130)
    } else {
        // What failed before is told, and is no failure of this task.
        code(outcome.stop == Stop::Done && !outcome.unclear)
    })
}

/// What one `/undo` does after a turn in which the user wrote this many messages and this many files
/// changed.
fn undoes(messages: usize, files: usize) -> &'static str {
    match (messages, files) {
        (..=1, ..=1) => "/undo puts it back",
        (..=1, _) => "/undo puts them back",
        _ => "/undo goes back one message at a time",
    }
}

/// One line on what a turn did, or nothing when it only talked. In a chat, `written` is how many messages
/// the user wrote in this turn. `unchecked` when the line above it says already that nothing checked it.
pub(super) fn ending(
    paint: Paint,
    workspace: &Workspace,
    outcome: &TurnOutcome,
    written: Option<usize>,
    unchecked: bool,
) -> Option<String> {
    let in_chat = written.is_some();
    let mut parts = Vec::new();
    let changed = &outcome.changed;
    let names = |files: &[PathBuf]| {
        let names = files.iter().take(4);
        let names = names.map(|p| workspace.relative(p).display().to_string());
        let mut names = names.collect::<Vec<_>>().join(", ");
        if files.len() > 4 {
            names += &format!(" and {} more", files.len() - 4);
        }
        plain(&names)
    };
    if !changed.is_empty() {
        parts.push(names(changed));
        parts.push(match outcome.checks {
            _ if outcome.stop == Stop::VerifyFailed => String::new(),
            Status::Passed => paint.green("checks passed"),
            Status::Failed => paint.red("checks failed"),
            Status::Skipped if unchecked => String::new(),
            Status::Skipped => paint.yellow("nothing checked it"),
            Status::FailedBefore => {
                let hint = ". Say \"repair them\" if you want that";
                let hint = if in_chat { hint } else { "" };
                paint.yellow(&format!("some checks failed before this change too{hint}"))
            }
            _ if outcome.unclear => {
                paint.yellow("checks fail, unclear whether before this change too")
            }
            _ => paint.yellow("not fully checked"),
        });
    }
    let (stop, hint) = match outcome.stop {
        // Why an agent failed stands right above.
        Stop::Done | Stop::AgentFailed => ("", ""),
        Stop::VerifyFailed => (
            "checks still fail",
            ". Say what to try, or pick a stronger one with /model",
        ),
        Stop::StepLimit => ("stopped at the step limit", ". Say go on to continue"),
        Stop::Budget => ("stopped at the spending limit for one task", ""),
        Stop::Refused => (
            "the model declined",
            ". Say it differently, or pick another with /model",
        ),
        Stop::CutOff => ("the reply was cut off", ". Say go on to continue"),
        Stop::NoProgress => (
            "stopped, it was going round in circles",
            ". Say what to do differently",
        ),
        Stop::Cancelled => ("stopped", ""),
    };
    if !stop.is_empty() {
        let line = format!("{stop}{}", if in_chat { hint } else { "" });
        parts.push(match outcome.stop {
            Stop::VerifyFailed => paint.red(&line),
            _ => paint.yellow(&line),
        });
    }
    let uncovered = &outcome.uncovered;
    if !uncovered.is_empty() {
        let line = format!("not covered by undo: {}", names(uncovered));
        parts.push(paint.yellow(&line));
    }
    let is_covered = |file: &&PathBuf| !uncovered.iter().any(|left| file.starts_with(left));
    let covered = changed.iter().filter(is_covered).count();
    if let Some(messages) = written.filter(|_| covered > 0) {
        parts.push(paint.dim(undoes(messages, covered)));
    }
    parts.retain(|part| !part.is_empty());
    (!parts.is_empty()).then(|| format!("\n  {}", parts.join("  ")))
}

pub(super) fn require_trust(cx: &Context) -> Result<()> {
    if cx.trusted {
        return Ok(());
    }
    Err(Error::Trust("agents load this project's own hooks, MCP servers and settings. Run `varuna trust` first if you trust it".into()))
}

async fn plan_swarm(cx: &Context, goal: &str, planner: Option<&str>) -> Result<swarm::Plan> {
    require_trust(cx)?;
    cx.prepare_state()?;
    let planner = match planner {
        Some(id) => id.to_string(),
        None => swarm_planner(&cx.config.permissions.deny)?,
    };
    eprintln!("{planner} is splitting the goal into tasks...");
    let (cancel, guard) = cancel_on_ctrl_c(None);
    let live = LiveSink::null();
    let plan = swarm::plan(goal, &planner, &cx.workspace, &cx.config, live, cancel).await;
    guard.abort();
    plan
}

/// The first installed agent that no rule in `deny` keeps from being used.
pub(super) fn swarm_planner(deny: &[String]) -> Result<String> {
    let agents = backends::agents();
    let usable = |a: &&Arc<dyn AgentBackend>| a.available() && check_agent(a.id(), deny).is_ok();
    let first = agents.iter().find(usable).map(|a| a.id().to_string());
    first.ok_or_else(|| {
        Error::Config("no coding agent is installed and allowed (claude, codex or agy)".into())
    })
}

async fn watch_swarm<F: Future<Output = Result<SwarmReport>>>(
    cx: &Context,
    start: impl FnOnce(Vec<Arc<dyn AgentBackend>>, LiveSink, CancellationToken) -> F,
) -> Result<SwarmReport> {
    require_trust(cx)?;
    cx.prepare_state()?;
    let ui = Ui::start(cx.global.output_format, cx.workspace.root());
    let (cancel, guard) = cancel_on_ctrl_c(Some(&ui));
    let (consent, mut answers) = cx.consent(ui.live.clone(), approver(cx, &ui));
    let report = start(engine::agents(&consent), ui.live.clone(), cancel).await;
    guard.abort();
    if !consent.approver.attended() {
        let answers = std::iter::from_fn(|| answers.try_recv().ok());
        for line in refusals(answers) {
            ui.live.notice(line);
        }
    }
    ui.settle().await;
    report
}

/// One line for each agent that was refused something, with the reason for the first.
fn refusals(answers: impl Iterator<Item = Value>) -> Vec<String> {
    let mut refused: BTreeMap<String, (usize, String)> = BTreeMap::new();
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    for answer in answers.filter(|answer| text(&answer["decision"]).starts_with("den")) {
        let first = || (0, text(&answer["reason"]));
        let entry = refused.entry(text(&answer["agent"]));
        entry.or_insert_with(first).0 += 1;
    }
    let lines = refused.into_iter().map(|(who, (count, why))| match count {
        1 => format!("{who} was refused something: {why}"),
        _ => format!("{who} was refused {count} things. The first: {why}"),
    });
    lines.collect()
}

fn show_swarm(cx: &Context, report: &SwarmReport) -> Result<ExitCode> {
    if cx.global.output_format == Format::Json {
        println!("{}", serde_json::to_string(report)?);
    } else {
        println!("{}", swarm_text(report));
    }
    Ok(swarm_code(report))
}

/// A task that changed nothing did not do what was asked, so only merged tasks are a success.
fn swarm_code(report: &SwarmReport) -> ExitCode {
    code(report.tasks.iter().all(|t| t.state == TaskState::Merged))
}

/// What a yes lets them do.
pub(super) async fn plan_text(plan: &swarm::Plan) -> String {
    let mut out = String::new();
    for task in &plan.tasks {
        let needs = if task.needs.is_empty() {
            String::new()
        } else {
            format!("  after {}", task.needs.join(", "))
        };
        out += &format!(
            "  {:<18} {:<7} {}{}\n",
            task.id,
            plain(task.agent.as_deref().unwrap_or("any")),
            first_words(&task.objective, 100),
            needs
        );
        // Shown before the user agrees: Varuna runs this command itself.
        if let Some(verify) = &task.verify {
            out += &format!("  {:<18} then runs: {}\n", "", visible(&verify.to_string()));
        }
    }
    for agent in backends::agents() {
        let may_take = |task: &swarm::Task| match &task.agent {
            _ if task.read_only => false,
            Some(name) => backends::split(name).0 == agent.id(),
            None => agent.available(),
        };
        if plan.tasks.iter().any(may_take) && agent.asks().await == Asks::No {
            out += &format!("  {} {UNASKED_IN_COPY}\n", agent.id());
        }
    }
    out
}

pub(super) fn swarm_text(report: &SwarmReport) -> String {
    let paint = Paint::detect();
    let mut out = String::from("\n");
    for task in &report.tasks {
        let state = task.state.told();
        let state = match task.state {
            TaskState::Merged => paint.green(state),
            TaskState::NoChange => paint.yellow(state),
            _ => paint.red(state),
        };
        out += &format!(
            "  {:<18} {:<7} {state}  {}\n",
            plain(&task.id),
            plain(&task.agent),
            first_words(&task.note, 140)
        );
        if !task.attempts.is_empty() {
            out += &format!("  {:<18} {}\n", "", used(task));
        }
        if let Some(branch) = &task.branch {
            out += &format!("  {:<18} kept on branch {}\n", "", plain(branch));
        }
        if !task.outside.is_empty() {
            out += &format!(
                "  {:<18} your own checkout changed while it ran: {}\n",
                "",
                first_words(&task.outside.join(", "), 140)
            );
        }
    }
    out + &swarm_ending(report)
}

fn used(task: &TaskReport) -> String {
    let count = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    let tokens = match task.tokens() {
        (0, false) => "tokens not reported".into(),
        (sum, false) => format!("at least {sum} tokens"),
        (sum, true) => format!("{sum} tokens"),
    };
    let mut line = format!("{tokens} in {}", count(task.attempts.len(), "attempt"));
    if !task.reviews.is_empty() {
        line.push_str(&format!(" and {}", count(task.reviews.len(), "review")));
    }
    line
}

/// What the user has to know or do now.
fn swarm_ending(report: &SwarmReport) -> String {
    let count = |state| report.tasks.iter().filter(|t| t.state == state).count();
    let (merged, idle) = (count(TaskState::Merged), count(TaskState::NoChange));
    let mut text = String::new();
    if merged > 0 {
        text.push_str(&format!(
            "\n{merged} merged into {0}.\n  Look:  git diff HEAD...{0}\n  Take:  git merge {0}\n",
            report.integration_branch
        ));
    }
    if idle > 0 {
        text.push_str(&format!(
            "\nNothing was done for {idle} of {} tasks: the agent changed no file.\n",
            report.tasks.len()
        ));
    }
    if merged + idle < report.tasks.len() {
        text.push_str(&format!(
            "\nThe rest did not merge. Continue with: varuna swarm --resume {}\n",
            report.id
        ));
    }
    let outside: std::collections::BTreeSet<&str> = report
        .tasks
        .iter()
        .flat_map(|t| &t.outside)
        .map(String::as_str)
        .collect();
    if outside.is_empty() {
        text.push_str("\nYour own checkout is unchanged.");
    } else {
        let files = outside.into_iter().collect::<Vec<_>>().join(", ");
        text.push_str(&format!(
            "\nWARNING: these changed in your own checkout while agents ran: {}\nAn agent, you or another program did it. Nothing was put back; look at them with `git status` and `git diff`.",
            plain(&files)
        ));
    }
    text
}

async fn run_review(cx: &Context, by: Option<String>, base: Option<&str>) -> Result<()> {
    let reviewer = reviewer(cx, by, &[]).await?;
    eprintln!("Checking, then {reviewer} reviews...");
    let ui = Ui::start(cx.global.output_format, cx.workspace.root());
    let (cancel, guard) = cancel_on_ctrl_c(Some(&ui));
    let result = review_now(cx, &reviewer, base, ui.live.clone(), cancel).await;
    guard.abort();
    let spoke = ui.settle().await.spoke;
    let result = result?;
    if cx.global.output_format == Format::Json {
        println!("{}", serde_json::to_string(&result)?);
        return Ok(());
    }
    if !spoke {
        ui.reply(&result.report).await;
    }
    println!("\n{}", review_notes(&result));
    Ok(())
}

/// Who reviews: the agent asked for, or one from another vendor than the author.
/// `used` names whoever worked in this chat.
pub(super) async fn reviewer(cx: &Context, by: Option<String>, used: &[String]) -> Result<String> {
    require_trust(cx)?;
    cx.prepare_state()?;
    if let Some(id) = by {
        return Ok(id);
    }
    let mut authors = Vec::new();
    for name in used {
        authors.extend(family(cx, name).await);
    }
    let ready: Vec<String> = signed_in()
        .await
        .into_iter()
        .filter(|(_, ready)| *ready)
        .map(|(id, _)| id)
        .collect();
    let deny = &cx.config.permissions.deny;
    if !authors.is_empty() {
        return review::pick_reviewer(&authors, &ready, deny);
    }
    let author = match cx.config.model.as_deref().map(Target::parse) {
        Some(Ok(target)) => family(cx, target.label()).await,
        // With no model set, the first installed agent is what writes the code.
        _ => backends::agents()
            .iter()
            .find(|a| a.available())
            .map(|a| a.family().to_string()),
    };
    review::pick_reviewer(&[author.unwrap_or_default()], &ready, deny)
}

/// The installed agents, and whether each says it is signed in. A slow answer counts as yes.
pub(super) async fn signed_in() -> Vec<(String, bool)> {
    const LIMIT: Duration = Duration::from_millis(1500);
    let found = backends::agents().into_iter().filter(|a| a.available());
    let asked = found.map(|a| async move {
        let ready = tokio::time::timeout(LIMIT, backends::agent::signed_in(a.id())).await;
        (a.id().to_owned(), ready.unwrap_or(true))
    });
    futures::future::join_all(asked).await
}

/// Which vendor's models stand behind this name.
async fn family(cx: &Context, name: &str) -> Option<String> {
    match Target::parse(name).ok()? {
        Target::Agent(name) => {
            let id = name.split(':').next().unwrap_or(&name);
            backends::agent(id).map(|a| a.family().to_string())
        }
        Target::Model(spec) => {
            let model = backends::model::build(&spec, &cx.config).await.ok()?;
            Some(model.family().to_string())
        }
    }
}

pub(super) async fn review_now(
    cx: &Context,
    reviewer: &str,
    base: Option<&str>,
    live: LiveSink,
    cancel: CancellationToken,
) -> Result<review::Review> {
    let ladder = Ladder::new(cx.workspace.clone(), cx.config.verify.clone());
    let deny = &cx.config.permissions.deny;
    review::review(&cx.workspace, &ladder, reviewer, base, deny, live, cancel).await
}

/// What Varuna itself found, apart from the reviewer's opinion.
pub(super) fn review_notes(review: &review::Review) -> String {
    let mut lines = Vec::new();
    for finding in &review.quality.findings {
        lines.push(format!("  failed: {}", finding.command));
    }
    if !review.quality.unverified.is_empty() {
        lines.push(format!(
            "  nothing proves: {}",
            review.quality.unverified.join(", ")
        ));
    }
    for finding in &review.security.findings {
        let line = match finding.line {
            // About the whole file.
            0 => String::new(),
            line => format!(":{line}"),
        };
        lines.push(format!(
            "  security: {}{line}: {} {}",
            finding.path.display(),
            finding.why,
            finding.fix
        ));
    }
    if lines.is_empty() {
        let line = match review.quality.verdict {
            Status::Passed => {
                "  every check this change calls for passed, and the security patterns found nothing"
            }
            _ => {
                "  no check here is meant for these files, so nothing is proved; the security patterns found nothing"
            }
        };
        lines.push(line.into());
    }
    plain(&format!("Varuna's own checks:\n{}", lines.join("\n")))
}

fn print_sessions(cx: &Context) -> Result<()> {
    let sessions = cx.store().list()?;
    for s in sessions.iter().take(30) {
        println!(
            "{}  {}  ${:<8} {}{}",
            plain(&s.id),
            s.updated_at.format("%Y-%m-%d %H:%M"),
            s.cost_usd,
            first_words(&s.title, 70),
            match s.origin {
                Origin::Project => "  (came with the project)",
                _ => "",
            }
        );
    }
    let damaged = sessions.iter().filter(|s| s.unreadable).count();
    if damaged > 0 {
        println!(
            "{damaged} damaged, listed last. `varuna --resume <id>` says what is wrong with one."
        );
    }
    Ok(())
}

async fn auth_command(command: AuthCommand, config: &config::Config) -> Result<()> {
    match command {
        AuthCommand::List => {
            let all = auth::list()?;
            if all.is_empty() {
                println!("No keys yet. Run `varuna login`, or `varuna auth add <provider>`.");
            }
            for c in all {
                println!(
                    "{:<26} {:<12} {:<6} {:<14} {}",
                    c.id, c.provider, c.kind, c.label, c.source
                );
            }
        }
        AuthCommand::Add { provider, label } => {
            let key = read_secret(&format!("{provider} API key: ")).await?;
            if key.is_empty() {
                return Err(Error::Credential("no key was entered".into()));
            }
            // The keyring can wait for the user to unlock it.
            let name = provider.clone();
            let saved = blocking(move || auth::save(&name, &label, Secret::Key(key))).await?;
            println!(
                "Saved {}. Check it with `varuna auth test {provider}`.",
                saved.id
            );
            if let Some(warning) = exposed(&saved, config) {
                eprintln!("{warning}");
            }
        }
        AuthCommand::Login { provider } => {
            let saved = auth::login(&provider, &|url| {
                println!("Open this address to sign in:\n{url}")
            })
            .await?;
            println!("Signed in. Saved {}.", saved.id);
        }
        AuthCommand::Test { provider } => {
            let (mut works, mut refused) = (false, true);
            for credential in auth::resolve(&provider, None).await? {
                if let Some(warning) = exposed(&credential.summary, config) {
                    eprintln!("{warning}");
                }
                match probe(&credential, config).await {
                    Ok(()) => {
                        works = true;
                        println!("{}: works", credential.summary.id);
                    }
                    Err(error) => {
                        refused &= is_refused(&error);
                        println!("{}: {error}", credential.summary.id);
                    }
                }
            }
            if !works {
                return Err(Error::Other(match refused {
                    true => format!("no key or sign-in for {provider} works"),
                    false => format!("no key or sign-in for {provider} could be shown to work"),
                }));
            }
        }
        AuthCommand::Remove { id } => {
            let left = auth::remove(&id).await?;
            println!("Removed {id}.");
            if let Some(left) = left {
                println!("{left}");
            }
        }
    }
    Ok(())
}

/// What to say before a key goes to the address in the config, if others can read it on the way.
pub(super) fn exposed(
    credential: &auth::CredentialSummary,
    config: &config::Config,
) -> Option<String> {
    let provider = config.providers.get(&credential.provider)?;
    // A login goes to its own provider only.
    let base = provider
        .base_url
        .as_ref()
        .filter(|_| !credential.is_login())?;
    backends::model::exposed(&credential.id, base)
}

/// Try a credential where it will be used: at the provider, or a key at the address the config gives.
pub(super) async fn probe(credential: &auth::Credential, config: &config::Config) -> Result<()> {
    let provider = config.providers.get(&credential.summary.provider);
    auth::probe(credential, provider.and_then(|p| p.base_url.as_deref())).await
}

pub(super) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| Error::Other(e.to_string()))?
}

/// Read one line without echo, or from a pipe.
async fn read_secret(prompt: &str) -> Result<String> {
    let line = || {
        blocking(|| {
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            Ok(line.trim().to_string())
        })
    };
    if !std::io::stdin().is_terminal() {
        return line().await;
    }
    let hidden = async {
        let _hidden = Hidden::start()?;
        eprint!("{prompt}");
        line().await
    };
    let read = tokio::select! {
        // First, so that it listens before the terminal changes.
        biased;
        _ = stop_signal() => Err(Error::Cancelled),
        read = hidden => read,
    };
    eprintln!();
    read
}

/// The terminal does not show what is typed, until this is dropped.
struct Hidden(
    #[cfg(unix)] libc::termios,
    #[cfg(windows)] windows_sys::Win32::System::Console::CONSOLE_MODE,
);

#[cfg(unix)]
impl Hidden {
    fn start() -> Result<Self> {
        // SAFETY: plain termios calls on fd 0 with a zeroed, then kernel-filled, struct.
        unsafe {
            let mut saved: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut saved) != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            let mut quiet = saved;
            quiet.c_lflag &= !libc::ECHO;
            libc::tcsetattr(0, libc::TCSANOW, &quiet);
            Ok(Self(saved))
        }
    }
}

#[cfg(unix)]
impl Drop for Hidden {
    fn drop(&mut self) {
        // SAFETY: a plain termios call on fd 0 with what it gave before.
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &self.0) };
    }
}

#[cfg(windows)]
impl Hidden {
    fn start() -> Result<Self> {
        use windows_sys::Win32::System::Console::{
            ENABLE_ECHO_INPUT, GetConsoleMode, SetConsoleMode,
        };
        let console = std::os::windows::io::AsRawHandle::as_raw_handle(&std::io::stdin());
        let mut saved = 0;
        // SAFETY: the standard input is a console, checked before, and stays open.
        if unsafe { GetConsoleMode(console, &mut saved) } == 0
            || unsafe { SetConsoleMode(console, saved & !ENABLE_ECHO_INPUT) } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(Self(saved))
    }
}

#[cfg(windows)]
impl Drop for Hidden {
    fn drop(&mut self) {
        let console = std::os::windows::io::AsRawHandle::as_raw_handle(&std::io::stdin());
        // SAFETY: the standard input stays open.
        unsafe { windows_sys::Win32::System::Console::SetConsoleMode(console, self.0) };
    }
}

async fn doctor(cx: &Context) -> Result<()> {
    let paint = Paint::detect();
    let mark = |ok: bool| {
        if ok {
            paint.green("ok")
        } else {
            paint.yellow("--")
        }
    };
    println!("varuna {}", env!("CARGO_PKG_VERSION"));
    let root = visible(&cx.workspace.root().display().to_string());
    println!("{} workspace {root}", mark(true));
    println!(
        "{} trusted {}",
        mark(cx.trusted),
        if cx.trusted {
            "yes"
        } else {
            "no (run `varuna trust` to let agents, hooks and MCP servers run)"
        }
    );
    let here = signed_in().await;
    for agent in backends::agents() {
        let ready = here.iter().find(|(id, _)| id == agent.id());
        let state = match ready {
            Some((_, true)) => "signed in",
            Some((_, false)) => "installed, not signed in",
            None => "not installed",
        };
        let is_ready = ready.is_some_and(|(_, ready)| *ready);
        println!("{} agent {}, {state}", mark(is_ready), agent.id());
    }
    let models = backends::model::usable(&cx.config).await;
    println!(
        "{} models {}",
        mark(!models.is_empty()),
        if models.is_empty() {
            "none (optional: `varuna auth add <provider>`)".into()
        } else {
            plain(&models.join(", "))
        }
    );
    let skills = SkillSet::discover(&cx.workspace, &cx.config, cx.trusted)
        .skills
        .len();
    println!("{} skills {skills}", mark(skills > 0));
    let stored = cx.store().stored().div_ceil(1_000_000);
    println!(
        "{} pictures, PDFs and long texts of old chats: {stored} MB",
        mark(true)
    );
    println!(
        "{} git repository",
        mark(git::is_repo(cx.workspace.root()).await)
    );
    let gh = crate::process::find(std::path::Path::new("gh")).is_some();
    println!("{} gh (for pull requests)", mark(gh));
    Ok(())
}

/// Every check. The others than the parser run the project's own code, so they need trust.
pub(super) async fn verify_now(
    cx: &Context,
    live: &LiveSink,
    cancel: &CancellationToken,
) -> Status {
    let ladder = Ladder::new(cx.workspace.clone(), cx.config.verify.clone());
    let evidence = if cx.trusted {
        ladder.full(None, cancel).await
    } else {
        live.notice("This folder is not trusted, so only the syntax is checked. `varuna trust` turns the other checks on.");
        vec![ladder.syntax(&[])]
    };
    for item in &evidence {
        live.send(crate::protocol::LiveEvent::Verify {
            evidence: item.clone(),
        });
    }
    match verdict(&evidence) {
        Status::Passed | Status::Skipped if !cx.trusted => Status::Inconclusive,
        result => result,
    }
}

/// `/permissions`: what the user answered "always" to, or `remove` and one of them by number or by name.
pub(super) fn permissions(gate: &Gate, wish: &str) -> Result<String> {
    let allowed = gate.allowed()?;
    let Some(which) = wish.strip_prefix("remove").map(str::trim) else {
        return match wish {
            "" => Ok(allowed_text(&allowed)),
            _ => Err(Error::Config(PERMISSIONS_USAGE.into())),
        };
    };
    let by_number = which.parse::<usize>().ok();
    let by_number = by_number.and_then(|number| allowed.get(number.checked_sub(1)?));
    let found = by_number.or_else(|| allowed.iter().find(|(rule, _)| rule == which));
    let (rule, _) = found.ok_or_else(|| Error::Config(PERMISSIONS_USAGE.into()))?;
    gate.forget_allowed(rule)?;
    Ok(format!("  removed: {}", one_line(rule)))
}

const PERMISSIONS_USAGE: &str =
    "/permissions shows what you always allow. `/permissions remove 2` removes the second of them";

fn allowed_text(allowed: &[(String, Holds)]) -> String {
    if allowed.is_empty() {
        return "  You have not answered \"always\" to anything here.".into();
    }
    let mut text = String::new();
    let mut last = None;
    for (number, (rule, holds)) in (1..).zip(allowed) {
        if last != Some(holds) {
            text += match holds {
                Holds::ForGood => "  Always allowed in this project:\n",
                Holds::ThisChat => "  Allowed until this chat ends:\n",
                Holds::NotNow => {
                    "  Saved, but it does not count: this project is not trusted now. `varuna trust` changes that\n"
                }
            };
            last = Some(holds);
        }
        text += &format!("  {number:>3}  {}\n", one_line(rule));
    }
    text + "  Rules that deny or ask come first. /permissions remove <number> removes one"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Engine, Options};
    use crate::permissions::{DenyAll, Saved};
    use crate::protocol::{DelegateStatus, Usage};
    use crate::session::SessionStore;
    use crate::swarm::AgentRun;
    use crate::workspace::Workspace;

    #[test]
    fn the_last_line_says_what_one_undo_takes_back() {
        assert_eq!(undoes(1, 1), "/undo puts it back");
        assert_eq!(undoes(1, 2), "/undo puts them back");
        assert_eq!(undoes(2, 1), "/undo goes back one message at a time");
    }

    #[tokio::test]
    async fn a_plan_says_which_agent_would_work_without_asking() {
        let shown = async |agent: &str, read_only: bool| {
            let plan = format!(
                "[[task]]\nid = 'a'\nobjective = 'x'\nagent = '{agent}'\nread_only = {read_only}"
            );
            plan_text(&toml::from_str(&plan).unwrap()).await
        };
        let line = "agy cannot ask, so it runs commands without asking";
        assert!(shown("agy:flash", false).await.contains(line));
        assert!(!shown("agy", true).await.contains("cannot ask"));
        assert!(!shown("claude", false).await.contains("cannot ask"));
    }

    #[test]
    fn a_swarm_that_nobody_watches_says_once_per_agent_what_was_refused() {
        let answer = |agent: &str, decision: &str, reason: &str| json!({"agent": agent, "decision": decision, "reason": reason});
        let answers = [
            answer("two", "approved_once", "a"),
            answer("two", "denied_by_user", "b"),
            answer("one", "deny", "c"),
            answer("two", "deny", "d"),
        ];
        assert_eq!(
            refusals(answers.into_iter()),
            [
                "one was refused something: c",
                "two was refused 2 things. The first: b",
            ]
        );
    }

    fn task(state: TaskState, outside: &[&str]) -> TaskReport {
        let run = |tokens| AgentRun {
            agent: "agy".into(),
            status: Some(DelegateStatus::Completed),
            usage: Some(Usage {
                input_tokens: tokens,
                ..Usage::default()
            }),
            session_ref: None,
            summary: String::new(),
        };
        TaskReport {
            id: "a".into(),
            agent: "agy".into(),
            state,
            branch: None,
            worktree: None,
            result: None,
            attempts: vec![run(100), run(20)],
            reviews: vec![run(3)],
            evidence: Vec::new(),
            outside: outside.iter().map(|s| s.to_string()).collect(),
            unrecorded: Vec::new(),
            note: String::new(),
        }
    }

    #[test]
    fn what_undo_does_not_cover_is_named_and_never_said_to_go_back() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path()).unwrap();
        let all = |names: &[&str]| {
            names
                .iter()
                .map(|name| workspace.root().join(name))
                .collect()
        };
        let line = |changed: &[&str], uncovered: &[&str]| {
            let outcome = TurnOutcome {
                stop: Stop::Done,
                text: String::new(),
                changed: all(changed),
                checks: Status::Passed,
                unclear: false,
                uncovered: all(uncovered),
            };
            ending(Paint::none(), &workspace, &outcome, Some(1), false)
        };
        let undo = "/undo puts it back";
        assert_eq!(line(&[], &[]), None);
        let covered = format!("\n  a  checks passed  {undo}");
        assert_eq!(line(&["a"], &[]).unwrap(), covered);
        let two = "\n  a, b  checks passed  /undo puts them back";
        assert_eq!(line(&["a", "b"], &[]).unwrap(), two);
        let both = format!("\n  a, big  checks passed  not covered by undo: big, .env  {undo}");
        assert_eq!(line(&["a", "big"], &["big", ".env"]).unwrap(), both);
        let none = "\n  big  checks passed  not covered by undo: big";
        assert_eq!(line(&["big"], &["big"]).unwrap(), none);
        assert_eq!(line(&[], &["x"]).unwrap(), "\n  not covered by undo: x");
    }

    #[test]
    fn only_a_swarm_that_merged_everything_succeeds() {
        let result = |tasks| {
            swarm_code(&SwarmReport {
                id: "x".into(),
                integration_branch: "b".into(),
                tasks,
            })
        };
        let merged = || task(TaskState::Merged, &[]);
        assert_eq!(result(vec![merged(), merged()]), ExitCode::SUCCESS);
        for state in [
            TaskState::NoChange,
            TaskState::NotReviewed,
            TaskState::Cancelled,
        ] {
            assert_ne!(
                result(vec![merged(), task(state, &[])]),
                ExitCode::SUCCESS,
                "{state:?}"
            );
        }
    }

    #[test]
    fn the_swarm_summary_hides_nothing() {
        let ending = |tasks| {
            swarm_ending(&SwarmReport {
                id: "ab12".into(),
                integration_branch: "varuna/swarm-ab12".into(),
                tasks,
            })
        };
        let good = ending(vec![task(TaskState::Merged, &[])]);
        assert!(
            good.contains("1 merged") && good.contains("unchanged") && !good.contains("--resume")
        );
        let idle = ending(vec![task(TaskState::NoChange, &[])]);
        assert!(idle.contains("Nothing was done for 1 of 1") && !idle.contains("merged into"));
        let stray = ending(vec![task(TaskState::NotReviewed, &["src/x.rs"])]);
        assert!(
            stray.contains("src/x.rs")
                && stray.contains("Nothing was put back")
                && !stray.contains("unchanged")
        );
        assert!(stray.contains("varuna swarm --resume ab12"));
        let mut run = task(TaskState::Merged, &[]);
        assert_eq!(used(&run), "123 tokens in 2 attempts and 1 review");
        run.attempts[0].usage = None;
        assert_eq!(used(&run), "at least 23 tokens in 2 attempts and 1 review");
    }

    #[tokio::test]
    async fn saved_answers_are_listed_and_removed_by_number_or_by_name() {
        let [project, data] = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let workspace = Workspace::at(project.path()).unwrap();
        let saved = Saved::in_folder(data.path(), &workspace, true);
        for rule in ["bash(make*)", "edit(a.rs)", "bash(ls\u{1b}[2J\n    9  x)"] {
            saved.add(rule).unwrap();
        }
        let engine = Engine::new(Options {
            workspace: workspace.clone(),
            config: config::Config {
                model: Some("claude".into()),
                ..Default::default()
            },
            trusted: true,
            store: SessionStore::new(workspace.state_dir(), Vec::new()),
            resume: None,
            approver: Arc::new(DenyAll),
            saved: Some(saved.clone()),
            live: LiveSink::null(),
        });
        let gate = engine.await.unwrap().gate();
        let shown = permissions(&gate, "").unwrap();
        assert!(shown.contains("Always allowed in this project:\n    1  bash(make*)\n"));
        assert!(!shown.contains('\u{1b}'), "{shown:?}");
        assert_eq!(shown.lines().count(), 5, "one line for each rule: {shown}");

        for wrong in ["remove", "remove 0", "remove 9", "remove edit", "clear"] {
            assert!(permissions(&gate, wrong).is_err(), "{wrong}");
        }
        assert_eq!(saved.rules().unwrap().len(), 3);
        permissions(&gate, "remove 1").unwrap();
        permissions(&gate, "remove edit(a.rs)").unwrap();
        assert_eq!(saved.rules().unwrap(), ["bash(ls\u{1b}[2J\n    9  x)"]);

        std::fs::write(project.path().join(".mcp.json"), "{}").unwrap();
        let shown = permissions(&gate, "").unwrap();
        assert!(shown.contains("does not count"), "{shown}");
        permissions(&gate, "remove 1").unwrap();
        let shown = permissions(&gate, "").unwrap();
        assert!(shown.contains("not answered"), "{shown}");
    }
}
