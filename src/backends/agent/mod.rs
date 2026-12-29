//! Wrapped vendor agents: `claude -p`, `codex app-server` or `codex exec`, `agy acp` or `agy -p`.

pub mod account;
mod agy;
mod approve;
mod codex;
mod deny;
mod parse;
mod question;
mod rpc;
#[cfg(test)]
mod stage;

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use super::{effort, install};
use crate::config::{Mode, PermissionConfig};
use crate::permissions::{Consent, DenyAll, Policy, SCRIPTS};
use crate::process::{self, End, Finished, Limits, Placeholders, clip};
use crate::protocol::{
    AgentBackend, Asks, DelegateAccess, DelegateStatus, Delegation, DelegationResult, Enclosed,
    LiveSink,
};
use crate::vcs::git::OWN;
use crate::workspace::Workspace;
use crate::{Error, Result};
pub use approve::Approve;
use codex::{Files, Home};
use parse::Parsed;
use rpc::{Peer, Version as Rpc};

/// Linux takes 128 KiB in one argument, and Windows 32 KiB in all of them.
const MAX_ARGUMENT: usize = if cfg!(windows) { 24 << 10 } else { 100 << 10 };
/// For what `prompt` puts around a task that is as long as `prompt_limit` says it may be.
const FRAME: usize = 2 << 10;
const MAX_TRACE: usize = 20 << 20;
/// `agy models` goes to the network and takes about six seconds.
const ASK_LIMIT: Duration = Duration::from_secs(20);
const MAX_ANSWER: usize = 4 << 20;
/// How many refused actions are named, and how long each may be.
const MAX_REFUSALS: usize = 5;
const MAX_REFUSAL: usize = 200;
/// Longer than any single build or test an agent normally waits for.
const IDLE_LIMIT: Duration = Duration::from_secs(15 * 60);
/// An API key that codex reads in `exec` and nowhere else.
const CODEX_KEY: &str = "CODEX_API_KEY";
/// Ordinary builds and tests, which an agent that edits freely may run without a question.
const BUILDS: [&str; 12] = [
    "cargo build",
    "cargo check",
    "cargo test",
    "cargo clippy",
    "cargo fmt",
    "npm test",
    "pnpm test",
    "pytest",
    "python -m pytest",
    "go build",
    "go test",
    "go vet",
];
/// What runs `SCRIPTS`. Under another name it may publish or delete something.
const RUNNERS: [&str; 3] = ["npm run", "pnpm run", "make"];
/// Only looks, which our own rules know without a list.
const LOOKS: [&str; 3] = ["git status", "git diff", "git log"];

/// How it asks in the versions that can.
pub fn asks_at_best(id: &str) -> Asks {
    let cli = CLIS.iter().find(|cli| cli.id == id);
    cli.map_or(Asks::No, |cli| cli.asks)
}

/// `BUILDS`, and `SCRIPTS` with what runs them.
fn build_commands() -> impl Iterator<Item = String> {
    let scripts = |run| SCRIPTS.map(|script| format!("{run} {script}"));
    let builds = BUILDS.into_iter().map(String::from);
    builds.chain(RUNNERS.into_iter().flat_map(scripts))
}

/// The same as rules of ours, which let nothing unusual follow.
pub fn builds() -> impl Iterator<Item = String> {
    build_commands().flat_map(|build| [format!("bash({build})"), format!("bash({build} *)")])
}

/// For the questions of an agent that was given this access.
pub fn with_access(mut consent: Consent, access: DelegateAccess) -> Consent {
    consent.policy = match access {
        DelegateAccess::ReadOnly => consent.policy.in_mode(Mode::Plan),
        // It asks each time, so it goes by the mode of that moment.
        DelegateAccess::Ask => consent.policy,
        DelegateAccess::WorkspaceWrite => {
            consent.policy.rules.allow.extend(builds());
            consent.policy.in_mode(Mode::AcceptEdits)
        }
    };
    consent
}

/// How the rules look at an agent that was given this access.
#[cfg(test)]
fn mode_for(access: DelegateAccess, chat: Mode) -> Mode {
    match access {
        DelegateAccess::ReadOnly => Mode::Plan,
        DelegateAccess::Ask => chat,
        DelegateAccess::WorkspaceWrite => Mode::AcceptEdits,
    }
}

