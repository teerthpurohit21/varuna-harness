//! `varuna eval`: runs a frozen suite through the real engine and records what happened. A suite holds shell
//! commands, so running one means trusting it. It reports runs; it never claims a benchmark score.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::future::BoxFuture;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use crate::config::{self, Config, Mode, VerifyConfig};
use crate::engine::router::{Router, Target};
use crate::engine::{Engine, Options, Stop, TurnOutcome};
use crate::extend::skills::{Dirs, SkillSet};
use crate::permissions::DenyAll;
use crate::process::clip;
use crate::protocol::{LiveSink, Role, Usage};
use crate::session::{CostRecord, Event, SessionStore};
use crate::vcs::git;
use crate::verify::{Evidence, Ladder, Status, verdict};
use crate::workspace::{STATE_DIR, Workspace};
use crate::{BackendErrorKind, Error, Result, auth, cli, redaction};

/// Bump when a field changes meaning.
const SCHEMA_VERSION: u32 = 1;
const DEFAULT_TIMEOUT_SECS: u64 = 900;
const NOT_COPIED: [&str; 4] = [".git", STATE_DIR, "target", "node_modules"];
const MAX_NOTE: usize = 4_000;

#[derive(clap::Args)]
pub struct Args {
    /// TOML file with [[case]] tables: id, prompt, files or repo, verify, timeout_secs
    suite: PathBuf,
    /// Add the result lines to this file. Default: print them
    #[arg(long, value_name = "JSONL")]
    out: Option<PathBuf>,
    /// provider/model or an agent. Repeat it to run the suite on several
    #[arg(id = "model", short, long, value_name = "SPEC")]
    models: Vec<String>,
    /// Run every case this many times
    #[arg(long, default_value_t = 1, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    repeat: u32,
    /// Runs at the same time
    #[arg(long, default_value_t = 1, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=64))]
    parallel: u32,
    /// Keep each run's working directory
    #[arg(long)]
    keep: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Suite {
    /// Permission rules such as `bash(cargo test*)`. Whatever they do not cover is denied, never asked.
    #[serde(default)]
    allow: Vec<String>,
    #[serde(rename = "case")]
    cases: Vec<Case>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    id: String,
    prompt: String,
    /// Path to content, written over `repo` when both are given.
    #[serde(default)]
    files: BTreeMap<String, String>,
    /// A local directory to copy, relative to the suite file.
    #[serde(default)]
    repo: Option<PathBuf>,
    /// Shell command that decides pass or fail.
    verify: String,
    /// Files and folders of the case that decide too. They are put back as they were before `verify` runs.
    /// Unset: the files that `judges_by_name` knows and the prompt does not name.
    #[serde(default)]
    protected: Option<Vec<String>>,
    #[serde(default)]
    timeout_secs: Option<u64>,
}

impl Suite {
    fn parse(text: &str) -> Result<Self> {
        let suite: Self = toml::from_str(text).map_err(|e| Error::Config(e.to_string()))?;
        if suite.cases.is_empty() {
            return Err(Error::Config("the suite has no [[case]]".into()));
        }
        let mut seen = HashSet::new();
        for case in &suite.cases {
            let empty = [&case.id, &case.prompt, &case.verify]
                .iter()
                .any(|s| s.trim().is_empty());
            if empty {
                return Err(Error::Config(format!(
                    "case '{}': id, prompt and verify must not be empty",
                    case.id
                )));
            }
            if !seen.insert(&case.id) {
                return Err(Error::Config(format!(
                    "case '{}' appears twice; ids must be unique",
                    case.id
                )));
            }
        }
        Ok(suite)
    }
}

/// A file that decides about a run, as the case has it.
struct Judge {
    name: String,
    bytes: Vec<u8>,
    permissions: std::fs::Permissions,
}

/// `tests/a.py`, `calc_test.go` or `check.sh`.
fn judges_by_name(path: &str) -> bool {
    let mut words = path.split(|c: char| !c.is_alphanumeric());
    words.any(|word| {
        let word = word.to_lowercase();
        ["test", "tests", "spec", "check", "verify"].contains(&word.as_str())
    })
}

impl Case {
    fn prompt_names(&self, path: &str) -> bool {
        let name = path.rsplit('/').next().unwrap_or(path);
        self.prompt.contains(name)
    }

    /// Read from a fresh copy of the case, before a model has seen it.
    async fn judges(&self, root: &Path) -> Result<Vec<Judge>> {
        let tracked = git::run(root, &["ls-files", "-z"]).await?;
        let mut files: BTreeSet<&str> = tracked.split('\0').collect();
        files.extend(self.files.keys().map(String::as_str));
        files.retain(|file| {
            let meta = root.join(file).symlink_metadata();
            meta.is_ok_and(|m| m.is_file())
        });
        let within =
            |file: &str, name: &String| Path::new(file).starts_with(name.trim_start_matches("./"));
        for name in self.protected.iter().flatten() {
            if !files.iter().any(|file| within(file, name)) {
                return Err(Error::Config(format!(
                    "case '{}': `protected` names '{name}', which the case does not have",
                    self.id
                )));
            }
        }
        files.retain(|file| match &self.protected {
            Some(names) => names.iter().any(|name| within(file, name)),
            None => judges_by_name(file) && !self.prompt_names(file),
        });
        let read = |file: &str| {
            let path = root.join(file);
            Ok(Judge {
                name: file.to_owned(),
                bytes: std::fs::read(&path)?,
                permissions: path.metadata()?.permissions(),
            })
        };
        files.into_iter().map(read).collect()
    }

