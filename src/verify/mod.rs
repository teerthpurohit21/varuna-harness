//! The verification ladder. Missing tooling is reported, never passed.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::config::VerifyConfig;
use crate::workspace::Workspace;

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

/// Worst status that matters: any `Failed` fails; all-`Passed`/`Skipped` with at least one `Passed` passes.
pub fn verdict(evidence: &[Evidence]) -> Status {
    if evidence.iter().any(|e| e.status == Status::Failed) {
        Status::Failed
    } else if evidence.iter().any(|e| !matches!(e.status, Status::Passed | Status::Skipped)) {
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
    #[allow(dead_code)]
    workspace: Workspace,
    #[allow(dead_code)]
    config: VerifyConfig,
}

impl Ladder {
    pub fn new(workspace: Workspace, config: VerifyConfig) -> Self {
        Self { workspace, config }
    }

    /// Cheap rungs after an edit: syntax, then format check, lint, diagnostics. Stops at the first failure.
    pub async fn after_edit(&self, _changed: &[PathBuf], _cancel: &CancellationToken) -> Vec<Evidence> {
        todo!("group E")
    }

    /// The test rung, narrowed to what `changed` affects when the runner supports it.
    pub async fn tests(&self, _changed: &[PathBuf], _cancel: &CancellationToken) -> Vec<Evidence> {
        todo!("group E")
    }

    /// Every rung over the whole project, without stopping early.
    pub async fn full(&self, _cancel: &CancellationToken) -> Vec<Evidence> {
        todo!("group E")
    }
}