/// For an agent that asks although nobody can answer. What its access does not cover is a no.
fn unattended(task: &Delegation) -> Result<Consent> {
    let rules = PermissionConfig {
        deny: task.deny.clone(),
        ..PermissionConfig::default()
    };
    let consent = Consent {
        policy: Policy::new(Mode::Ask, rules, false),
        workspace: Workspace::at(&task.workdir)?,
        who: None,
        approver: Arc::new(DenyAll),
        saved: None,
        turn: Arc::default(),
        // There is no chat that would keep them.
        records: tokio::sync::mpsc::unbounded_channel().0,
        live: LiveSink::null(),
    };
    Ok(with_access(consent, task.access))
}

/// What vendors' programs left because Varuna was killed in the middle of their work.
pub(crate) fn clear_leftovers() {
    codex::clear_leftovers();
    if let Some(home) = dirs::home_dir() {
        agy::clear_leftovers(&home);
    }
}

struct Cli {
    id: &'static str,
    family: &'static str,
    login: &'static str,
    /// How it asks, when its version can.
    asks: Asks,
    /// `Files` is for the one whose commands we tell what they see.
    args: fn(&Delegation, &Files) -> Vec<OsString>,
    /// Otherwise the prompt is the last argument.
    stdin_prompt: bool,
    parse: fn(&Value, &mut Parsed, &LiveSink),
}

static CLIS: [Cli; 3] = [
    Cli {
        id: "claude",
        family: "anthropic",
        login: "`claude auth login`",
        asks: Asks::Tool,
        args: |task, _| claude_args(task),
        stdin_prompt: true,
        parse: parse::claude,
    },
    Cli {
        id: "codex",
        family: "openai",
        login: "`codex login`",
        asks: Asks::Itself,
        args: codex::exec_args,
        stdin_prompt: true,
        parse: parse::codex,
    },
    Cli {
        id: "agy",
        family: "google",
        login: "`agy login`",
        asks: Asks::Itself,
        args: |task, _| agy_args(task),
        stdin_prompt: false,
        parse: parse::agy,
    },
];

fn claude_args(task: &Delegation) -> Vec<OsString> {
    let mut args: Vec<String> = [
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
    ]
    .map(String::from)
    .into();
    // One that asks us gets no permission here, or a rule of the user that says to ask would never be
    // looked at.
    let asks = task.tools.as_ref().is_some_and(|tools| tools.approves);
    let free = task.access == DelegateAccess::WorkspaceWrite && !asks;
    match task.access {
        // Not plan mode: it swaps in a larger model and asks to leave the mode.
        DelegateAccess::ReadOnly => args.extend(
            [
                "--permission-mode",
                "default",
                "--tools",
                "Read,Glob,Grep",
                "--strict-mcp-config",
            ]
            .map(String::from),
        ),
        _ => {
            let mode = if free { "acceptEdits" } else { "default" };
            args.extend(["--permission-mode", mode].map(String::from));
        }
    }
    if task.pictures().next().is_some() {
        args.extend(["--input-format", "stream-json"].map(String::from));
    }
    args.extend(deny::claude_args(&task.deny, &task.workdir));
    // A copy of the project has them outside, where claude would ask or refuse.
    let enclosed = task.enclosed.iter();
    let mut allowed: Vec<String> = enclosed.map(|file| deny::may_read(&file.path)).collect();
    if free {
        // Nothing may follow, because claude would let everything follow: another program, too.
        let commands = build_commands().chain(LOOKS.map(String::from));
        allowed.extend(commands.map(|command| format!("Bash({command})")));
    }
    if let Some(tools) = &task.tools {
        let server = json!({"command": tools.command, "args": tools.args});
        let config = json!({"mcpServers": {"varuna": server}});
        args.push(format!("--mcp-config={config}"));
        if tools.approves {
            args.extend(["--permission-prompt-tool", approve::OFFERED_AS].map(String::from));
        }
        allowed.push("mcp__varuna__agent".into());
    }
    if !allowed.is_empty() {
        args.push(format!("--allowedTools={}", allowed.join(",")));
    }
    let (model, effort) = effort::of_agent(task.model.as_deref());
    args.extend(model.map(|m| format!("--model={m}")));
    args.extend(effort.map(|e| format!("--effort={e}")));
    args.extend(task.resume.iter().map(|r| format!("--resume={r}")));
    args.into_iter().map(Into::into).collect()
}