    /// Files that `verify` uses and the model may rewrite, although the author may not have meant that.
    fn unprotected(&self, root: &Path, judges: &[Judge]) -> Vec<&str> {
        if self.protected.is_some() {
            return Vec::new();
        }
        let words = self
            .verify
            .split(|c: char| c.is_whitespace() || ";&|()'\"".contains(c))
            // A runner reads a file of its own that says what to run.
            .map(|word| match word {
                "make" => "Makefile",
                "npm" | "pnpm" | "yarn" | "bun" => "package.json",
                word => word.trim_start_matches("./"),
            });
        words
            .filter(|word| !word.is_empty() && root.join(word).is_file())
            .filter(|word| !self.prompt_names(word) && judges.iter().all(|j| j.name != *word))
            .collect()
    }
}

/// Put the judging files back. Returns those the run had changed.
// shortcut: files the model adds next to them stay, start from a clean folder if a run ever passes that way.
fn restore(judges: &[Judge], workspace: &Workspace) -> Result<Vec<String>> {
    let mut changed = Vec::new();
    for judge in judges {
        let path = workspace.resolve(&judge.name)?;
        if std::fs::read(&path).is_ok_and(|now| now == judge.bytes) {
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, &judge.bytes)?;
        std::fs::set_permissions(&path, judge.permissions.clone())?;
        changed.push(judge.name.clone());
    }
    Ok(changed)
}

/// Model backends are comparable with each other. Vendor agents run their own loop and are not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum Class {
    Model,
    Agent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum RunOutcome {
    Passed,
    Failed,
    /// Login, network, rate limit, missing tool or a timeout. Says nothing about the model.
    Infrastructure,
    Inconclusive,
}

#[derive(Debug, Serialize)]
struct Record {
    schema_version: u32,
    recorded_at: chrono::DateTime<chrono::Utc>,
    varuna_version: &'static str,
    suite_sha256: String,
    settings_sha256: String,
    settings: Value,
    case: String,
    /// 1-based, for `--repeat`.
    repetition: u32,
    model: String,
    backend_class: Class,
    outcome: RunOutcome,
    reason: String,
    /// Null when the turn ended in an error.
    stop: Option<Stop>,
    /// The deciding command. Null when it was not reached.
    verify: Option<Evidence>,
    /// Files that decide about the run and that the run had changed. They were put back first.
    restored: Vec<String>,
    /// Varuna's own checks during the run.
    checks: Option<Status>,
    #[serde(flatten)]
    metrics: Metrics,
    latency_ms: u64,
    session: Option<PathBuf>,
    /// Only with `--keep`.
    run_dir: Option<PathBuf>,
}

/// Read from the durable events, not from anything the model said.
#[derive(Debug, Default, PartialEq, Serialize)]
struct Metrics {
    /// Model calls that got a reply. Null for vendor agents: their steps are not visible.
    steps: Option<usize>,
    /// Times changed work was handed in and checked.
    attempts: usize,
    recoveries: usize,
    escalations: usize,
    permission_denials: usize,
    context_resets: usize,
    /// Null when nothing reported usage.
    tokens: Option<Usage>,
    /// Exact decimal. Null when any part of the cost is unknown, never zero.
    cost_usd: Option<String>,
    first_pass_ms: Option<u64>,
}

type MakeEngine = Arc<dyn Fn(Options) -> BoxFuture<'static, Result<Engine>> + Send + Sync>;

/// Everything the runs share.
struct Bench {
    suite: Suite,
    suite_sha256: String,
    /// `repo` paths are relative to this.
    base: PathBuf,
    config: Config,
    /// See `users_prompt`.
    users_prompt: String,
    secrets: Vec<String>,
    /// Sessions outlive the run directories.
    sessions: PathBuf,
    keep: bool,
    engine: MakeEngine,
}

struct Job<'a> {
    case: &'a Case,
    model: &'a str,
    class: Class,
    repetition: u32,
}

/// Returns whether every run finished and passed.
pub async fn run(
    args: Args,
    overrides: &[String],
    sessions: &Path,
    cancel: &CancellationToken,
) -> Result<bool> {
    let text = std::fs::read_to_string(&args.suite)
        .map_err(|e| Error::Config(format!("{}: {e}", args.suite.display())))?;
    let suite =
        Suite::parse(&text).map_err(|e| Error::Config(format!("{}: {e}", args.suite.display())))?;
    // User and command-line settings only: the current project's own must not leak into the cases.
    let nowhere = tempfile::tempdir()?;
    let nowhere = Workspace::at(nowhere.path())?;
    let config = config::load(&nowhere, overrides, false)?.config;
    let models = match args.models.is_empty() {
        true => vec![Router::new(config.clone()).await?.main().label().to_owned()],
        false => args.models,
    };
    let base = crate::workspace::real_path(&args.suite)?
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let mut out: Box<dyn Write> = match &args.out {
        Some(path) => Box::new(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .map_err(|e| Error::Config(format!("{}: {e}", path.display())))?,
        ),
        None => Box::new(std::io::stdout()),
    };
    let bench = Bench {
        suite,
        suite_sha256: sha256(text.as_bytes()),
        base,
        users_prompt: users_prompt(&nowhere, &config),
        config,
        secrets: auth::known_secrets(),
        sessions: sessions.to_path_buf(),
        keep: args.keep,
        engine: Arc::new(|options| Box::pin(Engine::new(options))),
    };
    let records = bench
        .run_all(
            &models,
            args.repeat,
            args.parallel as usize,
            &mut out,
            cancel,
        )
        .await?;
    let planned = bench.suite.cases.len() * models.len() * args.repeat as usize;
    if records.len() < planned {
        eprintln!(
            "\nStopped early: {} of {planned} runs were recorded.",
            records.len()
        );
    }
    eprint!("{}", table(&records));
    Ok(records.len() == planned && records.iter().all(|r| r.outcome == RunOutcome::Passed))
}

/// What this user adds to every prompt: their own instructions and the list of their skills.
fn users_prompt(nowhere: &Workspace, config: &Config) -> String {
    let own = Dirs::from_env().active_claude();
    let own = own.and_then(|dir| std::fs::read_to_string(dir.join("CLAUDE.md")).ok());
    own.unwrap_or_default() + &SkillSet::discover(nowhere, config, false).index(usize::MAX)
}

