//! The verification ladder. Missing tooling is reported, never passed.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::config::VerifyConfig;
use crate::graph::{MAX_FILE_BYTES, syntax, walk};
use crate::workspace::Workspace;

mod before;
mod copy;
mod detect;
mod findings;
// Other systems offer no way to do it, so nobody reads its rules there.
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
mod guard;
mod history;
mod leads;
mod moved;
mod old;
mod reason;
mod run;
mod shelf;
mod stops;
mod trial;
mod untracked;

pub use before::Before;
pub(crate) use detect::{VENV, uses};
pub use history::{History, Noted};
pub use old::question;
use run::{Job, Ran};
pub use untracked::{Beside, Was};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(600);
/// Most syntax errors that are shown.
const MAX_SHOWN: usize = 50;

/// A test that the user or a plan wrote as one line for the shell.
pub(crate) async fn command(
    script: &str,
    dir: &Path,
    limit: Duration,
    cancel: &CancellationToken,
) -> Evidence {
    let argv = ["sh", "-c", script].map(String::from);
    let job = Job::new(Rung::Test, argv.into(), dir);
    run::run(&job, limit, cancel).await.evidence
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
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
    /// It fails, and nothing about that is new since the change.
    FailedBefore,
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

    /// It ran and failed, and nobody knows whether it did before the change.
    pub fn is_unclear(&self) -> bool {
        self.status == Status::Inconclusive && self.exit_code.is_some()
    }
}

/// The names of the tests that failed, for a run that said this.
pub fn failed_tests(output: &str) -> Vec<String> {
    let output = findings::Output {
        text: output,
        errors: 0,
        cut: false,
        is_chain: false,
    };
    let findings = findings::Findings::read(&output, Rung::Test, &[], false);
    findings.tests().into_iter().map(Into::into).collect()
}