fn agy_args(task: &Delegation) -> Vec<OsString> {
    let mode = match task.access {
        DelegateAccess::ReadOnly | DelegateAccess::Ask => "plan",
        DelegateAccess::WorkspaceWrite => "accept-edits",
    };
    let mut args: Vec<String> = ["--output-format", "stream-json", "--mode", mode]
        .map(String::from)
        .into();
    let (model, effort) = effort::of_agent(task.model.as_deref());
    args.extend(model.map(|m| format!("--model={m}")));
    args.extend(effort.map(|e| format!("--effort={e}")));
    args.extend(task.resume.iter().map(|r| format!("--conversation={r}")));
    args.into_iter().map(Into::into).collect()
}

/// The task with its pictures, as claude reads it with `--input-format stream-json`.
async fn claude_message(prompt: &str, task: &Delegation) -> Result<String> {
    let mut content = vec![json!({"type": "text", "text": prompt})];
    for Enclosed { path, mime } in task.pictures() {
        let bytes = tokio::fs::read(path).await;
        let bytes =
            bytes.map_err(|error| Error::Attached(format!("{}: {error}", path.display())))?;
        let source = json!({"type": "base64", "media_type": mime, "data": STANDARD.encode(bytes)});
        content.push(json!({"type": "image", "source": source}));
    }
    let message = json!({"role": "user", "content": content});
    Ok(format!("{}\n", json!({"type": "user", "message": message})))
}

/// `converses` when it takes a conversation, in which it asks before it acts.
fn prompt(cli: &Cli, task: &Delegation, converses: bool) -> String {
    let mut prompt = task.objective.clone();
    if !task.inputs.is_empty() {
        prompt.push_str("\n\nContext:");
        for input in &task.inputs {
            prompt.push_str("\n- ");
            prompt.push_str(input);
        }
    }
    if !task.scope.is_empty() {
        prompt.push_str(&format!(
            "\n\nStay inside these paths: {}",
            task.scope.join(", ")
        ));
    }
    if cli.id == "agy" && converses {
        // It has heard this when the conversation goes on.
        if task.resume.is_none() {
            prompt.push_str(agy::HINT);
        }
        return prompt;
    }
    // agy's plan mode otherwise writes a plan file and waits for an approval nobody can give.
    if cli.id == "agy" && task.access != DelegateAccess::WorkspaceWrite {
        prompt.push_str("\n\nPut the complete answer in your reply. Do not write a plan file or ask for approval.");
    }
    if cli.id != "agy" && task.pictures().next().is_some() {
        prompt
            .push_str("\n\nThe pictures come with this message, so you need not open them again.");
    }
    if cli.id == "agy" && task.access == DelegateAccess::WorkspaceWrite {
        prompt.push_str(
            "\n\nShell commands are refused here, even `ls`, and a refused one ends your run. \
            Use only your file tools to look, search and edit. The harness runs the checks after you.",
        );
    }
    if cli.id == "codex" {
        prompt.push_str("\n\n");
        prompt.push_str(&codex::in_words(task, converses));
    }
    prompt
}

struct CliAgent {
    cli: &'static Cli,
    program: PathBuf,
    idle: Duration,
    /// The user signs codex in with `CODEX_KEY`.
    by_key: bool,
    /// Where codex and agy keep their settings.
    home: Home,
}

pub fn all() -> Vec<Arc<dyn AgentBackend>> {
    CLIS.iter()
        .map(|cli| {
            Arc::new(CliAgent {
                cli,
                program: cli.id.into(),
                idle: IDLE_LIMIT,
                by_key: cli.id == "codex" && std::env::var_os(CODEX_KEY).is_some(),
                home: Home {
                    user: dirs::home_dir(),
                    codex: std::env::var_os("CODEX_HOME").map(PathBuf::from),
                },
            }) as Arc<dyn AgentBackend>
        })
        .collect()
}

/// Asks a vendor's program about itself. `None` when it is missing, fails or is slow.
/// Runs outside the project, whose own settings and hooks it would otherwise load.
pub async fn ask(id: &str, args: &[&str]) -> Option<String> {
    ask_with(vendor(id, id), args, "", ASK_LIMIT).await
}