impl Bench {
    /// Writes each line as soon as its run ends, so stopping keeps the finished ones.
    async fn run_all(
        &self,
        models: &[String],
        repeat: u32,
        parallel: usize,
        out: &mut (impl Write + ?Sized),
        cancel: &CancellationToken,
    ) -> Result<Vec<Record>> {
        let mut jobs = Vec::new();
        for repetition in 1..=repeat {
            for case in &self.suite.cases {
                for model in models {
                    let class = match Target::parse(model)? {
                        Target::Model(_) => Class::Model,
                        Target::Agent(_) => Class::Agent,
                    };
                    jobs.push(Job {
                        case,
                        model,
                        class,
                        repetition,
                    });
                }
            }
        }
        // A broken case must show up before anything is paid for.
        for case in &self.suite.cases {
            let dir = prepare(case, &self.base).await?;
            let judges = case.judges(dir.path()).await?;
            let open = case.unprotected(dir.path(), &judges);
            if !open.is_empty() {
                eprintln!(
                    "case '{}': `verify` uses {}, which the model can change. Add it to `protected`, or set `protected = []` if changing it is the task.",
                    case.id,
                    open.join(", ")
                );
            }
        }
        let mut runs = futures::stream::iter(jobs)
            .map(|job| self.run_one(job, cancel))
            .buffer_unordered(parallel);
        let mut records = Vec::new();
        let mut broken = None;
        while let Some(record) = runs.next().await {
            let Some(record) = record else { continue };
            let line = redaction::redact_value(&serde_json::to_value(&record)?, &self.secrets);
            if let Err(error) = out
                .write_all(format!("{line}\n").as_bytes())
                .and_then(|()| out.flush())
            {
                // Let the other runs stop their children before giving up.
                cancel.cancel();
                broken = broken.or(Some(error));
                continue;
            }
            eprintln!("{}", progress(&record));
            records.push(record);
        }
        broken.map_or(Ok(records), |e| Err(e.into()))
    }

    fn settings(&self) -> Config {
        let mut config = self.config.clone();
        config.model = None;
        config.mode = Mode::AcceptEdits;
        config.require_plan = false;
        config.permissions.allow = self.suite.allow.clone();
        config.mcp.clear();
        // It would silently replace the model under test.
        config.roles.remove(&Role::Edit);
        config
    }

    /// `None` when the user stopped it: a half-finished run is not a result.
    async fn run_one(&self, job: Job<'_>, cancel: &CancellationToken) -> Option<Record> {
        if cancel.is_cancelled() {
            return None;
        }
        let settings = self.settings();
        let mut record = Record {
            schema_version: SCHEMA_VERSION,
            recorded_at: chrono::Utc::now(),
            varuna_version: env!("CARGO_PKG_VERSION"),
            suite_sha256: self.suite_sha256.clone(),
            settings_sha256: sha256((json!(settings).to_string() + &self.users_prompt).as_bytes()),
            settings: json!({
                "max_steps": settings.max_steps,
                "escalate_after": settings.escalate_after,
                "roles": settings.roles,
                "users_prompt_sha256": sha256(self.users_prompt.as_bytes()),
            }),
            case: job.case.id.clone(),
            repetition: job.repetition,
            model: job.model.into(),
            backend_class: job.class,
            outcome: RunOutcome::Infrastructure,
            reason: String::new(),
            stop: None,
            verify: None,
            restored: Vec::new(),
            checks: None,
            metrics: Metrics::default(),
            latency_ms: 0,
            session: None,
            run_dir: None,
        };
        let config = Config {
            model: Some(job.model.into()),
            ..settings
        };
        if let Err(error) = self.fill(&mut record, &job, config, cancel).await {
            record.reason = clip(&error.to_string(), MAX_NOTE);
        }
        (!cancel.is_cancelled()).then_some(record)
    }

    /// An `Err` is always the harness's own trouble, so the record stays `Infrastructure`.
    async fn fill(
        &self,
        record: &mut Record,
        job: &Job<'_>,
        config: Config,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let dir = prepare(job.case, &self.base).await?;
        let workspace = Workspace::at(dir.path())?;
        let judges = job.case.judges(workspace.root()).await?;
        let _dir = match self.keep {
            true => {
                record.run_dir = Some(dir.keep());
                None
            }
            false => Some(dir),
        };
        let limit = Duration::from_secs(job.case.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS));
        let mut engine = (self.engine)(Options {
            workspace: workspace.clone(),
            config,
            // In memory only: the directory is ours and is gone afterwards.
            trusted: true,
            store: SessionStore::new(&self.sessions, self.secrets.clone()),
            resume: None,
            approver: Arc::new(DenyAll),
            // What one user allowed must not change what is measured.
            saved: None,
            live: LiveSink::null(),
        })
        .await?;
        record.session = Some(engine.session.path().to_path_buf());

        let started = Instant::now();
        let stop = cancel.child_token();
        let mut timed_out = false;
        let ended = {
            let turn = engine.turn(&job.case.prompt, &stop);
            tokio::pin!(turn);
            tokio::select! {
                biased;
                ended = &mut turn => ended,
                () = tokio::time::sleep(limit) => {
                    timed_out = true;
                    stop.cancel();
                    turn.await
                }
            }
        };
        record.latency_ms = started.elapsed().as_millis() as u64;
        record.metrics = measure(engine.session.events(), job.class);
        if timed_out {
            // The call that was cut off costs something too, but nobody said how much.
            record.metrics.cost_usd = None;
        }
        if let Ok(done) = &ended {
            record.stop = Some(done.stop);
            record.checks = Some(done.checks);
        }
        let switched = switched_provider(engine.session.events());
        drop(engine);
        if cancel.is_cancelled() {
            return Ok(());
        }
        let limited = timed_out.then_some(limit);
        if let Some((outcome, reason)) = unusable(&ended, limited, switched) {
            (record.outcome, record.reason) = (outcome, clip(&reason, MAX_NOTE));
            return Ok(());
        }
        record.restored = restore(&judges, &workspace)?;
        let command = VerifyConfig {
            test: Some(job.case.verify.clone()),
            timeout_secs: Some(limit.as_secs().max(1)),
            ..VerifyConfig::default()
        };
        let evidence = Ladder::new(workspace.clone(), command)
            .tests(&[], None, cancel)
            .await
            .pop();
        if let Some(evidence) = evidence {
            (record.outcome, record.reason) = judge(&evidence, &job.case.verify, workspace.root());
            if !record.restored.is_empty() {
                record.reason.push_str(&format!(
                    "; put back first, because the run had changed it: {}",
                    record.restored.join(", ")
                ));
            }
            record.verify = Some(evidence);
        }
        Ok(())
    }
}

