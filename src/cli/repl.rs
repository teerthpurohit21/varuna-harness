//! The interactive session.

use std::io::IsTerminal;
use std::process::ExitCode;

use rustyline::completion::{Completer, Pair};
use rustyline::error::ReadlineError;
use rustyline::highlight::Highlighter;
use rustyline::hint::Hinter;
use rustyline::validate::Validator;
use rustyline::{Editor, Helper};

use super::commands::{
    self, confirm, first_words, plan_swarm, print_plan, print_sessions, print_swarm, run_review,
    run_swarm, summary,
};
use super::ui::{Paint, Ui, plain};
use super::{Context, cancel_on_ctrl_c};
use crate::config::{Mode, user_data_dir};
use crate::engine::router::Target;
use crate::engine::{Engine, plan};
use crate::permissions::trust;
use crate::verify::Status;
use crate::{Error, Result, backends, extend};

const HELP: &[(&str, &str)] = &[
    (
        "@claude <task> @codex <task>",
        "several agents at once. Also @claude:opus, @provider/model",
    ),
    (
        "/model [name]",
        "show or switch: provider/model, claude, claude:opus, codex",
    ),
    ("/mode [name]", "plan (read only), ask, accept-edits"),
    ("/plan <task>", "explore and propose a plan, read only"),
    ("/approve", "accept the last plan and carry it out"),
    (
        "/swarm <goal>",
        "split a goal across agents working in parallel",
    ),
    (
        "/review [agent]",
        "a different vendor's agent reviews the changes",
    ),
    ("/verify", "run every check"),
    ("/undo", "put the files back to before the last change"),
    (
        "/skills [word]",
        "list skills; run one with /<skill> <task>",
    ),
    ("/todos", "the agent's task list"),
    ("/cost", "what this session has cost"),
    (
        "/sessions",
        "past sessions; start one with varuna --resume <id>",
    ),
    ("/exit", "leave (Ctrl-D)"),
];

pub(super) async fn run(mut cx: Context) -> Result<ExitCode> {
    if !std::io::stdin().is_terminal() {
        return Err(Error::Config(
            "no terminal here. Use `varuna run \"task\"`".into(),
        ));
    }
    let paint = Paint::detect();
    if !cx.trusted
        && confirm(&format!(
            "Trust {}? Its hooks, MCP servers and coding agents can then run.",
            cx.workspace.root().display()
        ))?
    {
        trust::set_trusted(&cx.workspace, true)?;
        cx = Context::load(cx.global)?;
    }
    let ui = Ui::start(cx.global.output_format);
    let mut engine = cx.engine(&ui, ui.approver()).await?;
    println!(
        "{} {}  {}",
        paint.bold("varuna"),
        engine.router.main().label(),
        paint.dim("/help for commands, Ctrl-C stops a task, Ctrl-D leaves")
    );

    let mut editor = editor(&engine, &cx)?;
    let history = user_data_dir().join("history.txt");
    // A missing history file is normal on first use.
    let _ = editor.load_history(&history);
    let mut last_plan: Option<String> = None;

    loop {
        let mode = match engine.policy.mode {
            Mode::Plan => "plan",
            Mode::Ask => "ask",
            Mode::AcceptEdits => "edits",
        };
        let prompt = format!("\n{mode}> ");
        let line = match tokio::task::block_in_place(|| editor.readline(&prompt)) {
            Ok(line) => line.trim().to_string(),
            Err(ReadlineError::Interrupted) => continue,
            Err(ReadlineError::Eof) => break,
            Err(error) => return Err(Error::Other(error.to_string())),
        };
        if line.is_empty() {
            continue;
        }
        let _ = editor.add_history_entry(&line);
        if let Some(parent) = history.parent() {
            let _ = std::fs::create_dir_all(parent);
            let _ = editor.save_history(&history);
        }
        if line == "/exit" || line == "/quit" {
            break;
        }
        // A failed command or turn is shown and the session goes on.
        if let Err(error) = step(&line, &mut engine, &mut cx, &ui, &mut last_plan).await {
            ui.settle().await;
            println!("{}", paint.red(&plain(&error.to_string())));
        }
    }
    println!(
        "{}",
        paint.dim(&format!(
            "Continue later with: varuna --resume {}",
            engine.session.id()
        ))
    );
    Ok(ExitCode::SUCCESS)
}