/// What claude tells a program that connects to it, its models included. It has no command for that.
/// Nothing is said to a model, so nothing is used up.
pub async fn greet_claude() -> Option<String> {
    let hello = r#"{"type":"control_request","request_id":"1","request":{"subtype":"initialize"}}"#;
    let args = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--strict-mcp-config",
        // No hooks or plugins for a question.
        "--setting-sources",
        "",
    ];
    ask_with(vendor("claude", "claude"), &args, hello, ASK_LIMIT).await
}

/// Whether this vendor's program signs in with this variable. Others that look like secrets stay with us.
fn signs_in(id: &str, name: &str, is_set: &dyn Fn(&str) -> bool) -> bool {
    let cloud = |switch: &str, prefixes: &[&str]| {
        is_set(switch) && prefixes.iter().any(|prefix| name.starts_with(prefix))
    };
    match id {
        "claude" => {
            ["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_AUTH_TOKEN"].contains(&name)
                || cloud("CLAUDE_CODE_USE_BEDROCK", &["AWS_"])
                || cloud("CLAUDE_CODE_USE_VERTEX", &["GOOGLE_"])
                || cloud("CLAUDE_CODE_USE_FOUNDRY", &["ANTHROPIC_FOUNDRY_", "AZURE_"])
        }
        "codex" => name == CODEX_KEY,
        _ => false,
    }
}

/// The program of the vendor `id`, without the user's API keys and with the account they picked.
pub fn vendor(id: &str, program: impl AsRef<Path>) -> Command {
    let program = program.as_ref();
    let found = install::located(program);
    let mut command = process::program(found.as_deref().unwrap_or(program));
    let ours = std::env::vars_os().map(|(name, _)| name.to_string_lossy().into_owned());
    let is_set = |name: &str| std::env::var_os(name).is_some();
    process::pass(
        &mut command,
        ours.filter(|name| signs_in(id, name, &is_set)),
    );
    process::scrub(&mut command);
    account::apply(&mut command);
    command
}

async fn ask_with(
    mut command: Command,
    args: &[&str],
    input: &str,
    limit: Duration,
) -> Option<String> {
    command.args(args).current_dir(std::env::temp_dir());
    let never = CancellationToken::new();
    let said = process::capture(command, Some(input.into()), limit, MAX_ANSWER, &never)
        .await
        .ok()?;
    (said.end == End::Exited && said.status.success())
        .then(|| String::from_utf8_lossy(&said.stdout).into_owned())
}

/// The vendor's own sign-in command, such as `claude auth login`.
pub fn sign_in(id: &str) -> Option<Vec<&'static str>> {
    let cli = CLIS.iter().find(|cli| cli.id == id)?;
    Some(cli.login.trim_matches('`').split(' ').collect())
}

/// Whether the vendor's program says that someone is signed in. It is asked; its files are never read.
pub async fn signed_in(id: &str) -> bool {
    match id {
        "claude" => ask(id, &["auth", "status"]).await.is_some_and(|text| {
            account::read(&text, chrono::Utc::now()).0 == account::State::Ready
        }),
        "codex" => ask(id, &["login", "status"]).await.is_some(),
        "agy" => ask(id, &["login", "--status"]).await.is_some(),
        _ => false,
    }
}

/// `.varuna/traces/` under the git common dir, so a trace never shows up as a change.
async fn trace_dir(workdir: &Path) -> PathBuf {
    let base = match crate::vcs::git::Checkout::of(workdir).await {
        // That one goes when its run ends.
        Ok(Some(found)) if found.common.ancestors().any(|at| at.ends_with(OWN)) => {
            let project = deny::copied_from(workdir);
            project.unwrap_or(workdir).to_path_buf()
        }
        Ok(Some(found)) => found.common,
        // A trace never goes to another project.
        Ok(None) | Err(_) => workdir.to_path_buf(),
    };
    base.join(crate::workspace::STATE_DIR).join("traces")
}

/// Ids of the stored traces, newest first.
pub async fn traces(workdir: &Path) -> Result<Vec<String>> {
    let Ok(entries) = std::fs::read_dir(trace_dir(workdir).await) else {
        return Ok(Vec::new());
    };
    let mut found: Vec<_> = entries
        .flatten()
        .filter_map(|e| {
            let id = e.file_name().to_str()?.strip_suffix(".ndjson")?.to_string();
            Some((e.metadata().ok()?.modified().ok()?, id))
        })
        .collect();
    found.sort_by(|a, b| b.cmp(a));
    Ok(found.into_iter().map(|(_, id)| id).collect())
}