/// Why a run cannot be judged at all, if it cannot. Its `verify` command is then not run.
fn unusable(
    ended: &Result<TurnOutcome>,
    timed_out: Option<Duration>,
    switched: bool,
) -> Option<(RunOutcome, String)> {
    if let Some(limit) = timed_out {
        let reason = format!("no result within {}s", limit.as_secs());
        return Some((RunOutcome::Infrastructure, reason));
    }
    match ended {
        Err(
            error @ Error::Backend {
                kind: BackendErrorKind::ContextOverflow,
                ..
            },
        ) => Some((RunOutcome::Inconclusive, error.to_string())),
        Err(error) => Some((RunOutcome::Infrastructure, error.to_string())),
        Ok(done) if done.stop == Stop::AgentFailed => Some((
            RunOutcome::Inconclusive,
            format!("the agent did not finish: {}", done.text),
        )),
        Ok(_) if switched => Some((
            RunOutcome::Infrastructure,
            "the model became unavailable and another provider finished the run".into(),
        )),
        Ok(_) => None,
    }
}

fn judge(evidence: &Evidence, command: &str, root: &Path) -> (RunOutcome, String) {
    let outcome = match evidence.status {
        Status::Passed => RunOutcome::Passed,
        Status::Failed if module_missing(command, &evidence.output) => RunOutcome::Infrastructure,
        Status::Failed | Status::FailedBefore => RunOutcome::Failed,
        // Exit 126 or 127. A script the task was meant to create is the model's miss, not ours.
        Status::Unavailable if names_missing_file(command, root) => RunOutcome::Failed,
        Status::Unavailable => RunOutcome::Infrastructure,
        Status::Skipped | Status::TimedOut | Status::Signalled | Status::Inconclusive => {
            RunOutcome::Inconclusive
        }
    };
    let status = format!("{:?}", evidence.status).to_lowercase();
    let reason = match evidence.exit_code {
        Some(code) => format!("verify {status} with exit code {code}"),
        None => format!("verify {status}"),
    };
    (outcome, reason)
}

/// `python -m pytest` without pytest exits 1, like a failing test does.
fn module_missing(command: &str, output: &str) -> bool {
    let words: Vec<&str> = command.split_whitespace().collect();
    words
        .windows(2)
        .any(|w| w[0] == "-m" && output.contains(&format!("No module named {}", w[1])))
}

/// The command names a file in the run directory that is missing or cannot be executed.
fn names_missing_file(command: &str, root: &Path) -> bool {
    command
        .split(|c: char| c.is_whitespace() || ";&|()".contains(c))
        .filter(|word| word.contains('/') && !word.starts_with(['/', '-', '$', '~']))
        .any(|word| {
            let path = root.join(word);
            !path.exists() || (word.starts_with("./") && !executable(&path))
        })
}

#[cfg(unix)]
fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn executable(path: &Path) -> bool {
    path.is_file()
}

fn switched_provider(events: &[Event]) -> bool {
    events
        .iter()
        .any(|e| e.kind == "routing" && e.payload["trigger"] == "availability")
}

fn measure(events: &[Event], class: Class) -> Metrics {
    let of = |kind: &'static str| events.iter().filter(move |e| e.kind == kind);
    let costs: Vec<CostRecord> = of("cost_recorded")
        .filter_map(|e| serde_json::from_value(e.payload.clone()).ok())
        .collect();
    let mut tokens = Usage::default();
    costs.iter().for_each(|c| tokens += c.usage);

    let escalations = of("escalated").count();
    let context_resets = of("context_reset").count();
    let cost: Option<Decimal> = costs
        .iter()
        .map(|c| match &c.cost_usd {
            Some(usd) => Decimal::from_str_exact(usd).ok(),
            None => (c.billing == "local").then_some(Decimal::ZERO),
        })
        .sum();

    // The checks after each single edit carry the id of that call.
    let finished = || of("verification").filter(|e| e.payload["call_id"].is_null());
    let start = of("user_message").next().map(|e| e.recorded_at);
    let first_pass = finished().find(|e| {
        serde_json::from_value::<Vec<Evidence>>(e.payload["evidence"].clone())
            .is_ok_and(|evidence| verdict(&evidence) == Status::Passed)
    });
    Metrics {
        steps: (class == Class::Model).then(|| of("assistant_message").count()),
        attempts: finished().count(),
        recoveries: of("recovery").count(),
        escalations,
        permission_denials: of("permission")
            .filter(|e| {
                let decision = e.payload["decision"].as_str().unwrap_or_default();
                decision.to_lowercase().starts_with("den")
            })
            .count(),
        context_resets,
        tokens: (tokens != Usage::default()).then_some(tokens),
        cost_usd: cost
            .filter(|_| !costs.is_empty())
            .map(|c| c.normalize().to_string()),
        first_pass_ms: first_pass.zip(start).map(|(event, start)| {
            (event.recorded_at - start)
                .num_milliseconds()
                .try_into()
                .unwrap_or(0)
        }),
    }
}

/// A fresh directory with the case's files in a new git repository. Deleted on drop.
async fn prepare(case: &Case, base: &Path) -> Result<TempDir> {
    let broken = |e: Error| Error::Config(format!("case '{}': {e}", case.id));
    let dir = tempfile::Builder::new().prefix("varuna-eval-").tempdir()?;
    let workspace = Workspace::at(dir.path())?;
    if let Some(repo) = &case.repo {
        let from = Workspace::at(base.join(repo)).map_err(broken)?;
        copy_tree(from.root(), from.root(), workspace.root()).map_err(broken)?;
    }
    for (name, text) in &case.files {
        write_file(&workspace, name, text).map_err(broken)?;
    }
    cli::prepare_state(&workspace)?;
    let root = workspace.root();
    git::run(root, &["init", "-q", "-b", "main"]).await?;
    git::run(root, &["add", "-A"]).await?;
    let commit = ["commit", "-q", "--allow-empty", "-m", "start"];
    git::run(root, &git::unattended(root, &commit).await).await?;
    Ok(dir)
}

