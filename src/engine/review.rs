//! Cross-review: another vendor's agent judges the diff and the evidence, never the author's transcript.

use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::{delegate, describe, prompt};
use crate::agents::{shani, yama};
use crate::graph::Graph;
use crate::protocol::*;
use crate::vcs::git;
use crate::verify::Ladder;
use crate::workspace::Workspace;
use crate::{Error, Result, backends};

const REVIEW_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const MAX_DIFF_BYTES: usize = 120_000;

#[derive(Debug, serde::Serialize)]
pub struct Review {
    pub reviewer: String,
    pub report: String,
    pub quality: yama::QualityReport,
    pub security: shani::SecurityReport,
}

/// The first installed agent whose model family differs from the author's.
pub fn pick_reviewer(author_family: &str) -> Result<String> {
    backends::agents()
        .into_iter()
        .find(|a| a.available() && a.family() != author_family)
        .map(|a| a.id().to_string())
        .ok_or_else(|| Error::Config(format!("no installed agent from a family other than {author_family}. Name one with --by")))
}

/// Read-only. Reviews uncommitted work, or everything since `base`.
pub async fn review(
    workspace: &Workspace,
    ladder: &Ladder,
    reviewer: &str,
    base: Option<&str>,
    live: LiveSink,
    cancel: CancellationToken,
) -> Result<Review> {
    let root = workspace.root();
    let (diff, names) = match base {
        Some(base) if base.starts_with('-') => return Err(Error::Config(format!("'{base}' is not a git ref"))),
        Some(base) => (
            git::run(root, &["diff", base, "--"]).await?,
            git::run(root, &["diff", "--name-only", base, "--"]).await?.lines().map(|l| root.join(l)).collect(),
        ),
        None => (git::diff(root).await?, git::changed_files(root).await?),
    };
    if diff.trim().is_empty() {
        return Err(Error::Other("nothing to review: there are no changes".into()));
    }
    let dependents = match Graph::open(workspace) {
        Ok(graph) => names.iter().flat_map(|p| graph.dependents(p)).take(20).collect(),
        Err(_) => Vec::new(),
    };
    let plan = yama::plan("Review the current change", &names, &dependents);
    let evidence = ladder.full(&cancel).await;
    for item in &evidence {
        live.send(LiveEvent::Verify { evidence: item.clone() });
    }
    let security = shani::scan(workspace, &names);
    let task = Delegation {
        objective: "Review this change as an independent reviewer. Read the surrounding code, not only the diff. Report only \
            real problems you can support: wrong behaviour, data loss, security, missing callers or tests, needless code. \
            For each give path:line, what goes wrong with a concrete case, and the fix. Order by severity. \
            If nothing is wrong, say so plainly. Do not change any file."
            .into(),
        inputs: vec![
            format!("Diff:\n{}", prompt::cut(&diff, MAX_DIFF_BYTES)),
            describe(&evidence),
            format!("Checks the change calls for:\n{}", serde_json::to_string_pretty(&plan)?),
            format!("Static security scan:\n{}", serde_json::to_string_pretty(&security)?),
        ],
        scope: Vec::new(),
        workdir: root.to_path_buf(),
        access: DelegateAccess::ReadOnly,
        timeout: REVIEW_TIMEOUT,
        model: None,
        resume: None,
        started: None,
    };
    let result = delegate::installed(reviewer)?.run(task, live, cancel).await?;
    match result.status {
        DelegateStatus::Completed => {
            Ok(Review { reviewer: reviewer.into(), report: result.summary, quality: yama::report(&plan, &evidence), security })
        }
        DelegateStatus::Cancelled => Err(Error::Cancelled),
        _ => Err(Error::Other(format!("{reviewer} did not finish the review: {}", result.summary))),
    }
}