/// One stored trace, by the id `traces` gives.
pub async fn read_trace(workdir: &Path, id: &str) -> Result<String> {
    if !traces(workdir).await?.iter().any(|known| known == id) {
        return Err(Error::Other(format!(
            "there is no trace '{id}'. `varuna trace` lists them"
        )));
    }
    Ok(std::fs::read_to_string(
        trace_dir(workdir).await.join(format!("{id}.ndjson")),
    )?)
}

/// Everything an agent's program says, up to a limit.
struct Trace {
    file: Option<std::fs::File>,
    written: usize,
}

impl Trace {
    /// Its path too, when there is one. Without a trace the agent works all the same.
    async fn open(workdir: &Path, agent: &str) -> (Option<PathBuf>, Self) {
        let (path, file) = open_trace(workdir, agent).await.unzip();
        (path, Self { file, written: 0 })
    }

    fn add(&mut self, line: &[u8]) {
        if let Some(file) = self.file.as_mut().filter(|_| self.written < MAX_TRACE) {
            self.written += line.len() + 1;
            // A full disk must not stop the agent.
            let _ = file.write_all(line).and_then(|()| file.write_all(b"\n"));
        }
    }
}

async fn open_trace(workdir: &Path, agent: &str) -> Option<(PathBuf, std::fs::File)> {
    let dir = trace_dir(workdir).await;
    crate::state::folder(&dir).ok()?;
    let path = dir.join(format!("{agent}-{}.ndjson", uuid::Uuid::new_v4().simple()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&path).ok()?;
    Some((path, file))
}

/// All that an agent was refused, once each and in one line. `None` when that is nothing.
fn refusals(denied: &[String]) -> Option<String> {
    let mut seen: Vec<String> = Vec::new();
    for what in denied {
        let what = what.split_whitespace().collect::<Vec<_>>().join(" ");
        let what = clip(&what, MAX_REFUSAL);
        if !seen.contains(&what) {
            seen.push(what);
        }
    }
    let more = seen.len().saturating_sub(MAX_REFUSALS);
    seen.truncate(MAX_REFUSALS);
    let shown = seen.join(", ");
    match more {
        0 => (!shown.is_empty()).then_some(shown),
        more => Some(format!("{shown} and {more} more")),
    }
}

fn is_auth_failure(text: &str) -> bool {
    let text = text.to_lowercase();
    [
        "not logged in",
        "failed to authenticate",
        "claude auth login",
        "codex login",
        "agy login",
        "please run /login",
        "not signed in",
        "please sign in",
        "please log in",
        "401 unauthorized",
        "invalid api key",
        "authentication_error",
        "authentication failed",
        "token has expired",
        "token_expired",
    ]
    .iter()
    .any(|sign| text.contains(sign))
}

#[async_trait]
impl AgentBackend for CliAgent {
    fn id(&self) -> &str {
        self.cli.id
    }

    fn family(&self) -> &str {
        self.cli.family
    }

    fn available(&self) -> bool {
        install::located(&self.program).is_some()
    }

    fn prompt_limit(&self) -> usize {
        // In a conversation the prompt is no argument.
        if self.cli.stdin_prompt || self.takes_messages() {
            usize::MAX
        } else {
            MAX_ARGUMENT
        }
    }

    async fn asks(&self) -> Asks {
        match self.cli.asks {
            Asks::Itself if !self.converses().await => Asks::No,
            asks => asks,
        }
    }

    fn takes_messages(&self) -> bool {
        let known = |program| conversing().contains(&program);
        self.cli.asks == Asks::Itself && self.current().is_some_and(known)
    }

    /// The caller must have checked project trust for `task.workdir`: the CLI loads that
    /// project's hooks and MCP servers without asking.
    async fn run(
        &self,
        task: Delegation,
        live: LiveSink,
        cancel: CancellationToken,
    ) -> Result<DelegationResult> {
        let id = self.cli.id;
        if task.resume.as_deref().is_some_and(|r| r.starts_with('-')) {
            return Err(Error::Other(format!(
                "{id}: invalid session id; start a new delegation"
            )));
        }
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let converses = self.asks().await == Asks::Itself;
        let mut prompt = prompt(self.cli, &task, converses);
        if !(self.cli.stdin_prompt || converses) && prompt.len() > MAX_ARGUMENT + FRAME {
            return Err(Error::Other(format!(
                "This task is too long for {id}: {} KiB, and it takes {}. Name files instead of quoting them, split the task, or give it to claude or codex.",
                prompt.len() >> 10,
                MAX_ARGUMENT >> 10
            )));
        }
        if id == "claude" && task.pictures().next().is_some() {
            prompt = claude_message(&prompt, &task).await?;
        }
        let untold = match id {
            // It asks about everything then, and each question goes by all the rules.
            "agy" if converses => Vec::new(),
            _ => deny::untold(id, &task.deny, &task.workdir),
        };
        let files = match id {
            "codex" => tokio::select! {
                () = cancel.cancelled() => return Err(Error::Cancelled),
                files = self.files(&task) => files,
            },
            _ => Files::default(),
        };
        // A conversation that goes on has been through this.
        if task.resume.is_none() {
            if !untold.is_empty() {
                let untold = untold.join(", ");
                live.notice(if converses {
                    format!("{id} does not ask about everything, and only when it does are these deny rules looked at: {untold}")
                } else {
                    format!("{id} cannot be told about these deny rules, so it may not follow them: {untold}")
                });
            }
            if self.cli.asks == Asks::Itself && !converses {
                live.notice(self.why_silent());
            }
            for why in [&files.left_open, &files.without_git].into_iter().flatten() {
                live.notice(why.clone());
            }
        }

        let (trace_path, trace) = Trace::open(&task.workdir, id).await;
        let run = Run {
            agent: self,
            task: &task,
            files: &files,
            live: &live.stopped_by(&cancel),
            cancel: &cancel,
        };
        let work = async {
            match converses {
                true => run.converse(prompt, trace).await,
                false => run.print(prompt, trace).await,
            }
        };
        tokio::pin!(work);
        let ended = tokio::select! {
            ended = &mut work => ended,
            () = run.warn_when_stuck() => work.await,
        };
        let (ended, parsed) = ended.map_err(|e| {
            let help = match e.kind() {
                std::io::ErrorKind::NotFound => ". Install it or put it on PATH.",
                _ => "",
            };
            Error::Other(format!("could not run {id}: {e}{help}"))
        })?;
        run.result(ended, parsed, trace_path)
    }
}

/// A program as it was when it was looked at. The user may update it while the chat is open.
type Version = (PathBuf, SystemTime);

/// Those that take a conversation in which they ask and we answer.
fn conversing() -> MutexGuard<'static, Vec<Version>> {
    static KNOWN: Mutex<Vec<Version>> = Mutex::new(Vec::new());
    KNOWN.lock().unwrap_or_else(PoisonError::into_inner)
}