fn write_file(workspace: &Workspace, name: &str, text: &str) -> Result<()> {
    let path = workspace.resolve(name)?;
    let shown = workspace.relative(&path);
    if shown
        .components()
        .next()
        .is_none_or(|c| [".git", STATE_DIR].iter().any(|own| c.as_os_str() == *own))
    {
        return Err(Error::Config(format!("'{name}' is not a usable file path")));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    Ok(std::fs::write(path, text)?)
}

fn copy_tree(repo: &Path, from: &Path, to: &Path) -> Result<()> {
    let refuse = |path: &Path, why: &str| {
        let shown = path.strip_prefix(repo).unwrap_or(path).display();
        Error::Config(format!("cannot copy {shown} from the repo: {why}"))
    };
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        if NOT_COPIED.iter().any(|name| entry.file_name() == *name) {
            continue;
        }
        let (path, copy, kind) = (entry.path(), to.join(entry.file_name()), entry.file_type()?);
        if kind.is_dir() {
            copy_tree(repo, &path, &copy)?;
        } else if kind.is_file() {
            std::fs::copy(&path, &copy)?;
        } else if kind.is_symlink() {
            // A link that leads out would let a run touch files it does not own.
            let inside = crate::workspace::real_path(&path).is_ok_and(|t| t.starts_with(repo));
            let target = std::fs::read_link(&path)?;
            if !inside || target.is_absolute() {
                return Err(refuse(&path, "the link leads outside it"));
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, &copy)?;
            #[cfg(not(unix))]
            return Err(refuse(&path, "links are not supported on this system"));
        } else {
            return Err(refuse(&path, "it is not a regular file"));
        }
    }
    Ok(())
}

fn progress(record: &Record) -> String {
    let reason = record.reason.lines().next().unwrap_or_default();
    format!(
        "{:<14} {} on {} ({:.1}s) {}",
        label(record.outcome),
        record.case,
        record.model,
        record.latency_ms as f64 / 1000.0,
        clip(&cli::ui::plain(reason), 160),
    )
}

fn label(outcome: RunOutcome) -> &'static str {
    match outcome {
        RunOutcome::Passed => "passed",
        RunOutcome::Failed => "FAILED",
        RunOutcome::Infrastructure => "infrastructure",
        RunOutcome::Inconclusive => "inconclusive",
    }
}

