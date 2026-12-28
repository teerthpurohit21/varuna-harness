//! Wrapped vendor agents: `claude -p`, `codex exec`, `agy -p`.

pub mod account;
mod approve;
mod deny;
mod parse;

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use super::{effort, install};
use crate::process::{self, End, Limits, clip};
use crate::protocol::{
    AgentBackend, DelegateAccess, DelegateStatus, Delegation, DelegationResult, LiveSink,
};
use crate::{Error, Result};
pub use approve::Approve;
use parse::Parsed;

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
/// Ordinary builds and tests, which an agent that edits freely may run without a question.
const BUILDS: [&str; 15] = [
    "cargo build",
    "cargo check",
    "cargo test",
    "cargo clippy",
    "cargo fmt",
    "npm test",
    "npm run",
    "pnpm test",
    "pnpm run",
    "pytest",
    "python -m pytest",
    "go build",
    "go test",
    "go vet",
    "make",
];
/// Only looks, which our own rules know without a list.
const LOOKS: [&str; 3] = ["git status", "git diff", "git log"];

/// `BUILDS` as rules of ours.
pub fn builds() -> impl Iterator<Item = String> {
    let rules = |build| [format!("bash({build})"), format!("bash({build} *)")];
    BUILDS.into_iter().flat_map(rules)
}

struct Cli {
    id: &'static str,
    family: &'static str,
    login: &'static str,
    asks: bool,
    args: fn(&Delegation) -> Vec<OsString>,
    /// Otherwise the prompt is the last argument.
    stdin_prompt: bool,
    parse: fn(&Value, &mut Parsed, &LiveSink),
}