impl CliAgent {
    /// `None` when it is not there, or can only print.
    fn current(&self) -> Option<Version> {
        // A test never starts the programs of whoever runs it. Its own have a whole path.
        if self.by_key || (cfg!(test) && self.program.is_relative()) {
            return None;
        }
        let program = install::located(&self.program)?;
        let changed = std::fs::metadata(&program).and_then(|about| about.modified());
        // Without a date there is no telling whether it is still the same.
        changed.ok().map(|changed| (program, changed))
    }

    /// What codex's commands see. Dropping this ends the search for it.
    async fn files(&self, task: &Delegation) -> Files {
        let program = install::located(&self.program);
        let program = program.unwrap_or_else(|| self.program.clone());
        Files::of(self.home.clone(), program, task).await
    }

    /// Whether it takes a conversation. Only a yes is remembered.
    async fn converses(&self) -> bool {
        let Some(program) = self.current() else {
            return false;
        };
        if conversing().contains(&program) {
            return true;
        }
        let start = || {
            let mut command = vendor(self.cli.id, &self.program);
            command.current_dir(std::env::temp_dir());
            command
        };
        let converses = match self.cli.id {
            "agy" => agy::greets(start, ASK_LIMIT).await,
            _ => {
                let mut command = start();
                command.args(codex::greeting_args());
                codex::greets(command, ASK_LIMIT).await
            }
        };
        if converses {
            conversing().push(program);
        }
        converses
    }

    /// Why a program that could ask does not, and what the user can do about it.
    fn why_silent(&self) -> String {
        let id = self.cli.id;
        if self.by_key {
            format!(
                "{id} cannot ask before it acts while {CODEX_KEY} is set, because that key only counts for `codex exec`. Unset it and sign in with {}.",
                self.cli.login
            )
        } else {
            let update = match id {
                "agy" => agy::UPDATE,
                _ => codex::UPDATE,
            };
            format!("This {id} cannot ask before it acts. {update}")
        }
    }
}