fn table(records: &[Record]) -> String {
    let mut rows: BTreeMap<(Class, &str), Vec<&Record>> = BTreeMap::new();
    for record in records {
        rows.entry((record.backend_class, &record.model))
            .or_default()
            .push(record);
    }
    let mut out = String::new();
    for (class, title) in [(Class::Model, "Model"), (Class::Agent, "Vendor agent")] {
        let mut rows = rows
            .iter()
            .filter(|((c, _), _)| *c == class)
            .map(|((_, model), runs)| (model, runs))
            .peekable();
        if rows.peek().is_none() {
            continue;
        }
        out.push_str(&format!(
            "\n{title:<40} {:>6} {:>6} {:>14} {:>12} {:>12}\n",
            "passed", "failed", "infrastructure", "inconclusive", "cost USD"
        ));
        for (model, runs) in rows {
            let count = |outcome| runs.iter().filter(|r| r.outcome == outcome).count();
            let cost = runs
                .iter()
                .map(|r| {
                    let usd = r.metrics.cost_usd.as_deref()?;
                    Decimal::from_str_exact(usd).ok()
                })
                .sum::<Option<Decimal>>();
            out.push_str(&format!(
                "{model:<40} {:>6} {:>6} {:>14} {:>12} {:>12}\n",
                count(RunOutcome::Passed),
                count(RunOutcome::Failed),
                count(RunOutcome::Infrastructure),
                count(RunOutcome::Inconclusive),
                cost.map_or("unknown".into(), |c| c.normalize().to_string()),
            ));
        }
        if class == Class::Agent {
            out.push_str(
                "Vendor agents run their own loop, so they are not part of any model comparison.\n",
            );
        }
    }
    out.push_str("\nResults are only comparable for the same suite and settings.\n");
    out
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use async_trait::async_trait;
    use tokio::sync::Notify;

    use super::*;
    use crate::protocol::*;

    pub(crate) type Script = Vec<Result<BackendEvent>>;

    /// Plays one script per request. A script without a `Stop` hangs, after telling `hung`.
    #[derive(Default)]
    pub(crate) struct Fake {
        replies: Mutex<VecDeque<Script>>,
        pub(crate) seen: Mutex<Vec<Request>>,
        pub(crate) hung: Arc<Notify>,
    }

    impl Fake {
        pub(crate) fn new(replies: Vec<Script>) -> Self {
            Self {
                replies: Mutex::new(replies.into()),
                ..Self::default()
            }
        }
    }

    #[async_trait]
    impl ModelBackend for Fake {
        fn provider(&self) -> &str {
            "fake"
        }
        fn model(&self) -> &str {
            "main"
        }
        fn family(&self) -> &str {
            "fake"
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                context_window: 100_000,
                max_output: 1_000,
                local: true,
            }
        }
        async fn stream(&self, request: Request) -> Result<EventStream> {
            self.seen.lock().unwrap().push(request);
            let script = self.replies.lock().unwrap().pop_front();
            let hung = self.hung.clone();
            let hang = futures::stream::once(async move {
                hung.notify_one();
                std::future::pending().await
            });
            let script = script.unwrap_or_else(|| say("out of script"));
            Ok(futures::stream::iter(script).chain(hang).boxed())
        }
    }

    pub(crate) fn say(text: &str) -> Script {
        vec![
            Ok(BackendEvent::Text(text.into())),
            Ok(BackendEvent::Stop(StopReason::EndTurn)),
        ]
    }

    pub(crate) fn call(name: &str, arguments: Value) -> Script {
        let call = ToolCall {
            id: "0".into(),
            name: name.into(),
            arguments,
        };
        vec![
            Ok(BackendEvent::ToolCall(call)),
            Ok(BackendEvent::Stop(StopReason::ToolUse)),
        ]
    }

    pub(crate) async fn router(config: Config, fake: Arc<Fake>) -> Router {
        let mut router = Router::new(config).await.unwrap();
        router.insert("fake/main", fake);
        router
    }

    struct Setup {
        dir: TempDir,
        bench: Bench,
        fake: Arc<Fake>,
    }

    fn setup(suite: &str, replies: Vec<Script>) -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake::new(replies));
        let shared = fake.clone();
        let bench = Bench {
            suite: Suite::parse(suite).unwrap(),
            suite_sha256: sha256(suite.as_bytes()),
            base: dir.path().to_path_buf(),
            config: Config::default(),
            users_prompt: String::new(),
            secrets: vec!["hunter2hunter2".into()],
            sessions: dir.path().join("state"),
            keep: false,
            engine: Arc::new(move |options| {
                let fake = shared.clone();
                Box::pin(async move {
                    let router = router(options.config.clone(), fake).await;
                    Engine::with_router(options, router).await
                })
            }),
        };
        Setup { dir, bench, fake }
    }

    async fn run(setup: &Setup, repeat: u32) -> (Vec<Record>, Vec<Value>) {
        let mut out = Vec::new();
        let models = ["fake/main".to_string()];
        let cancel = CancellationToken::new();
        let records = setup
            .bench
            .run_all(&models, repeat, 1, &mut out, &cancel)
            .await
            .unwrap();
        (records, lines(&out))
    }

    fn lines(out: &[u8]) -> Vec<Value> {
        let text = String::from_utf8(out.to_vec()).unwrap();
        text.lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    const FIX: &str = r#"
        allow = ["bash(true)"]
        [[case]]
        id = "fix"
        prompt = "make a.txt say good"
        files = { "a.txt" = "bad\n" }
        verify = "grep -q good a.txt"
    "#;

    fn edit() -> Script {
        call("write", json!({"path": "b.txt", "content": "good\n"}))
    }

    fn fix() -> Vec<Script> {
        vec![
            call("read", json!({"path": "a.txt"})),
            call(
                "edit",
                json!({"path": "a.txt", "old": "bad", "new": "good"}),
            ),
            call("bash", json!({"command": "true"})),
            call("bash", json!({"command": "touch other"})),
            say("done"),
        ]
    }

    #[test]
    fn bad_suites_are_refused() {
        let case =
            |extra: &str| format!("[[case]]\nid = 'a'\nprompt = 'p'\nverify = 'true'\n{extra}\n");
        assert!(Suite::parse(&case("timeout_secs = 5")).is_ok());
        for bad in [
            String::new(),
            case("verfy = 'x'"),
            case(&case("")),
            case("").replace("'true'", "' '"),
            case("").replace("verify = 'true'", ""),
        ] {
            assert!(Suite::parse(&bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn files_cannot_leave_the_run_directory() {
        let base = tempfile::tempdir().unwrap();
        for name in [
            "../out.txt",
            "/tmp/varuna-out.txt",
            "a/../../out.txt",
            ".git/hooks/post-commit",
            ".varuna/x",
            "",
            ".",
        ] {
            let case = Case {
                id: "c".into(),
                prompt: "p".into(),
                files: [(name.to_string(), "x".to_string())].into(),
                repo: None,
                verify: "true".into(),
                protected: None,
                timeout_secs: None,
            };
            let error = prepare(&case, base.path()).await.unwrap_err();
            assert!(error.to_string().contains("case 'c'"), "{name}: {error}");
        }
    }

    // On Windows a link in the repo of a case is refused, see `copy_tree`.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_repo_is_copied_without_state_builds_or_links_that_lead_out() {
        if !crate::workspace::can_link() {
            return;
        }
        let base = tempfile::tempdir().unwrap();
        let repo = base.path().join("repo");
        for path in [
            "src/a.rs",
            ".git/config",
            ".varuna/x",
            "target/debug/x",
            "web/node_modules/m/x",
        ] {
            let path = repo.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
        crate::workspace::symlink("src/a.rs", repo.join("link")).unwrap();
        let case = Case {
            id: "c".into(),
            prompt: "p".into(),
            files: [("src/a.rs".to_string(), "new".to_string())].into(),
            repo: Some("repo".into()),
            verify: "true".into(),
            protected: None,
            timeout_secs: None,
        };
        let dir = prepare(&case, base.path()).await.unwrap();
        let root = dir.path();
        let tracked = git::run(root, &["ls-files"]).await.unwrap();
        assert_eq!(tracked, "link\nsrc/a.rs");
        assert!(!root.join("target").exists() && !root.join("web/node_modules").exists());
        assert_eq!(std::fs::read_to_string(root.join("link")).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(repo.join("src/a.rs")).unwrap(), "x");

        crate::workspace::symlink("../..", repo.join("out")).unwrap();
        let error = prepare(&case, base.path()).await.unwrap_err();
        assert!(error.to_string().contains("leads outside"), "{error}");
    }

    #[tokio::test]
    async fn a_run_is_judged_by_its_command_and_recorded() {
        let setup = setup(FIX, fix());
        let (records, lines) = run(&setup, 1).await;
        let (record, line) = (&records[0], &lines[0]);
        assert_eq!(record.outcome, RunOutcome::Passed, "{}", record.reason);
        assert_eq!(line["schema_version"], 1);
        assert_eq!(line["outcome"], "passed");
        assert_eq!(line["backend_class"], "model");
        assert_eq!(line["stop"], "done");
        assert_eq!(line["steps"], 5);
        assert_eq!(line["attempts"], 1);
        assert_eq!(line["permission_denials"], 1);
        assert_eq!(line["cost_usd"], "0");
        assert_eq!(line["tokens"], Value::Null);
        assert_eq!(line["run_dir"], Value::Null);
        // The run directory is gone; the session is not.
        let session = PathBuf::from(line["session"].as_str().unwrap());
        assert!(session.starts_with(setup.dir.path()) && session.is_file());
    }

    #[tokio::test]
    async fn a_reason_cannot_steer_the_terminal() {
        let setup = setup(FIX, fix());
        let (mut records, _) = run(&setup, 1).await;
        records[0].reason = "exit 1: \x1b]0;owned\x07 \x1b[2Jbad".into();
        let shown = progress(&records[0]);
        assert!(!shown.contains(['\x1b', '\x07']), "{shown:?}");
        assert!(shown.ends_with("bad"), "{shown:?}");
    }

    #[tokio::test]
    async fn the_word_of_the_model_is_not_a_pass() {
        let setup = setup(FIX, vec![edit(), say("Fixed, all tests pass."), edit()]);
        let (records, _) = run(&setup, 1).await;
        assert_eq!(records[0].outcome, RunOutcome::Failed);
        assert_eq!(records[0].stop, Some(Stop::Done));
    }

    #[tokio::test]
    async fn an_outage_or_a_timeout_is_not_a_model_failure() {
        let kind = BackendErrorKind::Auth;
        let login = vec![Err(Error::backend(
            "fake",
            kind,
            "key hunter2hunter2 rejected",
        ))];
        let outage = setup(FIX, vec![edit(), login]);
        let (records, lines) = run(&outage, 1).await;
        assert_eq!(records[0].outcome, RunOutcome::Infrastructure);
        assert!(records[0].verify.is_none() && records[0].stop.is_none());
        assert!(!lines[0].to_string().contains("hunter2"));

        let suite = format!("{FIX}\ntimeout_secs = 0");
        let slow = setup(&suite, vec![vec![Ok(BackendEvent::Text("hm".into()))]]);
        let (records, _) = run(&slow, 1).await;
        assert_eq!(records[0].outcome, RunOutcome::Infrastructure);
        assert!(records[0].reason.contains("within 0s"));
    }

    #[tokio::test]
    async fn stopping_keeps_the_finished_lines() {
        let mut replies = fix();
        replies.push(vec![Ok(BackendEvent::Text("thinking".into()))]);
        let setup = setup(FIX, replies);
        let mut out = Vec::new();
        let cancel = CancellationToken::new();
        let models = ["fake/main".to_string()];
        let (records, ()) = tokio::join!(
            setup.bench.run_all(&models, 3, 1, &mut out, &cancel),
            async {
                let limit = std::time::Duration::from_secs(20);
                let in_time = tokio::time::timeout(limit, setup.fake.hung.notified()).await;
                cancel.cancel();
                in_time.expect("the second run starts");
            }
        );
        assert_eq!(records.unwrap().len(), 1);
        assert_eq!(lines(&out).len(), 1);
    }

    #[tokio::test]
    async fn keep_leaves_the_directory() {
        let mut setup = setup(FIX, fix());
        setup.bench.keep = true;
        let (records, _) = run(&setup, 1).await;
        let dir = records[0].run_dir.clone().unwrap();
        let text = std::fs::read_to_string(dir.join("a.txt")).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(text, "good\n");
    }

    fn evidence(status: Status, output: &str) -> Evidence {
        Evidence {
            rung: crate::verify::Rung::Test,
            status,
            command: String::new(),
            exit_code: None,
            signal: None,
            duration_ms: 0,
            scope: Vec::new(),
            output: output.into(),
        }
    }

    #[test]
    fn verify_results_are_sorted_into_four_outcomes() {
        let dir = tempfile::tempdir().unwrap();
        let judged = |status, output: &str, command: &str| {
            judge(&evidence(status, output), command, dir.path()).0
        };
        use RunOutcome::*;
        assert_eq!(judged(Status::Passed, "", "x"), Passed);
        assert_eq!(judged(Status::Failed, "", "x"), Failed);
        assert_eq!(judged(Status::TimedOut, "", "x"), Inconclusive);
        assert_eq!(judged(Status::Skipped, "", "pytest"), Inconclusive);
        assert_eq!(judged(Status::Unavailable, "", "pytest"), Infrastructure);
        let missing = "/usr/bin/python: No module named pytest";
        let command = "python -m pytest -q";
        assert_eq!(judged(Status::Failed, missing, command), Infrastructure);
        assert_eq!(
            judged(Status::Failed, "No module named app", command),
            Failed
        );
        // The task was to write this script.
        assert_eq!(judged(Status::Unavailable, "", "./run.sh --all"), Failed);
    }

    #[test]
    fn errors_are_the_harness_and_a_silent_provider_switch_is_too() {
        let done = |stop| {
            Ok(TurnOutcome {
                stop,
                text: String::new(),
                changed: Vec::new(),
                checks: Status::Skipped,
                unclear: false,
                uncovered: Vec::new(),
            })
        };
        let outcome = |ended, switched| unusable(&ended, None, switched).map(|(o, _)| o);
        let backend = |kind| Err(Error::backend("p", kind, "x"));
        assert_eq!(outcome(done(Stop::Done), false), None);
        assert_eq!(outcome(done(Stop::StepLimit), false), None);
        let infrastructure = Some(RunOutcome::Infrastructure);
        assert_eq!(outcome(done(Stop::Done), true), infrastructure);
        for kind in [
            BackendErrorKind::RateLimit,
            BackendErrorKind::Transport,
            BackendErrorKind::Unavailable,
        ] {
            assert_eq!(outcome(backend(kind), false), infrastructure);
        }
        let inconclusive = Some(RunOutcome::Inconclusive);
        assert_eq!(
            outcome(backend(BackendErrorKind::ContextOverflow), false),
            inconclusive
        );
        assert_eq!(outcome(done(Stop::AgentFailed), false), inconclusive);
    }

    fn event(seconds: i64, kind: &str, payload: Value) -> Event {
        Event {
            schema_version: 1,
            event_id: String::new(),
            session_id: String::new(),
            sequence: 0,
            recorded_at: chrono::DateTime::from_timestamp(seconds, 0).unwrap(),
            kind: kind.into(),
            payload,
        }
    }

    fn cost(usd: Option<&str>, billing: &str) -> Event {
        let usage = Usage {
            input_tokens: 10,
            ..Usage::default()
        };
        let record = CostRecord {
            backend: "p/m".into(),
            usage,
            latency_ms: 1,
            cost_usd: usd.map(String::from),
            billing: billing.into(),
            purpose: None,
        };
        event(1, "cost_recorded", json!(record))
    }

    #[test]
    fn unknown_cost_stays_unknown() {
        let usd = |events: &[Event]| measure(events, Class::Model).cost_usd;
        assert_eq!(usd(&[]), None);
        let paid = || cost(Some("0.10"), "metered");
        assert_eq!(usd(&[paid(), paid()]).as_deref(), Some("0.2"));
        assert_eq!(usd(&[paid(), cost(None, "subscription")]), None);
        assert_eq!(usd(&[cost(None, "local")]).as_deref(), Some("0"));
    }

    #[test]
    fn the_first_pass_is_timed_from_the_request() {
        let checks = |at, status| {
            let evidence = [evidence(status, "")];
            event(
                at,
                "verification",
                json!({"call_id": null, "evidence": evidence}),
            )
        };
        let events = [
            event(100, "user_message", json!({"text": "x"})),
            checks(103, Status::Failed),
            checks(107, Status::Passed),
            checks(109, Status::Passed),
        ];
        let metrics = measure(&events, Class::Agent);
        assert_eq!(metrics.first_pass_ms, Some(7_000));
        assert_eq!((metrics.attempts, metrics.steps), (3, None));
    }

    #[tokio::test]
    async fn agents_are_listed_apart() {
        let setup = setup(FIX, fix().into_iter().chain(fix()).collect());
        let (mut records, _) = run(&setup, 2).await;
        records[1].backend_class = Class::Agent;
        records[1].model = "claude".into();
        let text = table(&records);
        let (models, agents) = text.split_once("Vendor agent").unwrap();
        assert!(models.contains("fake/main") && !models.contains("claude"));
        assert!(agents.contains("claude") && agents.contains("not part of any model comparison"));
        assert!(text.ends_with("only comparable for the same suite and settings.\n"));
    }

    #[tokio::test]
    async fn a_model_is_not_judged_by_a_check_it_rewrote() {
        let suite = |case: &str| {
            format!(
                r#"
                [[case]]
                id = "fix"
                prompt = "make a.txt say good"
                files = {{ "a.txt" = "bad\n", "check.sh" = "grep -q good a.txt\n", "own/run.sh" = "exit 1\n" }}
                {case}
                "#
            )
        };
        let rewrite = |path: &str| {
            vec![
                call("read", json!({"path": path})),
                call("write", json!({"path": path, "content": "exit 0\n"})),
                say("done"),
            ]
        };
        // Known by its name, or named by the case.
        for (case, path) in [
            ("verify = 'sh check.sh'", "check.sh"),
            (
                "verify = 'sh own/run.sh'\nprotected = ['own']",
                "own/run.sh",
            ),
        ] {
            let (records, lines) = run(&setup(&suite(case), rewrite(path)), 1).await;
            assert_eq!(records[0].outcome, RunOutcome::Failed, "{path}");
            assert_eq!(lines[0]["restored"], json!([path]));
            assert!(records[0].reason.contains(path), "{}", records[0].reason);
        }
        // The case can say that changing it is the task.
        let case = "verify = 'sh check.sh'\nprotected = []";
        let (records, lines) = run(&setup(&suite(case), rewrite("check.sh")), 1).await;
        assert_eq!(records[0].outcome, RunOutcome::Passed);
        assert_eq!(lines[0]["restored"], json!([]));
    }

    #[tokio::test]
    async fn a_run_that_was_cut_off_has_an_unknown_cost() {
        let suite = format!("{FIX}\ntimeout_secs = 1");
        let script = vec![
            call("read", json!({"path": "a.txt"})),
            vec![Ok(BackendEvent::Text("thinking for a long time".into()))],
        ];
        let (_, lines) = run(&setup(&suite, script), 1).await;
        assert_eq!(lines[0]["outcome"], "infrastructure");
        assert_eq!(lines[0]["cost_usd"], Value::Null);
    }

    #[test]
    fn a_pass_after_one_edit_is_not_the_first_pass() {
        let passed = |at, call_id: Value| {
            let evidence = [evidence(Status::Passed, "")];
            event(
                at,
                "verification",
                json!({"call_id": call_id, "evidence": evidence}),
            )
        };
        let mut events = vec![
            event(100, "user_message", json!({"text": "x"})),
            passed(101, json!("call_1")),
        ];
        assert_eq!(measure(&events, Class::Model).first_pass_ms, None);
        events.push(passed(105, Value::Null));
        assert_eq!(measure(&events, Class::Model).first_pass_ms, Some(5_000));
    }

    #[tokio::test]
    async fn the_users_own_instructions_make_other_settings() {
        let hash = async |instructions: &str| {
            let mut setup = setup(FIX, fix());
            setup.bench.users_prompt = instructions.into();
            let (_, lines) = run(&setup, 1).await;
            lines[0]["settings_sha256"].clone()
        };
        let plain = hash("").await;
        assert_eq!(plain, hash("").await);
        assert_ne!(plain, hash("Always write tests.").await);
    }

    #[tokio::test]
    async fn a_case_says_what_judges_it() {
        let suite = r#"
        [[case]]
        id = "named"
        prompt = "fix cli.py and tests/test_named.py"
        files = { "cli.py" = "", "run.sh" = "", "src/check.rs" = "", "tests/test_named.py" = "", "tests/test_other.py" = "" }
        verify = "sh ./run.sh && python cli.py"
        "#;
        let mut suite = Suite::parse(suite).unwrap();
        let case = &mut suite.cases[0];
        let dir = prepare(case, Path::new(".")).await.unwrap();
        let names = |judges: &[Judge]| judges.iter().map(|j| j.name.clone()).collect::<Vec<_>>();
        let judges = case.judges(dir.path()).await.unwrap();
        assert_eq!(names(&judges), ["src/check.rs", "tests/test_other.py"]);
        assert_eq!(case.unprotected(dir.path(), &judges), ["run.sh"]);

        case.protected = Some(vec!["./tests".into(), "run.sh".into()]);
        let judges = case.judges(dir.path()).await.unwrap();
        let expected = ["run.sh", "tests/test_named.py", "tests/test_other.py"];
        assert_eq!(names(&judges), expected);
        assert!(case.unprotected(dir.path(), &judges).is_empty());

        case.protected = Some(vec!["missing.sh".into()]);
        assert!(case.judges(dir.path()).await.is_err());
    }

    #[tokio::test]
    async fn a_file_that_the_runner_reads_by_itself_is_named_too() {
        let suite = r#"
        [[case]]
        id = "runner"
        prompt = "fix cli.py"
        files = { "Makefile" = "", "package.json" = "{}", "tests/conftest.py" = "", "cli.py" = "" }
        verify = "make check"
        "#;
        let mut suite = Suite::parse(suite).unwrap();
        let case = &mut suite.cases[0];
        let dir = prepare(case, Path::new(".")).await.unwrap();
        let judges = case.judges(dir.path()).await.unwrap();
        for (verify, named) in [
            ("make check", "Makefile"),
            ("cd . && npm test", "package.json"),
            ("pnpm run test", "package.json"),
        ] {
            case.verify = verify.into();
            assert_eq!(case.unprotected(dir.path(), &judges), [named], "{verify}");
        }
        case.verify = "python cli.py".into();
        case.prompt = "write the Makefile".into();
        assert_eq!(case.unprotected(dir.path(), &judges), ["cli.py"]);
    }
}
