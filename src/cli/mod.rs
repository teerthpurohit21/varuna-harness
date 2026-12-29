//! Command line. Parsing and dispatch only; the work lives in `commands` and `repl`.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Args, Parser, Subcommand};
use serde_json::Value;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_util::sync::CancellationToken;

use crate::backends::agent::{self, account};
use crate::backends::effort;
use crate::config::{self, Config};
use crate::engine::router::Target;
use crate::engine::{Client, Engine, Options, last_model};
use crate::permissions::{Approver, Consent, DenyAll, Policy, Saved, trust};
use crate::protocol::LiveSink;
use crate::session::{Origin, SessionStore};
use crate::workspace::Workspace;
use crate::{Result, auth, eval, state};

mod actions;
mod aside;
mod attach;
mod back;
mod background;
mod change;
mod chat;
mod choose;
mod clipboard;
mod commands;
mod complete;
mod consent;
mod copied;
mod dropped;
mod edge;
mod editor;
mod input;
mod install;
mod keys;
mod later;
mod line;
mod live;
mod login;
mod logo;
mod markdown;
mod menu;
mod mouse;
mod newer;
mod notice;
mod page;
mod panel;
mod question;
mod recall;
mod repl;
mod reply;
mod screen;
mod start;
mod step;
mod table;
mod team;
mod text;
mod todo;
pub mod ui;
mod view;
mod window;

use ui::{Format, Ui};

#[derive(Parser)]
#[command(
    name = "varuna",
    version,
    about = "One harness for every coding agent and model",
    args_conflicts_with_subcommands = false
)]
struct Cli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Args, Clone)]
struct Global {
    /// Work in this directory
    #[arg(short = 'C', long, global = true, value_name = "DIR")]
    dir: Option<PathBuf>,
    /// provider/model, or an agent: claude, codex, agy
    #[arg(short, long, global = true)]
    model: Option<String>,
    /// How hard the model thinks. The same as ending its name with :high
    #[arg(long, global = true, value_name = "LEVEL", value_parser = clap::builder::PossibleValuesParser::new(effort::LEVELS))]
    effort: Option<String>,
    /// plan, ask or accept-edits
    #[arg(long, global = true)]
    mode: Option<String>,
    /// Set any config value, e.g. -c max_steps=20
    #[arg(short = 'c', long = "set", global = true, value_name = "KEY=VALUE")]
    set: Vec<String>,
    /// Continue a session: an id, or the latest one when no id is given
    #[arg(short, long, global = true, value_name = "SESSION", num_args = 0..=1, default_missing_value = "latest")]
    resume: Option<String>,
    /// Continue the latest session of this folder
    #[arg(long = "continue", global = true, conflicts_with = "resume")]
    latest: bool,
    #[arg(long, global = true, value_enum, default_value = "text")]
    output_format: Format,
}

impl Global {
    /// The session to go on with: an id, or `latest`.
    fn resumes(&self) -> Option<String> {
        let latest = self.latest.then(|| "latest".into());
        self.resume.clone().or(latest)
    }

    fn overrides(&self) -> Vec<String> {
        let mut overrides = self.set.clone();
        overrides.extend(self.model.iter().map(|m| format!("model={m}")));
        overrides.extend(self.mode.iter().map(|m| format!("mode={m}")));
        overrides
    }
}