static CLIS: [Cli; 3] = [
    Cli {
        id: "claude",
        family: "anthropic",
        login: "`claude auth login`",
        asks: true,
        args: claude_args,
        stdin_prompt: true,
        parse: parse::claude,
    },
    Cli {
        id: "codex",
        family: "openai",
        login: "`codex login`",
        asks: false,
        args: codex_args,
        stdin_prompt: true,
        parse: parse::codex,
    },
    Cli {
        id: "agy",
        family: "google",
        login: "`agy login`",
        asks: false,
        args: agy_args,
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
    args.extend(deny::claude_args(&task.deny, &task.workdir));
    let mut allowed = Vec::new();
    if free {
        let commands = BUILDS.iter().chain(&LOOKS);
        allowed.extend(commands.map(|command| format!("Bash({command}:*)")));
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

fn codex_args(task: &Delegation) -> Vec<OsString> {
    let sandbox = match task.access {
        DelegateAccess::ReadOnly | DelegateAccess::Ask => "read-only",
        DelegateAccess::WorkspaceWrite => "workspace-write",
    };
    let mut args: Vec<OsString> = vec![
        "exec".into(),
        "--json".into(),
        "-C".into(),
        task.workdir.clone().into(),
    ];
    args.extend(["--sandbox", sandbox, "--skip-git-repo-check"].map(OsString::from));
    if let Some(tools) = &task.tools {
        // Values are TOML, and a JSON string or list is one too.
        for (key, value) in [
            ("command", json!(tools.command)),
            ("args", json!(tools.args)),
            ("tool_timeout_sec", json!(task.timeout.as_secs())),
            ("default_tools_approval_mode", json!("approve")),
        ] {
            args.push("-c".into());
            args.push(format!("mcp_servers.varuna.{key}={value}").into());
        }
    }
    let (model, effort) = effort::of_agent(task.model.as_deref());
    args.extend(model.map(|m| format!("--model={m}").into()));
    if let Some(effort) = effort {
        args.push("-c".into());
        args.push(format!("model_reasoning_effort=\"{effort}\"").into());
    }
    // `resume` has no --sandbox of its own, so the flags above must come first.
    match &task.resume {
        Some(id) => args.extend(["resume", id, "-"].map(OsString::from)),
        None => args.push("-".into()),
    }
    args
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

fn prompt(cli: &Cli, task: &Delegation) -> String {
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
    // agy's plan mode otherwise writes a plan file and waits for an approval nobody can give.
    if cli.id == "agy" && task.access != DelegateAccess::WorkspaceWrite {
        prompt.push_str("\n\nPut the complete answer in your reply. Do not write a plan file or ask for approval.");
    }
    if cli.id == "agy" && task.access == DelegateAccess::WorkspaceWrite {
        prompt.push_str(
            "\n\nShell commands are refused here, even `ls`, and a refused one ends your run. \
            Use only your file tools to look, search and edit. The harness runs the checks after you.",
        );
    }
    prompt
}

struct CliAgent {
    cli: &'static Cli,
    program: PathBuf,
    idle: Duration,
}

pub fn all() -> Vec<Arc<dyn AgentBackend>> {
    CLIS.iter()
        .map(|cli| {
            Arc::new(CliAgent {
                cli,
                program: cli.id.into(),
                idle: IDLE_LIMIT,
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
        "codex" => name == "CODEX_API_KEY",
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
    let base = match crate::vcs::git::run(workdir, &["rev-parse", "--git-common-dir"]).await {
        Ok(dir) => workdir.join(dir),
        Err(_) => workdir.to_path_buf(),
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

async fn open_trace(workdir: &Path, agent: &str) -> Option<(PathBuf, std::fs::File)> {
    let dir = trace_dir(workdir).await;
    std::fs::create_dir_all(&dir).ok()?;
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
        if self.cli.stdin_prompt {
            usize::MAX
        } else {
            MAX_ARGUMENT
        }
    }

    fn asks(&self) -> bool {
        self.cli.asks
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
        let mut command = vendor(id, &self.program);
        command
            .args((self.cli.args)(&task))
            .current_dir(&task.workdir);
        let prompt = prompt(self.cli, &task);
        let input = if self.cli.stdin_prompt {
            Some(prompt.into_bytes())
        } else if prompt.len() > MAX_ARGUMENT + FRAME {
            return Err(Error::Other(format!(
                "This task is too long for {id}: {} KiB, and it takes {}. Name files instead of quoting them, split the task, or give it to claude or codex.",
                prompt.len() >> 10,
                MAX_ARGUMENT >> 10
            )));
        } else {
            command.arg(format!("--print={prompt}"));
            None
        };
        let untold = deny::untold(id, &task.deny, &task.workdir);
        // A conversation that goes on has been through this.
        if task.resume.is_none() && !untold.is_empty() {
            live.notice(format!(
                "{id} cannot be told about these deny rules, so it may not follow them: {}",
                untold.join(", ")
            ));
        }

        let (trace_path, mut trace) = open_trace(&task.workdir, id).await.unzip();
        let mut traced = 0;
        let mut parsed = Parsed::default();
        let waiting = task.tools.as_ref().map(|t| Arc::clone(&t.running));
        let finished = process::lines(
            command,
            input,
            Limits {
                total: task.timeout,
                idle: Some(self.idle),
                busy: &|| waiting.as_ref().is_some_and(|n| n.load(Relaxed) > 0),
                family: task.tools.as_ref().map(|tools| &tools.family),
            },
            &cancel,
            |line| {
                if let Some(file) = trace.as_mut().filter(|_| traced < MAX_TRACE) {
                    traced += line.len() + 1;
                    let _ = file.write_all(line).and_then(|()| file.write_all(b"\n"));
                }
                if let Ok(event) = serde_json::from_slice::<Value>(line) {
                    let known = parsed.session.is_some();
                    (self.cli.parse)(&event, &mut parsed, &live);
                    if let (false, Some(id), Some(started)) =
                        (known, &parsed.session, &task.started)
                    {
                        // Nobody listening just means nobody needs it early.
                        let _ = started.send(id.clone());
                    }
                }
            },
        )
        .await
        .map_err(|e| {
            Error::Other(format!(
                "could not run {id}: {e}. Install it or put it on PATH."
            ))
        })?;

        let answered = !parsed.summary.trim().is_empty();
        // Without an answer the reason why it failed says this.
        if let Some(refused) = refusals(&parsed.denied).filter(|_| answered) {
            live.notice(format!(
                "{id} went on without this, because it was not allowed: {refused}"
            ));
        }
        let status = match finished.end {
            End::Cancelled => DelegateStatus::Cancelled,
            End::TimedOut | End::Stalled => DelegateStatus::TimedOut,
            End::Exited
                if finished.status.success()
                    && parsed.finished
                    && parsed.error.is_none()
                    && answered =>
            {
                DelegateStatus::Completed
            }
            End::Exited => DelegateStatus::Failed,
        };
        let mut summary = parsed.summary;
        if status == DelegateStatus::TimedOut {
            let (why, limit) = if finished.end == End::Stalled {
                ("went silent for", self.idle)
            } else {
                ("ran longer than", task.timeout)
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
                None if !finished.status.success() && stderr.is_empty() => {
                    format!("{id} ended and gave no reason ({}).", finished.status)
                }
                None if !finished.status.success() => stderr,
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
                    self.cli.login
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
        })
    }
}

#[cfg(test)]
mod tests;