/// Worst status that matters: any that rejects fails; all-`Passed`/`Skipped` with at least one `Passed` passes.
/// What failed before the change is no pass, and no failure of the change either.
pub fn verdict(evidence: &[Evidence]) -> Status {
    if evidence.iter().any(Evidence::rejects) {
        Status::Failed
    } else if evidence.iter().any(|e| {
        !matches!(
            e.status,
            Status::Passed | Status::Skipped | Status::FailedBefore
        )
    }) {
        Status::Inconclusive
    } else if evidence.iter().any(|e| e.status == Status::FailedBefore) {
        Status::FailedBefore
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

    pub fn workspace(&self) -> &Workspace {
        &self.workspace
    }

    /// Cheap rungs after an edit: syntax, then format check, lint, diagnostics. Stops at the first
    /// failure. With `before`, that is a failure of the change, and an earlier one hides nothing.
    pub async fn after_edit(
        &self,
        changed: &[PathBuf],
        before: Option<&mut Before>,
        cancel: &CancellationToken,
    ) -> Vec<Evidence> {
        let rungs = [Rung::Format, Rung::Lint, Rung::Diagnostics];
        self.climb(changed, &rungs, true, before, cancel).await
    }

    /// The test rung, narrowed to what `changed` affects when the runner supports it.
    pub async fn tests(
        &self,
        changed: &[PathBuf],
        before: Option<&mut Before>,
        cancel: &CancellationToken,
    ) -> Vec<Evidence> {
        self.rung(Rung::Test, changed, before, cancel).await
    }

    /// Every rung over the whole project, without stopping early.
    pub async fn full(
        &self,
        before: Option<&mut Before>,
        cancel: &CancellationToken,
    ) -> Vec<Evidence> {
        let rungs = [Rung::Format, Rung::Lint, Rung::Diagnostics, Rung::Test];
        self.climb(&[], &rungs, false, before, cancel).await
    }

    /// Only whether the changed files can be parsed. Runs nothing of the project.
    pub async fn syntax_after(
        &self,
        changed: &[PathBuf],
        before: Option<&mut Before>,
        cancel: &CancellationToken,
    ) -> Evidence {
        let ran = parse(&self.workspace, changed);
        let job = syntax_job(&self.workspace, changed);
        self.judged(&job, ran, before, cancel).await
    }

    async fn climb(
        &self,
        changed: &[PathBuf],
        rungs: &[Rung],
        stop: bool,
        mut before: Option<&mut Before>,
        cancel: &CancellationToken,
    ) -> Vec<Evidence> {
        let syntax = self
            .syntax_after(changed, before.as_deref_mut(), cancel)
            .await;
        let broken = syntax.status == Status::Failed;
        let mut evidence = vec![syntax];
        if stop && broken {
            return evidence;
        }
        for &rung in rungs {
            let found = self
                .rung(rung, changed, before.as_deref_mut(), cancel)
                .await;
            let failed = found.iter().any(Evidence::rejects);
            evidence.extend(found);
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
        mut before: Option<&mut Before>,
        cancel: &CancellationToken,
    ) -> Vec<Evidence> {
        let jobs = self.jobs(rung, changed);
        if jobs.is_empty() {
            let none = self.job(rung, Vec::new(), changed);
            return vec![if cancel.is_cancelled() {
                none.evidence(Status::Inconclusive, "cancelled before it ran")
            } else {
                none.evidence(Status::Skipped, "no command detected for this rung")
            }];
        }
        let mut evidence = Vec::new();
        for job in jobs {
            evidence.push(if job.argv.is_empty() && !cancel.is_cancelled() {
                let place = self.workspace.relative(&job.dir).display().to_string();
                let place = if place.is_empty() { "." } else { &place };
                let none = format!("no command detected for this rung in {place}");
                job.evidence(Status::Skipped, none)
            } else {
                let ran = run::run(&job, self.limit(), cancel).await;
                self.judged(&job, ran, before.as_deref_mut(), cancel).await
            });
            if cancel.is_cancelled() {
                break;
            }
        }
        evidence
    }

    async fn judged(
        &self,
        job: &Job,
        ran: Ran,
        before: Option<&mut Before>,
        cancel: &CancellationToken,
    ) -> Evidence {
        match before {
            Some(before) => before.judge(job, ran, self.limit(), cancel).await,
            None => ran.evidence,
        }
    }

    fn limit(&self) -> Duration {
        let set = self.config.timeout_secs;
        set.map_or(DEFAULT_TIMEOUT, Duration::from_secs)
    }

    fn job(&self, rung: Rung, argv: Vec<String>, changed: &[PathBuf]) -> Job {
        Job {
            scope: changed.to_vec(),
            ..Job::new(rung, argv, self.workspace.root())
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
        parse(&self.workspace, changed).evidence
    }
}

fn syntax_job(workspace: &Workspace, changed: &[PathBuf]) -> Job {
    let argv = ["tree-sitter", "parse"].map(String::from);
    Job {
        scope: changed.to_vec(),
        ..Job::new(Rung::Syntax, argv.into(), workspace.root())
    }
}

fn parse(workspace: &Workspace, changed: &[PathBuf]) -> Ran {
    let start = Instant::now();
    let files: Vec<PathBuf> = if changed.is_empty() {
        walk(workspace.root()).map(|e| e.into_path()).collect()
    } else {
        let inside = changed.iter().filter_map(|f| workspace.resolve(f).ok());
        inside.collect()
    };
    let mut checked = 0;
    let mut cut = false;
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
        cut |= found.len() >= syntax::MAX_ERRORS;
        let name = workspace.relative(&path).display().to_string();
        errors.extend(
            found
                .iter()
                .map(|e| format!("{name}:{}:{}: {}", e.line, e.column, e.message)),
        );
    }
    let status = match (checked, errors.is_empty()) {
        (0, _) => Status::Skipped,
        (_, true) => Status::Passed,
        _ => Status::Failed,
    };
    let shown = errors[..errors.len().min(MAX_SHOWN)].join("\n");
    let evidence = Evidence {
        duration_ms: start.elapsed().as_millis() as u64,
        ..syntax_job(workspace, changed).evidence(status, shown)
    };
    Ran::said(errors.join("\n"), evidence, cut)
}

#[cfg(test)]
mod before_tests;
#[cfg(test)]
mod fair_tests;
#[cfg(test)]
mod tests;
