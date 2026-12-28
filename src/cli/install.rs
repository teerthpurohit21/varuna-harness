//! Help with something that is not on this computer yet: what it is, the command that gets it, and
//! running exactly that.

use std::path::PathBuf;

use super::chat::Chat;
use super::line::{Line, Lines};
use super::panel::{Choice, Panel, Reply};
use crate::Result;
use crate::backends::install::{Program, located};
use crate::process;

pub(super) struct Step {
    pub title: String,
    pub about: Lines,
    /// The command as the user would type it. A yes is for this and nothing else.
    pub line: String,
    /// Below the command.
    pub after: String,
    /// On the choice that runs it.
    pub now: &'static str,
    pub program: PathBuf,
    pub arguments: Vec<&'static str>,
}

/// Until the program is here, or the user goes back. `true` when it is here.
pub(super) async fn program(chat: &mut Chat, program: &Program) -> Result<bool> {
    let [shell, arguments @ ..] = program.arguments();
    let step = Step {
        title: format!("{} is not installed", program.name),
        about: vec![
            Line::words(program.what),
            Line::blank(),
            Line::words(format!("{} installs it with this command:", program.maker)),
        ],
        line: program.command().into(),
        after: format!("from {}", program.page),
        now: "Install it now",
        program: shell.into(),
        arguments: arguments.to_vec(),
    };
    let is_here = async || located(program.id.as_ref()).is_some();
    let done = walk(chat, &step, is_here).await?;
    if done {
        let line = format!("  {} is installed", program.name);
        chat.say(&chat.paint.green(&line));
    }
    Ok(done)
}

/// Offer the command until what it is for `is_done`. `false` when the user goes back.
pub(super) async fn walk(
    chat: &mut Chat,
    step: &Step,
    is_done: impl AsyncFn() -> bool,
) -> Result<bool> {
    while !is_done().await {
        let mut lines = step.about.clone();
        lines.push(Line::code(chat.paint.accent(&step.line)));
        lines.push(Line::words(chat.paint.dim(&step.after)));
        let choices = vec![
            Choice::new("Copy the command", "c copy"),
            Choice::new(step.now, "y yes i install"),
            Choice::new("Back", "n no b back"),
        ];
        match chat
            .ask(Panel::new(&step.title, choices).about(lines))
            .await
        {
            Some(Reply::Picked(0)) => {
                chat.copy(step.line.clone());
                if !done_elsewhere(chat).await {
                    return Ok(false);
                }
                if !is_done().await {
                    chat.hint("Varuna does not find it yet");
                }
            }
            Some(Reply::Picked(1)) => run(chat, step, &is_done).await?,
            _ => return Ok(false),
        }
    }
    Ok(true)
}

/// After the command was copied. `false` when the user goes back.
async fn done_elsewhere(chat: &mut Chat) -> bool {
    let lines = vec![Line::words(
        "Paste it into another terminal and come back here when it is done.",
    )];
    let choices = vec![
        Choice::new("It is done", "y yes d done"),
        Choice::new("Back", "n no b back"),
    ];
    let panel = Panel::new("The command is copied", choices).about(lines);
    chat.ask(panel).await == Some(Reply::Picked(0))
}

/// Give the terminal to the command, which stands above what it prints. When it did not work, that
/// stays on screen until the user has read it.
async fn run(chat: &mut Chat, step: &Step, is_done: impl AsyncFn() -> bool) -> Result<()> {
    let mut command = process::program(&step.program);
    process::scrub(&mut command);
    // Outside the project, whose own settings it could load.
    command
        .args(&step.arguments)
        .current_dir(std::env::temp_dir())
        .kill_on_drop(true);
    let work = async {
        // What it reports does not count: `curl … | sh` ends well also when nothing could be fetched.
        let ended = match command.spawn() {
            Ok(mut child) => child.wait().await.map(drop),
            Err(error) => Err(error),
        };
        if is_done().await {
            return Ok(());
        }
        if let Err(error) = &ended {
            print!("{error}");
        }
        print!("\r\nThat did not work. Press Enter to go back to Varuna. ");
        std::io::Write::flush(&mut std::io::stdout())?;
        // A program of its own reads the key. A read of ours could not be taken back.
        let [shell, arguments @ ..] = if cfg!(windows) {
            ["cmd", "/C", "pause >nul"]
        } else {
            ["sh", "-c", "read -r _"]
        };
        let mut pause = process::program(shell);
        pause.args(arguments).kill_on_drop(true).status().await?;
        Ok::<_, std::io::Error>(())
    };
    chat.lend(&step.line, work).await??;
    Ok(())
}