#[derive(Subcommand)]
enum Command {
    /// Do one task and exit. Reads stdin when the prompt is "-"
    Run {
        prompt: Vec<String>,
        /// Show a picture or a PDF to the model. Repeat it for more
        #[arg(short, long, value_name = "PATH")]
        file: Vec<PathBuf>,
    },
    /// Pick a way to begin: an agent, an account, a key, or a model on this computer
    Login { way: Option<String> },
    /// Split a goal across several agents, each in its own worktree. `swarm --resume` continues one that stopped
    Swarm {
        goal: Vec<String>,
        /// Run this task file instead of planning
        #[arg(long, value_name = "TOML")]
        tasks: Option<PathBuf>,
        /// Which agent splits the goal
        #[arg(long)]
        planner: Option<String>,
        /// Print the plan as TOML and stop
        #[arg(long)]
        dry_run: bool,
        /// Start without asking
        #[arg(short, long)]
        yes: bool,
    },
    /// Have a different vendor's agent review the current changes
    Review {
        #[arg(long)]
        by: Option<String>,
        /// Review everything since this git ref
        #[arg(long)]
        base: Option<String>,
    },
    /// Run every check this project has
    Verify,
    /// Local static security scan of the current changes
    Security,
    /// Take the last message back, with what it did to the files
    Undo {
        /// Put all files back to this checkpoint instead, and leave the conversation
        checkpoint: Option<String>,
        /// Show the checkpoints
        #[arg(long)]
        list: bool,
    },
    /// Cancel the last undo, until something new is sent
    Redo,
    /// Ask the code index
    #[command(visible_alias = "repo-map")]
    Graph { question: Vec<String> },
    /// Commit exactly these files
    Commit {
        // No short form: -m is --model everywhere.
        #[arg(long)]
        message: String,
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Open a pull request, or show one with its checks
    Pr {
        number: Option<u64>,
        #[arg(long, requires = "body")]
        title: Option<String>,
        #[arg(long)]
        body: Option<String>,
        #[arg(long, default_value = "main")]
        base: String,
        #[arg(long)]
        ready: bool,
    },
    /// Show an issue
    Issue { number: u64 },
    /// Accounts and API keys
    #[command(subcommand)]
    Auth(AuthCommand),
    /// Models that can run right now
    Models,
    /// Installed coding agents
    Agents,
    /// Skills found on this machine
    Skills { name: Option<String> },
    /// Past sessions
    Sessions { id: Option<String> },
    /// What a delegated agent did, step by step
    Trace { id: Option<String> },
    /// Allow this project's hooks, MCP servers and agents to run
    Trust {
        #[arg(long)]
        revoke: bool,
    },
    /// Model Context Protocol
    #[command(subcommand)]
    Mcp(McpCommand),
    /// Let an editor drive Varuna over stdio (Agent Client Protocol)
    Acp,
    /// Run a suite of test cases and record what happened, one JSON line per run
    Eval(eval::Args),
    /// Write a starter varuna.toml
    Init,
    /// Show the effective config and where each value came from
    Config,
    /// Check what is installed, signed in and ready
    Doctor,
}

#[derive(Subcommand)]
enum AuthCommand {
    List,
    /// Save an API key in the system keyring. The key is read without showing it
    Add {
        provider: String,
        #[arg(long, default_value = "default")]
        label: String,
    },
    /// Sign in through the browser: `openai` for a ChatGPT plan, or `openrouter`
    Login {
        provider: String,
    },
    /// Make one small call to prove a key works
    Test {
        provider: String,
    },
    Remove {
        id: String,
    },
}

#[derive(Subcommand)]
enum McpCommand {
    /// Servers this project can use
    List,
    /// Offer Varuna's tools to another client over stdio
    Serve {
        /// Also offer edit, write and bash, under your permission rules
        #[arg(long)]
        write: bool,
    },
    /// Used by the agents Varuna starts, to reach its tools
    #[command(hide = true)]
    Connect { socket: PathBuf },
}

const OUTDATED: &str = "This project's hooks, MCP servers, settings or a script they start changed since you trusted it";

/// Everything a command needs to know about where it runs.
#[derive(Clone)]
struct Context {
    global: Global,
    workspace: Workspace,
    trusted: bool,
    config: Config,
    provenance: std::collections::BTreeMap<String, String>,
}

impl Context {
    fn load(global: Global) -> Result<Self> {
        Self::load_with(global, config::load)
    }

    fn load_with(
        global: Global,
        read: impl Fn(&Workspace, &[String], bool) -> Result<config::Loaded>,
    ) -> Result<Self> {
        let start = match &global.dir {
            Some(dir) => dir.clone(),
            None => std::env::current_dir()?,
        };
        let workspace = Workspace::detect(start)?;
        let trusted = trust::is_trusted(&workspace);
        // The chat asks about it instead.
        if trust::is_outdated(&workspace) && !screen::is_open() {
            eprintln!("{OUTDATED}, so they are off. Look at them, then run `varuna trust`.");
        }
        let loaded = read(&workspace, &global.overrides(), trusted)?;
        Ok(Self {
            global,
            workspace,
            trusted,
            config: loaded.config,
            provenance: loaded.provenance,
        })
    }

    fn store(&self) -> SessionStore {
        SessionStore::new(self.workspace.state_dir(), auth::known_secrets())
    }

    async fn engine(
        &self,
        client: Client,
        live: LiveSink,
        approver: Arc<dyn Approver>,
    ) -> Result<Engine> {
        self.prepare_state()?;
        let store = self.store();
        let resume = match self.global.resume.as_deref() {
            Some("latest") => Some(store.latest()?.id),
            other => other.map(String::from),
        };
        let mut config = self.config.clone();
        if let (Some(id), None) = (&resume, &self.global.model)
            && store.origin(id) == Origin::Here
            && let Some(model) = last_model(&store.read(id)?)
        {
            config.model = Some(model);
        }
        let mut engine = Engine::new(Options {
            workspace: self.workspace.clone(),
            config,
            trusted: self.trusted,
            store,
            resume,
            approver,
            saved: Some(Saved::of(&self.workspace)),
            live,
        })
        .await?;
        engine.set_client(client);
        if let Some(level) = &self.global.effort {
            let spec = effort::set(engine.router.main().label(), Some(level));
            engine.router.set_main(Target::parse(&spec)?);
        }
        Ok(engine)
    }

