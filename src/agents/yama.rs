//! Yama: behavioural quality planning, evidence-backed reports, regression promotion.
//! Its only write is the lesson store passed to `promote`.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::graph::syntax::Lang;
use crate::verify::{Evidence, Rung, Status};
use crate::{Error, Result, state};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Check {
    pub id: String,
    /// The ladder rung that can answer it. `None` means no automatic oracle exists.
    pub rung: Option<Rung>,
    pub description: String,
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QualityPlan {
    pub objective: String,
    pub risk: Risk,
    pub changed: Vec<PathBuf>,
    pub dependents: Vec<PathBuf>,
    /// Test files among the changed files and their dependents.
    pub impacted_tests: Vec<PathBuf>,
    pub checks: Vec<Check>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckResult {
    pub id: String,
    /// `Inconclusive` means unknown.
    pub status: Status,
    pub required: bool,
}

/// A reproducible failure. Promotable once `runs` failed twice and `fixed` passed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub command: String,
    pub rung: Rung,
    pub summary: String,
    pub scope: Vec<PathBuf>,
    /// Runs before the fix, in order.
    pub runs: Vec<Evidence>,
    pub fixed: Option<Evidence>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QualityReport {
    pub verdict: Status,
    pub risk: Risk,
    pub checks: Vec<CheckResult>,
    pub findings: Vec<Finding>,
    /// Checks that did not pass and did not fail: unknown, skipped or tooling missing.
    pub unverified: Vec<String>,
}

const RISKS: [(&str, Risk, &[&str], &str); 6] = [
    (
        "auth",
        Risk::High,
        &["auth", "oauth", "login", "credential", "token"],
        "Rejected, expired and missing credentials are refused",
    ),
    (
        "permission",
        Risk::High,
        &["permission", "policy", "sandbox", "trust", "workspace"],
        "Denied and unanswerable requests stay denied",
    ),
    (
        "persistence",
        Risk::High,
        &["session", "store", "db", "migration", "ledger", "storage"],
        "Interrupted and corrupt writes lose no data",
    ),
    (
        "concurrency",
        Risk::High,
        &[
            "concurrency",
            "async",
            "lock",
            "thread",
            "worker",
            "swarm",
            "queue",
        ],
        "Cancellation and parallel use leave no orphan or race",
    ),
    (
        "public-api",
        Risk::Medium,
        &["lib", "api", "protocol", "schema", "index", "init"],
        "Existing callers still work",
    ),
    (
        "ui",
        Risk::Medium,
        &[
            "ui",
            "tui",
            "view",
            "component",
            "page",
            "tsx",
            "jsx",
            "css",
            "html",
        ],
        "The changed screen was exercised, including empty and error states",
    ),
];

fn is_test(path: &Path) -> bool {
    let name = path.file_stem().and_then(|n| n.to_str()).unwrap_or("");
    path.components()
        .any(|c| matches!(c.as_os_str().to_str(), Some("tests" | "__tests__")))
        || name.starts_with("test_")
        || name == "tests"
        || ["_test", ".test", ".spec"]
            .iter()
            .any(|s| name.ends_with(s))
}

fn sorted(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut paths = paths.to_vec();
    paths.sort();
    paths.dedup();
    paths
}

/// Deterministic and risk-based: the same inputs always select the same checks.
pub fn plan(objective: &str, changed: &[PathBuf], dependents: &[PathBuf]) -> QualityPlan {
    let changed = sorted(changed);
    let dependents = sorted(dependents);
    let parts: Vec<String> = changed
        .iter()
        .flat_map(|p| {
            let lower = p.to_string_lossy().to_lowercase();
            lower
                .split(|c: char| !c.is_ascii_alphanumeric())
                .map(String::from)
                .collect::<Vec<_>>()
        })
        .collect();
    let mut checks = Vec::new();
    let mut check = |id: &str, rung, description: &str, required| {
        checks.push(Check {
            id: id.into(),
            rung,
            description: description.into(),
            required,
        });
    };
    if changed.iter().any(|p| Lang::of(p).is_some()) {
        check("syntax", Some(Rung::Syntax), "Changed files parse", true);
        check("format", Some(Rung::Format), "Formatter agrees", false);
        check("lint", Some(Rung::Lint), "Linter agrees", false);
        check(
            "diagnostics",
            Some(Rung::Diagnostics),
            "Type checker or compiler agrees",
            true,
        );
        check("tests", Some(Rung::Test), "Affected tests pass", true);
    }
    let mut risk = if dependents.len() >= 5 {
        Risk::Medium
    } else {
        Risk::Low
    };
    for (id, level, markers, description) in RISKS {
        let hit = parts.iter().any(|part| {
            markers
                .iter()
                .any(|m| part == m || part.strip_suffix('s') == Some(m))
        });
        if hit {
            risk = risk.max(level);
            check(id, None, description, true);
        }
    }
    let impacted_tests = sorted(
        &changed
            .iter()
            .chain(&dependents)
            .filter(|p| is_test(p))
            .cloned()
            .collect::<Vec<_>>(),
    );
    QualityPlan {
        objective: objective.into(),
        risk,
        changed,
        dependents,
        impacted_tests,
        checks,
    }
}

fn status_of(evidence: &[&Evidence]) -> Status {
    let has = |s| evidence.iter().any(|e| e.status == s);
    if has(Status::Failed) {
        return Status::Failed;
    }
    let problem = evidence
        .iter()
        .find(|e| !matches!(e.status, Status::Passed | Status::Skipped));
    match problem {
        Some(e) => e.status,
        None if has(Status::Passed) => Status::Passed,
        None if evidence.is_empty() => Status::Inconclusive,
        None => Status::Skipped,
    }
}

/// Judge `evidence` against the plan. A required check without a real pass is never a pass.
pub fn report(plan: &QualityPlan, evidence: &[Evidence]) -> QualityReport {
    let checks: Vec<CheckResult> = plan
        .checks
        .iter()
        .map(|c| {
            let mine: Vec<&Evidence> = evidence.iter().filter(|e| Some(e.rung) == c.rung).collect();
            CheckResult {
                id: c.id.clone(),
                status: status_of(&mine),
                required: c.required,
            }
        })
        .collect();
    let mut findings: Vec<Finding> = Vec::new();
    for failed in evidence.iter().filter(|e| e.status == Status::Failed) {
        if let Some(found) = findings.iter_mut().find(|f| f.command == failed.command) {
            found.runs.push(failed.clone());
            continue;
        }
        let summary = failed
            .output
            .lines()
            .find(|l| l.to_ascii_lowercase().contains("error"))
            .or_else(|| failed.output.lines().find(|l| !l.trim().is_empty()))
            .unwrap_or("failed without output");
        findings.push(Finding {
            command: failed.command.clone(),
            rung: failed.rung,
            summary: super::shani::redact(summary).chars().take(200).collect(),
            scope: failed.scope.clone(),
            runs: vec![failed.clone()],
            fixed: None,
        });
    }
    let verdict = if !findings.is_empty() {
        Status::Failed
    } else if checks
        .iter()
        .any(|c| c.required && c.status != Status::Passed)
    {
        Status::Inconclusive
    } else if checks.iter().any(|c| c.required) {
        Status::Passed
    } else {
        Status::Skipped
    };
    let unverified = checks
        .iter()
        .filter(|c| !matches!(c.status, Status::Passed | Status::Failed))
        .map(|c| c.id.clone())
        .collect();
    QualityReport {
        verdict,
        risk: plan.risk,
        checks,
        findings,
        unverified,
    }
}

#[derive(Serialize, Deserialize)]
struct Lesson {
    key: String,
    command: String,
    rung: Rung,
    summary: String,
    scope: Vec<PathBuf>,
    at: String,
}

/// The newest lessons, one line each, for a model about to work here.
pub fn lessons(store: &Path, limit: usize) -> Vec<String> {
    let text = std::fs::read_to_string(store).unwrap_or_default();
    let known: Vec<Lesson> = text
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let newest = known.iter().rev().take(limit);
    newest
        .map(|l| {
            let scope: Vec<String> = l
                .scope
                .iter()
                .take(3)
                .map(|p| p.display().to_string())
                .collect();
            let changed = if scope.is_empty() {
                String::new()
            } else {
                format!("fixed in {}; ", scope.join(", "))
            };
            format!("{} ({changed}checked by `{}`)", l.summary, l.command)
        })
        .collect()
}

/// Append a confirmed regression to the JSONL `store`, once. `false` means it was not written:
/// already known, flaky, or not yet verified by two failures and a later pass.
pub fn promote(store: &Path, finding: &Finding) -> Result<bool> {
    let command = &finding.command;
    let confirmed = finding.runs.len() >= 2
        && finding
            .runs
            .iter()
            .all(|r| r.status == Status::Failed && &r.command == command)
        && finding
            .fixed
            .as_ref()
            .is_some_and(|f| f.status == Status::Passed && &f.command == command);
    if !confirmed {
        return Ok(false);
    }
    let command = super::shani::redact(command);
    let summary = super::shani::redact(&finding.summary);
    let key = format!("{:x}", Sha256::digest(format!("{command}\0{summary}")));
    if let Some(parent) = store.parent() {
        state::folder(parent)?;
    }
    state::check(store)?;
    let mut file = File::options()
        .create(true)
        .read(true)
        .append(true)
        .open(store)?;
    // Held until the file closes, so two processes cannot both write the same lesson.
    file.lock().map_err(Error::Io)?;
    let mut existing = String::new();
    file.read_to_string(&mut existing)?;
    // A torn or foreign line is left alone and ignored.
    if existing
        .lines()
        .filter_map(|l| serde_json::from_str::<Lesson>(l).ok())
        .any(|l| l.key == key)
    {
        return Ok(false);
    }
    let lesson = Lesson {
        key,
        command,
        rung: finding.rung,
        summary,
        scope: finding.scope.clone(),
        at: chrono::Utc::now().to_rfc3339(),
    };
    let separator = if existing.is_empty() || existing.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    file.write_all(format!("{separator}{}\n", serde_json::to_string(&lesson)?).as_bytes())?;
    file.sync_all()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn evidence(rung: Rung, status: Status) -> Evidence {
        Evidence {
            rung,
            status,
            command: "cargo test".into(),
            exit_code: None,
            signal: None,
            duration_ms: 1,
            scope: vec![],
            output: "error: boom".into(),
        }
    }

    fn all(status: Status) -> Vec<Evidence> {
        [
            Rung::Syntax,
            Rung::Format,
            Rung::Lint,
            Rung::Diagnostics,
            Rung::Test,
        ]
        .map(|r| evidence(r, status))
        .to_vec()
    }

    #[test]
    fn plan_is_deterministic_and_risk_based() {
        let changed: Vec<PathBuf> = vec!["src/auth/token.rs".into(), "src/math.rs".into()];
        let reversed: Vec<PathBuf> = changed.iter().rev().cloned().collect();
        let deps: Vec<PathBuf> = vec!["tests/token.rs".into(), "src/x.rs".into()];
        let a = plan("fix", &changed, &deps);
        assert_eq!(a, plan("fix", &reversed, &deps));
        assert_eq!(a.risk, Risk::High);
        assert!(a.checks.iter().any(|c| c.id == "auth"));
        assert_eq!(a.impacted_tests, [PathBuf::from("tests/token.rs")]);
        assert_eq!(plan("x", &["src/math.rs".into()], &[]).risk, Risk::Low);
    }

    #[test]
    fn missing_evidence_never_reads_as_a_pass() {
        let low = plan("x", &["src/math.rs".into()], &[]);
        assert_eq!(report(&low, &all(Status::Passed)).verdict, Status::Passed);
        for status in [
            Status::Skipped,
            Status::Unavailable,
            Status::TimedOut,
            Status::Signalled,
        ] {
            let r = report(&low, &all(status));
            assert_eq!(r.verdict, Status::Inconclusive, "{status:?}");
            assert_eq!(r.unverified.len(), low.checks.len());
        }
        assert_eq!(report(&low, &[]).verdict, Status::Inconclusive);
        assert_eq!(report(&low, &all(Status::Failed)).verdict, Status::Failed);
        // A behavioural risk with no oracle stays unknown however green the ladder is.
        let risky = report(
            &plan("x", &["src/auth.rs".into()], &[]),
            &all(Status::Passed),
        );
        assert_eq!(
            (risky.verdict, risky.unverified),
            (Status::Inconclusive, vec!["auth".to_string()])
        );
        assert_eq!(
            report(&plan("docs", &["a.md".into()], &[]), &[]).verdict,
            Status::Skipped
        );
    }

    #[test]
    fn promotes_a_confirmed_regression_exactly_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("lessons.jsonl");
        let fail = evidence(Rung::Test, Status::Failed);
        let pass = evidence(Rung::Test, Status::Passed);
        let low = plan("x", &["src/math.rs".into()], &[]);
        let mut finding = report(&low, &[fail.clone(), fail.clone()])
            .findings
            .remove(0);
        assert!(
            !promote(&store, &finding).unwrap(),
            "no passing run after the fix"
        );
        finding.fixed = Some(pass.clone());

        let flaky = Finding {
            runs: vec![fail.clone(), pass.clone(), fail.clone()],
            ..finding.clone()
        };
        let once = Finding {
            runs: vec![fail.clone()],
            ..finding.clone()
        };
        let other = Finding {
            fixed: Some(Evidence {
                command: "true".into(),
                ..pass
            }),
            ..finding.clone()
        };
        for unconfirmed in [flaky, once, other] {
            assert!(!promote(&store, &unconfirmed).unwrap());
        }
        assert!(!store.exists());
        assert!(promote(&store, &finding).unwrap());
        assert!(!promote(&store, &finding).unwrap());
        assert_eq!(std::fs::read_to_string(&store).unwrap().lines().count(), 1);
        let lessons = lessons(&store, 5);
        assert!(
            lessons.len() == 1 && lessons[0].contains("boom (checked by"),
            "{lessons:?}"
        );
    }

    #[test]
    fn a_lesson_is_not_written_through_a_link() {
        let Some(theirs) = crate::state::tests::Theirs::new() else {
            return;
        };
        let runs = [Status::Failed, Status::Failed].map(|status| evidence(Rung::Test, status));
        let mut finding = report(&plan("x", &["a.rs".into()], &[]), &runs)
            .findings
            .remove(0);
        finding.fixed = Some(evidence(Rung::Test, Status::Passed));
        for (inside, link) in [("notes.txt", ".varuna/lessons.jsonl"), ("sub", ".varuna")] {
            let project = tempfile::tempdir().unwrap();
            theirs.link(inside, &project.path().join(link));
            let store = project.path().join(".varuna/lessons.jsonl");
            assert!(promote(&store, &finding).is_err(), "{link}");
            theirs.assert_untouched(link);
        }
    }
}