async fn step(
    line: &str,
    engine: &mut Engine,
    cx: &mut Context,
    ui: &Ui,
    last_plan: &mut Option<String>,
) -> Result<()> {
    let Some(command) = line.strip_prefix('/') else {
        return talk(line, engine, cx, ui, last_plan).await;
    };
    let (name, rest) = command
        .split_once(char::is_whitespace)
        .unwrap_or((command, ""));
    let rest = rest.trim();
    match name {
        "help" => HELP
            .iter()
            .for_each(|(command, what)| println!("  {command:<18} {what}")),
        "model" if rest.is_empty() => {
            println!("Using {}", engine.router.main().label());
            for agent in backends::agents().iter().filter(|a| a.available()) {
                println!("  {}", agent.id());
            }
            for spec in backends::model::usable(&cx.config).await {
                println!("  {spec}");
            }
        }
        "model" => {
            let target = Target::parse(rest)?;
            if let Target::Model(spec) = &target {
                // Fail now, not on the next message.
                backends::model(spec, &cx.config).await?;
            }
            cx.config.model = Some(rest.to_string());
            engine.router.set_main(target);
            println!("Now using {rest}");
        }
        "mode" => {
            let mode = match rest {
                "plan" => Mode::Plan,
                "ask" => Mode::Ask,
                "accept-edits" | "edits" => Mode::AcceptEdits,
                _ => return Err(Error::Config("modes: plan, ask, accept-edits".into())),
            };
            engine.set_mode(mode);
        }
        "plan" if rest.is_empty() => {
            return Err(Error::Config(
                "say what to plan: /plan add dark mode".into(),
            ));
        }
        "plan" => {
            let before = engine.policy.mode;
            engine.set_mode(Mode::Plan);
            let result = talk(rest, engine, cx, ui, last_plan).await;
            engine.set_mode(before);
            result?;
            println!("/approve to carry it out, or say what to change.");
        }
        "approve" => {
            let text = last_plan.take().ok_or_else(|| {
                Error::Config("there is no plan yet. Start with /plan <task>".into())
            })?;
            plan::approve(&cx.workspace, &text)?;
            engine.policy.plan_pending = false;
            talk(
                &format!("The plan is approved. Carry it out.\n\n{text}"),
                engine,
                cx,
                ui,
                last_plan,
            )
            .await?;
        }
        "swarm" => {
            let plan = plan_swarm(cx, rest, None).await?;
            print_plan(&plan);
            if confirm("Start these agents?")? {
                print_swarm(&run_swarm(cx, plan).await?);
            }
        }
        "review" => run_review(cx, (!rest.is_empty()).then(|| rest.to_string()), None).await?,
        "verify" => {
            let (cancel, guard) = cancel_on_ctrl_c();
            let result = commands::verify_now(cx, &ui.live, &cancel).await;
            guard.abort();
            ui.settle().await;
            println!(
                "{}",
                if result == Status::Passed {
                    "All checks passed."
                } else {
                    "Not a clean pass."
                }
            );
        }
        "undo" => println!(
            "{}",
            plain(
                &engine
                    .undo((!rest.is_empty()).then_some(rest))
                    .await?
                    .to_string()
            )
        ),
        "skills" => {
            let word = rest.to_lowercase();
            for skill in engine
                .skills
                .skills
                .iter()
                .filter(|s| s.name.to_lowercase().contains(&word))
            {
                println!(
                    "  {:<44} {}",
                    skill.name,
                    first_words(&skill.description, 80)
                );
            }
        }
        "todos" => engine
            .todos()
            .iter()
            .for_each(|t| println!("  [{}] {}", t.status, plain(&t.text))),
        "cost" => {
            let unpriced = engine.session.unpriced();
            println!(
                "${} metered. Agent subscriptions are not counted.",
                engine.session.total_cost_usd()
            );
            if unpriced > 0 {
                println!(
                    "{unpriced} replies came from models with no known price, so the real cost is higher."
                );
            }
        }
        "sessions" => print_sessions(cx)?,
        _ => {
            let prompt = if let Some(text) =
                extend::commands::expand(&cx.workspace, name, rest, cx.trusted)
            {
                text
            } else if engine.skills.get(name).is_some() {
                format!(
                    "Use this skill for the task.\n\n<skill name=\"{name}\">\n{}\n</skill>\n\nTask: {rest}",
                    engine.skills.load(name)?
                )
            } else {
                return Err(Error::Other(format!(
                    "there is no /{name}. See /help and /skills"
                )));
            };
            return talk(&prompt, engine, cx, ui, last_plan).await;
        }
    }
    Ok(())
}

async fn talk(
    input: &str,
    engine: &mut Engine,
    cx: &Context,
    ui: &Ui,
    last_plan: &mut Option<String>,
) -> Result<()> {
    let (cancel, guard) = cancel_on_ctrl_c();
    let result = engine.turn(input, &cancel).await;
    guard.abort();
    let spoke = ui.settle().await;
    // The engine already showed the error as an event.
    let Ok(outcome) = result else { return Ok(()) };
    if !spoke && !outcome.text.is_empty() {
        println!("{}", plain(&outcome.text));
    }
    if engine.policy.mode == Mode::Plan || engine.policy.plan_pending {
        *last_plan = Some(outcome.text.clone());
    }
    println!("{}", summary(&outcome, cx));
    Ok(())
}

struct Names(Vec<String>);

impl Completer for Names {
    type Candidate = Pair;
    fn complete(
        &self,
        line: &str,
        pos: usize,
        _: &rustyline::Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Pair>)> {
        let before = &line[..pos];
        let typed = before.rsplit(char::is_whitespace).next().unwrap_or(before);
        let start = pos - typed.len();
        if !(typed.starts_with('@') || typed.starts_with('/') && start == 0) {
            return Ok((pos, Vec::new()));
        }
        let found = self.0.iter().filter(|n| n.starts_with(typed));
        Ok((
            start,
            found
                .map(|n| Pair {
                    display: n.clone(),
                    replacement: format!("{n} "),
                })
                .collect(),
        ))
    }
}
impl Hinter for Names {
    type Hint = String;
}
impl Highlighter for Names {}
impl Validator for Names {}
impl Helper for Names {}

fn editor(
    engine: &Engine,
    cx: &Context,
) -> Result<Editor<Names, rustyline::history::DefaultHistory>> {
    let mut names: Vec<String> = HELP
        .iter()
        .filter_map(|(c, _)| c.split(' ').next().map(String::from))
        .filter(|name| name.starts_with('/'))
        .collect();
    names.extend(
        crate::backends::agents()
            .iter()
            .map(|a| format!("@{}", a.id())),
    );
    names.extend(
        extend::commands::list(&cx.workspace, cx.trusted)
            .into_iter()
            .map(|(name, _)| format!("/{name}")),
    );
    names.extend(engine.skills.skills.iter().map(|s| format!("/{}", s.name)));
    let mut editor = Editor::new().map_err(|e| Error::Other(e.to_string()))?;
    editor.set_helper(Some(Names(names)));
    Ok(editor)
}