    /// For agents that work outside a chat, and where the answers they get arrive.
    fn consent(
        &self,
        live: LiveSink,
        approver: Arc<dyn Approver>,
    ) -> (Consent, UnboundedReceiver<Value>) {
        let policy = Policy::new(self.config.mode, self.config.permissions.clone(), false);
        let saved = Some(Saved::of(&self.workspace));
        let (consent, answers) =
            Consent::new(policy, self.workspace.clone(), approver, saved, live);
        consent.load_saved();
        (consent, answers)
    }

    fn prepare_state(&self) -> Result<()> {
        prepare_state(&self.workspace)
    }
}

/// The state directory ignores itself, so the user's .gitignore stays untouched.
pub(crate) fn prepare_state(workspace: &Workspace) -> Result<()> {
    Ok(state::ignored_folder(&workspace.state_dir())?)
}

/// What a shell reports for a program that SIGPIPE ended.
const CLOSED_PIPE: i32 = 141;

/// Told by the number, because Windows writes the words in the user's language.
fn says_closed_pipe(error: &str) -> bool {
    let codes: &[u32] = if cfg!(windows) {
        &[109, 232, 233]
    } else {
        &[32]
    };
    codes
        .iter()
        .any(|code| error.ends_with(&format!("(os error {code})")))
}

/// What happens before the message about a crash is written.
fn prepare_for_crashes() {
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let unwritten = info.payload().downcast_ref::<String>();
        if let Some(why) = unwritten.filter(|m| m.starts_with("failed printing to std")) {
            crate::process::kill_all();
            // `varuna skills | head` closes the pipe early, which is not a crash, but work is cut short too.
            if says_closed_pipe(why) {
                std::process::exit(CLOSED_PIPE);
            }
            // Not `eprintln`, which would crash again if that is what failed.
            let _ = writeln!(std::io::stderr(), "{why}");
            std::process::exit(1);
        }
        // A tool or an agent runs on another thread. The engine turns its crash into an error result
        // with the message in it, and the chat goes on, so its terminal must stay as it is.
        if screen::is_open() && std::thread::current().name() != Some("main") {
            return;
        }
        // Or the message would be unreadable, and the shell after it unusable.
        screen::restore();
        report(info);
    }));
}

pub async fn main() -> ExitCode {
    crate::process::guard();
    prepare_for_crashes();
    let mut cli = Cli::parse();
    cli.global.resume = cli.global.resumes();
    if account::named_outside().is_none() {
        account::choose(config::remembered_claude().map(account::Home::At));
    }
    let is_run = matches!(cli.command, Some(Command::Run { .. }));
    let for_script = is_run && cli.global.output_format == Format::Json;
    let code = match dispatch(cli).await {
        Ok(code) => code,
        Err(error) => {
            if for_script {
                println!("{}", commands::failed(&error, None));
            }
            eprintln!("{}", ui::plain(&error.to_string()));
            ExitCode::from(error.exit_code())
        }
    };
    let left = crate::process::clear();
    for (what, programs) in [
        ("Ended with Varuna", left.ended),
        ("Still running, because you may be using it", left.running),
    ] {
        if !programs.is_empty() {
            eprintln!("{what}: {}", ui::plain(&programs.join(", ")));
        }
    }
    code
}

async fn dispatch(cli: Cli) -> Result<ExitCode> {
    // Needs nothing from the project, and must not write to stdout about it.
    if let Some(Command::Mcp(McpCommand::Connect { socket })) = &cli.command {
        crate::mcp::server::connect_stdio(socket).await?;
        // Reading stdin cannot be interrupted, so the runtime would wait for the agent to close it.
        std::process::exit(0);
    }
    // Before the project is looked for, and before anybody sees them there.
    agent::clear_leftovers();
    let context = match cli.command {
        // Must work when the config is what is broken.
        Some(Command::Doctor) => {
            Context::load_with(cli.global, |workspace, overrides, trusted| {
                let (loaded, error) = config::load_lenient(workspace, overrides, trusted);
                error.into_iter().for_each(|e| {
                    let e = ui::plain(&e.to_string());
                    println!("{e}\nVaruna will not run tasks here until this is fixed.\n")
                });
                Ok(loaded)
            })?
        }
        _ => Context::load(cli.global)?,
    };
    let Some(command) = cli.command else {
        return repl::run(context).await;
    };
    commands::run(command, context).await
}

/// Longer than a chat takes to end its work in order.
#[cfg(unix)]
const CLOSED_LIMIT: std::time::Duration = std::time::Duration::from_secs(20);

