//! The verification ladder. Missing tooling is reported, never passed.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::config::VerifyConfig;
use crate::graph::{MAX_FILE_BYTES, syntax, walk};
use crate::workspace::Workspace;

mod detect;
mod run;

use run::Job;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(600);

/// A test that the user or a plan wrote as one line for the shell.
pub(crate) async fn command(
    script: &str,
    dir: &Path,
    limit: Duration,
    cancel: &CancellationToken,
) -> Evidence {
    let job = Job {
        rung: Rung::Test,
        argv: ["sh", "-c", script].map(String::from).into(),
        dir: dir.into(),
        scope: Vec::new(),
        output_fails: false,
    };
    run::run(&job, limit, cancel).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rung {
    Syntax,
    Format,
    Lint,
    /// Type checker or compiler diagnostics.
    Diagnostics,
    Test,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Passed,
    Failed,
    /// Nothing for this rung to check here.
    Skipped,
    /// The tool is not installed.
    Unavailable,
    TimedOut,
    Signalled,
    Inconclusive,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Evidence {
    pub rung: Rung,
    pub status: Status,
    pub command: String,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub duration_ms: u64,
    pub scope: Vec<PathBuf>,
    /// Bounded; errors first.
    pub output: String,
}

impl Evidence {
    /// Speaks against the change. One that hangs or crashes does too: the change may be why.
    pub fn rejects(&self) -> bool {
        matches!(
            self.status,
            Status::Failed | Status::TimedOut | Status::Signalled
        )
    }
}

/// Worst status that matters: any that rejects fails; all-`Passed`/`Skipped` with at least one `Passed` passes.
pub fn verdict(evidence: &[Evidence]) -> Status {
    if evidence.iter().any(Evidence::rejects) {
        Status::Failed
    } else if evidence
        .iter()
        .any(|e| !matches!(e.status, Status::Passed | Status::Skipped))
    {
        Status::Inconclusive
    } else if evidence.iter().any(|e| e.status == Status::Passed) {
        Status::Passed
    } else {
        Status::Skipped
    }
}

/// Commands for this project: config first, then auto-detected (Cargo, npm/pnpm, Python, Go).
#[derive(Debug, Clone)]
pub struct Ladder {
    workspace: Workspace,
    config: VerifyConfig,
}

impl Ladder {
    pub fn new(workspace: Workspace, config: VerifyConfig) -> Self {
        Self { workspace, config }
    }

    /// Cheap rungs after an edit: syntax, then format check, lint, diagnostics. Stops at the first failure.
    pub async fn after_edit(
        &self,
        changed: &[PathBuf],
        cancel: &CancellationToken,
    ) -> Vec<Evidence> {
        self.climb(
            changed,
            &[Rung::Format, Rung::Lint, Rung::Diagnostics],
            true,
            cancel,
        )
        .await
    }

    /// The test rung, narrowed to what `changed` affects when the runner supports it.
    pub async fn tests(&self, changed: &[PathBuf], cancel: &CancellationToken) -> Vec<Evidence> {
        let mut evidence = Vec::new();
        self.rung(Rung::Test, changed, cancel, &mut evidence).await;
        evidence
    }

    /// Every rung over the whole project, without stopping early.
    pub async fn full(&self, cancel: &CancellationToken) -> Vec<Evidence> {
        let rungs = [Rung::Format, Rung::Lint, Rung::Diagnostics, Rung::Test];
        self.climb(&[], &rungs, false, cancel).await
    }

    async fn climb(
        &self,
        changed: &[PathBuf],
        rungs: &[Rung],
        stop: bool,
        cancel: &CancellationToken,
    ) -> Vec<Evidence> {
        let syntax = self.syntax(changed);
        let broken = syntax.status == Status::Failed;
        let mut evidence = vec![syntax];
        if stop && broken {
            return evidence;
        }
        for &rung in rungs {
            let from = evidence.len();
            self.rung(rung, changed, cancel, &mut evidence).await;
            let failed = evidence[from..].iter().any(Evidence::rejects);
            // Bad formatting says nothing about whether the code works.
            if cancel.is_cancelled() || (stop && failed && rung != Rung::Format) {
                break;
            }
        }
        evidence
    }

    async fn rung(
        &self,
        rung: Rung,
        changed: &[PathBuf],
        cancel: &CancellationToken,
        evidence: &mut Vec<Evidence>,
    ) {
        let limit = self
            .config
            .timeout_secs
            .map_or(DEFAULT_TIMEOUT, Duration::from_secs);
        let jobs = self.jobs(rung, changed);
        if jobs.is_empty() {
            let none = self.job(rung, Vec::new(), changed);
            evidence.push(if cancel.is_cancelled() {
                none.evidence(Status::Inconclusive, "cancelled before it ran")
            } else {
                none.evidence(Status::Skipped, "no command detected for this rung")
            });
        }
        for job in jobs {
            evidence.push(if job.argv.is_empty() && !cancel.is_cancelled() {
                let place = self.workspace.relative(&job.dir).display().to_string();
                let place = if place.is_empty() { "." } else { &place };
                let none = format!("no command detected for this rung in {place}");
                job.evidence(Status::Skipped, none)
            } else {
                run::run(&job, limit, cancel).await
            });
            if cancel.is_cancelled() {
                break;
            }
        }
    }

    fn job(&self, rung: Rung, argv: Vec<String>, changed: &[PathBuf]) -> Job {
        Job {
            rung,
            argv,
            dir: self.workspace.root().to_path_buf(),
            scope: changed.to_vec(),
            output_fails: false,
        }
    }

    fn jobs(&self, rung: Rung, changed: &[PathBuf]) -> Vec<Job> {
        let configured = match rung {
            Rung::Format => &self.config.format,
            Rung::Lint => &self.config.lint,
            Rung::Diagnostics => &self.config.check,
            Rung::Test => &self.config.test,
            Rung::Syntax => &None,
        };
        if let Some(line) = configured {
            return vec![self.job(rung, vec!["sh".into(), "-c".into(), line.clone()], changed)];
        }
        let root = self.workspace.root();
        let mut jobs = Vec::new();
        for ((kind, dir), files) in detect::projects(root, changed) {
            let mut found = detect::jobs(root, kind, &dir, &files, rung);
            if found.is_empty() {
                // Named all the same, or it would pass for checked.
                let none = self.job(rung, Vec::new(), &files);
                found.push(Job { dir, ..none });
            }
            jobs.extend(found);
        }
        jobs
    }

    /// Whether there is a check here that starts a program.
    pub fn has_programs(&self, changed: &[PathBuf]) -> bool {
        let rungs = [Rung::Format, Rung::Lint, Rung::Diagnostics, Rung::Test];
        let mut jobs = rungs.iter().flat_map(|rung| self.jobs(*rung, changed));
        jobs.any(|job| !job.argv.is_empty())
    }

    /// Parse the changed files, or every file when nothing is named.
    pub fn syntax(&self, changed: &[PathBuf]) -> Evidence {
        let start = Instant::now();
        let files: Vec<PathBuf> = if changed.is_empty() {
            walk(self.workspace.root()).map(|e| e.into_path()).collect()
        } else {
            changed
                .iter()
                .filter_map(|f| self.workspace.resolve(f).ok())
                .collect()
        };
        let mut checked = 0;
        let mut errors = Vec::new();
        for path in files {
            let small = path
                .metadata()
                .is_ok_and(|m| m.is_file() && m.len() <= MAX_FILE_BYTES);
            let Some(source) = small.then(|| std::fs::read_to_string(&path).ok()).flatten() else {
                continue;
            };
            let Some(found) = syntax::check(&path, &source) else {
                continue;
            };
            checked += 1;
            let name = self.workspace.relative(&path).display().to_string();
            errors.extend(
                found
                    .iter()
                    .map(|e| format!("{name}:{}:{}: {}", e.line, e.column, e.message)),
            );
            if errors.len() >= 50 {
                break;
            }
        }
        let status = match (checked, errors.is_empty()) {
            (0, _) => Status::Skipped,
            (_, true) => Status::Passed,
            _ => Status::Failed,
        };
        let job = self.job(
            Rung::Syntax,
            vec!["tree-sitter".into(), "parse".into()],
            changed,
        );
        Evidence {
            duration_ms: start.elapsed().as_millis() as u64,
            ..job.evidence(status, errors.join("\n"))
        }
    }
}

#[cfg(test)]
mod tests;