/// How a program ended.
struct Ended {
    how: End,
    /// Nothing about its end speaks against its answer.
    well: bool,
    finished: Finished,
}

/// One task for one program.
struct Run<'a> {
    agent: &'a CliAgent,
    task: &'a Delegation,
    files: &'a Files,
    live: &'a LiveSink,
    cancel: &'a CancellationToken,
}

impl Run<'_> {
    /// The program gets the task and prints what it does until it is done.
    async fn print(&self, prompt: String, mut trace: Trace) -> std::io::Result<(Ended, Parsed)> {
        let Self { agent, task, .. } = self;
        let mut command = vendor(agent.cli.id, &agent.program);
        command
            .args((agent.cli.args)(task, self.files))
            .current_dir(&task.workdir);
        // Dropped after the program has ended, also when this is given up.
        let _left = match agent.cli.id {
            "codex" => codex::set_apart(&mut command, task)?,
            _ => Placeholders::default(),
        };
        let input = if agent.cli.stdin_prompt {
            Some(prompt.into_bytes())
        } else {
            command.arg(format!("--print={prompt}"));
            None
        };
        let mut parsed = Parsed::default();
        let waiting = self.waiting();
        let busy = || waiting.load(Relaxed) > 0;
        let finished = process::lines(command, input, self.limits(&busy), self.cancel, |line| {
            trace.add(line);
            if let Ok(event) = serde_json::from_slice::<Value>(line) {
                let known = parsed.session.is_some();
                (agent.cli.parse)(&event, &mut parsed, self.live);
                if let (false, Some(id), Some(started)) = (known, &parsed.session, &task.started) {
                    // Nobody listening just means nobody needs it early.
                    let _ = started.send(id.clone());
                }
            }
        })
        .await?;
        let ended = Ended {
            how: finished.end,
            well: finished.status.success(),
            finished,
        };
        Ok((ended, parsed))
    }

    /// The program and we answer each other until it is done.
    async fn converse(&self, prompt: String, trace: Trace) -> std::io::Result<(Ended, Parsed)> {
        let Self {
            agent,
            task,
            live,
            cancel,
            ..
        } = self;
        let mut command = vendor(agent.cli.id, &agent.program);
        command.current_dir(&task.workdir);
        let waiting = self.waiting();
        if agent.cli.id == "agy" {
            let home = agent.home.user.as_deref();
            let home = home.ok_or_else(|| std::io::Error::other("there is no home folder"))?;
            // Dropped after the program has ended, also when this is given up.
            let folder = agy::Folder::new(home, task.access)?;
            command.args(agy::server_args(&folder));
            let turn = async |peer: &mut Peer| {
                agy::talk(peer, task, prompt, live, &waiting, &folder, cancel).await
            };
            return self.talked(command, Rpc::Said, trace, &waiting, turn).await;
        }
        command.args(codex::server_args(task));
        // As with the folder above.
        let mut left = codex::set_apart(&mut command, task)?;
        let turn = async |peer: &mut Peer| {
            let order = codex::Order {
                task,
                prompt,
                files: self.files,
            };
            codex::talk(peer, order, self.live, &waiting, &mut left, self.cancel).await
        };
        self.talked(command, Rpc::Unsaid, trace, &waiting, turn)
            .await
    }

    async fn talked(
        &self,
        command: Command,
        version: Rpc,
        mut trace: Trace,
        waiting: &AtomicUsize,
        turn: impl AsyncFnOnce(&mut Peer) -> Parsed,
    ) -> std::io::Result<(Ended, Parsed)> {
        let busy = || waiting.load(Relaxed) > 0;
        let limits = self.limits(&busy);
        let talked = rpc::converse(command, version, limits, |line| trace.add(line), turn).await;
        let (finished, parsed) = talked?;
        let how = match finished.end {
            _ if parsed.cancelled => End::Cancelled,
            // The talk was over, and only the program did not end.
            End::Cancelled => End::Exited,
            end => end,
        };
        let ended = Ended {
            how,
            // It says itself how the work ended.
            well: parsed.finished || finished.status.success(),
            finished,
        };
        Ok((ended, parsed))
    }

    /// Beside the work, which does not wait for it.
    async fn warn_when_stuck(&self) {
        let Self { agent, task, .. } = self;
        // A conversation that goes on has been through this.
        if agent.cli.id != "codex" || task.resume.is_some() {
            return;
        }
        let codex = vendor(agent.cli.id, &agent.program);
        if let Some(why) = codex::stuck(codex, task, self.files).await {
            self.live.notice(format!(
                "codex can run no command within its limits here, so each one fails or needs your yes: {}",
                clip(&why, MAX_REFUSAL)
            ));
        }
    }

    /// Counts what the program waits for. It is silent meanwhile, and the time is not its own.
    fn waiting(&self) -> Arc<AtomicUsize> {
        let tools = self.task.tools.as_ref();
        tools.map_or_else(Arc::default, |tools| Arc::clone(&tools.running))
    }

    fn result(
        &self,
        ended: Ended,
        parsed: Parsed,
        trace_path: Option<PathBuf>,
    ) -> Result<DelegationResult> {
        let Ended {
            how,
            well,
            finished,
        } = ended;
        let CliAgent { cli, idle, .. } = self.agent;
        let id = cli.id;
        let answered = !parsed.summary.trim().is_empty();
        // Without an answer the reason why it failed says this.
        if let Some(refused) = refusals(&parsed.denied).filter(|_| answered) {
            self.live.notice(format!(
                "{id} went on without this, because it was not allowed: {refused}"
            ));
        }
        let status = match how {
            End::Cancelled => DelegateStatus::Cancelled,
            End::TimedOut | End::Stalled => DelegateStatus::TimedOut,
            End::Exited if well && parsed.finished && parsed.error.is_none() && answered => {
                DelegateStatus::Completed
            }
            End::Exited => DelegateStatus::Failed,
        };
        let mut summary = parsed.summary;
        if status == DelegateStatus::TimedOut {
            let (why, limit) = if how == End::Stalled {
                ("went silent for", *idle)
            } else {
                ("ran longer than", self.task.timeout)
            };
            let waiting = match parsed.waits {
                0 => "",
                _ => " while it waited for its provider",
            };
            summary = format!(
                "{id} {why} {} minutes and was stopped{waiting}.\n\n{summary}",
                limit.as_secs() / 60
            );
        }
        if status == DelegateStatus::Failed {
            let stderr = clip(finished.stderr.trim(), 4 << 10);
            // Of a run that was cut off this is all there is.
            let said = (!parsed.finished || parsed.error.is_none()).then_some(summary);
            let why = match parsed.error {
                Some(error) => error,
                None if !well && stderr.is_empty() => {
                    format!("{id} ended and gave no reason ({}).", finished.status)
                }
                None if !well => stderr,
                None if !parsed.finished => {
                    format!(
                        "{id} stopped before it was done, so this is not its whole answer. {stderr}"
                    )
                }
                None => {
                    let refused = refusals(&parsed.denied)
                        .map(|refused| format!(" after it was refused: {refused}"))
                        .unwrap_or_default();
                    format!("{id} ended without a final answer{refused}\n{stderr}")
                }
            };
            if parsed.auth_failed || is_auth_failure(&why) {
                return Err(Error::Credential(format!(
                    "{id} is not signed in, or its sign-in ran out. {} fixes that.",
                    cli.login
                )));
            }
            let why: Vec<&str> = why.lines().filter(|l| !l.trim().is_empty()).collect();
            summary = format!("{}\n\n{}", why.join("\n"), said.unwrap_or_default());
            summary.truncate(summary.trim_end().len());
        }
        let status = match status {
            DelegateStatus::Failed | DelegateStatus::TimedOut if parsed.waits > 0 => {
                DelegateStatus::Unreachable
            }
            status => status,
        };
        Ok(DelegationResult {
            agent: id.into(),
            status,
            summary,
            session_ref: parsed.session,
            usage: parsed.usage,
            exit_code: finished.status.code(),
            trace_path,
            lost: parsed.lost,
        })
    }

    fn limits<'b>(&'b self, busy: &'b (dyn Fn() -> bool + Sync)) -> Limits<'b> {
        Limits {
            idle: Some(self.agent.idle),
            busy,
            family: self.task.tools.as_ref().map(|tools| &tools.family),
            ..Limits::total(self.task.timeout)
        }
    }
}

#[cfg(test)]
mod tests;