/// Leave now, without waiting for anything.
fn quit() -> ! {
    crate::process::kill_all();
    std::process::exit(130)
}

/// Nobody sees a program whose terminal is gone, so whatever keeps it, it must not go on.
fn end_with_terminal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        static LISTENS: std::sync::Once = std::sync::Once::new();
        LISTENS.call_once(|| {
            let Ok(mut closed) = signal(SignalKind::hangup()) else {
                return;
            };
            // Apart from the chat, which can be what is stuck.
            tokio::spawn(async move {
                if closed.recv().await.is_some() {
                    tokio::time::sleep(CLOSED_LIMIT).await;
                    quit();
                }
            });
        });
    }
}

/// Cancels on the first Ctrl-C, which it says on the `ui` if there is one, and exits hard on the second.
fn cancel_on_ctrl_c(ui: Option<&Ui>) -> (CancellationToken, tokio::task::JoinHandle<()>) {
    let live = ui.filter(|ui| ui.redraws).map(|ui| ui.live.clone());
    let token = CancellationToken::new();
    let trigger = token.clone();
    let watcher = tokio::spawn(async move {
        stop_signal().await;
        let text = "Stopping. Press Ctrl-C again to quit now.";
        match live {
            Some(live) => live.notice(text),
            None => eprintln!("\n{text}"),
        }
        trigger.cancel();
        stop_signal().await;
        quit()
    });
    (token, watcher)
}

/// Ctrl-C, a closed terminal, or a request to end. All must stop the children too.
/// Says whether it was Ctrl-C. On Unix it listens from the call on, and not only once it is waited for.
#[cfg_attr(not(unix), allow(clippy::manual_async_fn))]
fn stop_signal() -> impl Future<Output = bool> {
    #[cfg(unix)]
    let signals = {
        use tokio::signal::unix::{SignalKind, signal};
        (
            signal(SignalKind::interrupt()),
            signal(SignalKind::hangup()),
            signal(SignalKind::terminate()),
        )
    };
    async move {
        #[cfg(unix)]
        if let (Ok(mut interrupt), Ok(mut hangup), Ok(mut end)) = signals {
            return tokio::select! {
                _ = interrupt.recv() => true,
                _ = hangup.recv() => false,
                _ = end.recv() => false,
            };
        }
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
        true
    }
}

fn deny_all() -> Arc<dyn Approver> {
    Arc::new(DenyAll)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn arguments_are_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn a_closed_pipe_is_known_in_every_language() {
        let (codes, other) = if cfg!(windows) {
            (vec![109, 232, 233], 112)
        } else {
            (vec![32], 28)
        };
        for code in codes {
            let text = format!("failed printing to stdout: Canal fermé. (os error {code})");
            assert!(says_closed_pipe(&text), "{text}");
        }
        let full = format!("failed printing to stdout: /mnt/pipes is full (os error {other})");
        assert!(!says_closed_pipe(&full));
    }

    #[test]
    fn effort_takes_only_real_levels() {
        let parse = |level| Cli::try_parse_from(["varuna", "run", "hi", "--effort", level]);
        assert_eq!(
            parse("high").unwrap().global.effort.as_deref(),
            Some("high")
        );
        assert!(parse("huge").is_err());
    }

    #[test]
    fn resume_flag_takes_an_optional_id() {
        let latest = Cli::parse_from(["varuna", "--resume"]);
        assert_eq!(latest.global.resume.as_deref(), Some("latest"));
        let one = Cli::parse_from(["varuna", "run", "hi", "--resume", "abc"]);
        assert_eq!(one.global.resume.as_deref(), Some("abc"));
    }

    #[test]
    fn preparing_the_state_folder_makes_nothing_at_the_end_of_a_link() {
        let Some(theirs) = crate::state::tests::Theirs::new() else {
            return;
        };
        for (inside, link) in [("made", ".varuna/.gitignore"), ("sub", ".varuna")] {
            let project = tempfile::tempdir().unwrap();
            theirs.link(inside, &project.path().join(link));
            let workspace = Workspace::at(project.path()).unwrap();
            assert_eq!(prepare_state(&workspace).is_ok(), link != ".varuna");
            theirs.assert_untouched(link);
        }
    }

    #[test]
    fn continue_is_another_word_for_the_latest_session() {
        for args in [
            &["varuna", "--continue"][..],
            &["varuna", "run", "hi", "--continue"],
        ] {
            assert_eq!(
                Cli::parse_from(args).global.resumes().as_deref(),
                Some("latest")
            );
        }
        assert_eq!(Cli::parse_from(["varuna"]).global.resumes(), None);
        let both = Cli::try_parse_from(["varuna", "--continue", "--resume", "abc"]);
        assert!(both.is_err());
    }
}
