//! Shani: redacted security planning and reports over an authorised local scope.
//! It reads named workspace files and returns values. It writes nothing and grants nothing.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::workspace::Workspace;

const MAX_FILE_BYTES: u64 = 1_000_000;
const MAX_FINDINGS: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Medium,
    High,
    Critical,
}

/// Never carries source text, so a finding cannot repeat a secret.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub path: PathBuf,
    /// 1-based; 0 when the finding is about the whole file.
    pub line: usize,
    pub severity: Severity,
    pub rule: String,
    pub why: String,
    pub fix: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Boundary {
    pub name: String,
    pub paths: Vec<PathBuf>,
    pub checks: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SecurityPlan {
    pub changed: Vec<PathBuf>,
    pub boundaries: Vec<Boundary>,
    pub unassessed: Vec<String>,
}

/// There is deliberately no "safe" verdict: no findings only means these rules matched nothing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SecurityReport {
    pub findings: Vec<Finding>,
    /// Files the static rules actually read.
    pub assessed: Vec<PathBuf>,
    /// Surfaces and files that nothing here looked at.
    pub unassessed: Vec<String>,
}

const NOT_ASSESSED: [&str; 4] = [
    "runtime behaviour and exploitability (static line rules only)",
    "authentication and authorization logic",
    "known vulnerabilities in dependencies (no advisory database)",
    "data flow across files",
];

const BOUNDARIES: [(&str, &[&str], &str); 7] = [
    (
        "authentication",
        &["auth", "login", "oauth", "token", "session", "credential"],
        "Check how identity is established, expired and revoked",
    ),
    (
        "authorization",
        &["permission", "policy", "acl", "role", "sandbox"],
        "Check that every path fails closed",
    ),
    (
        "process-execution",
        &[
            "exec",
            "shell",
            "bash",
            "command",
            "subprocess",
            "tools",
            "hook",
        ],
        "Check argument construction and child cleanup",
    ),
    (
        "network",
        &[
            "http", "api", "server", "client", "mcp", "webhook", "backend",
        ],
        "Check TLS, input validation and untrusted responses",
    ),
    (
        "persistence",
        &["db", "sql", "store", "migration", "ledger"],
        "Check parameterised queries and what is written to disk",
    ),
    (
        "secrets",
        &["secret", "key", "keyring", "env", "redact"],
        "Check that no secret reaches logs or files",
    ),
    (
        "supply-chain",
        &[
            "cargo",
            "package",
            "requirements",
            "pyproject",
            "go",
            "lock",
        ],
        "Review added or changed dependencies",
    ),
];

/// Pick the trust boundaries the changed paths touch.
pub fn plan(changed: &[PathBuf]) -> SecurityPlan {
    let mut changed = changed.to_vec();
    changed.sort();
    changed.dedup();
    let boundaries = BOUNDARIES
        .iter()
        .filter_map(|(name, markers, check)| {
            let paths: Vec<PathBuf> = changed
                .iter()
                .filter(|p| {
                    if *name == "supply-chain" {
                        return is_dependency_file(p);
                    }
                    let lower = p.to_string_lossy().to_lowercase();
                    lower
                        .split(|c: char| !c.is_ascii_alphanumeric())
                        .any(|part| {
                            markers
                                .iter()
                                .any(|m| part == *m || part.strip_suffix('s') == Some(m))
                        })
                })
                .cloned()
                .collect();
            (!paths.is_empty()).then(|| Boundary {
                name: (*name).to_string(),
                paths,
                checks: vec![(*check).to_string()],
            })
        })
        .collect();
    SecurityPlan {
        changed,
        boundaries,
        unassessed: NOT_ASSESSED.map(String::from).to_vec(),
    }
}

struct Rule {
    id: &'static str,
    severity: Severity,
    pattern: Regex,
    /// Extensions it applies to; empty means all.
    only: &'static [&'static str],
    why: &'static str,
    fix: &'static str,
}

const SCRIPTS: &[&str] = &["py", "js", "jsx", "mjs", "cjs", "ts", "tsx"];

static SECRETS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    compile([
        r"\bsk-[A-Za-z0-9_\-]{16,}",
        r"\bgh[pousr]_[A-Za-z0-9]{20,}",
        r"\bgithub_pat_[A-Za-z0-9_]{20,}",
        r"\bAKIA[0-9A-Z]{16}\b",
        r"\bAIza[0-9A-Za-z_\-]{30,}",
        r"\bxox[abprs]-[A-Za-z0-9\-]{10,}",
        r"-----BEGIN [A-Z ]*PRIVATE KEY-----",
        r#"(?i)(api[_-]?key|secret|token|passw(or)?d)\w*["']?\s*(:\s*&?(str|String)\s*)?[:=]+\s*["'][^"'\s$<{]{8,}["']"#,
    ])
});

fn compile<const N: usize>(patterns: [&str; N]) -> Vec<Regex> {
    // The patterns are constants covered by the tests below.
    patterns.iter().filter_map(|p| Regex::new(p).ok()).collect()
}

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    let rule = |id, severity, pattern: &str, only, why, fix| {
        Regex::new(pattern).ok().map(|pattern| Rule {
            id,
            severity,
            pattern,
            only,
            why,
            fix,
        })
    };
    use Severity::{High, Medium};
    [
        rule("shell-true", High, r"\bshell\s*=\s*True\b", &["py"][..], "Arguments are interpreted by a shell, so input can inject commands.", "Pass an argument list and drop shell=True."),
        rule("eval", High, r"(^|[^.\w])(eval|exec)\s*\(|\bnew Function\s*\(", SCRIPTS, "Evaluates a string as code.", "Parse the data or dispatch on known values instead."),
        rule("pickle", High, r"\bc?[Pp]ickle\.loads?\(|\byaml\.load\((?:[^)S]|S[^a])*\)", &["py"][..], "Deserializing untrusted data can run code.", "Use json, or yaml.safe_load."),
        rule("inner-html", Medium, r"dangerouslySetInnerHTML|\.innerHTML\s*=", &[][..], "Unescaped HTML enables cross-site scripting.", "Render text, or sanitise with a vetted library."),
        rule("sql-string", High, r#"(?i)\b(select\b.+\bfrom|insert\s+into|update\b.+\bset|delete\s+from)\b.*(\$\{|["']\s*\+|["']\s*%\s|\.format\(|\{\w*\})|\bf["'](?i:select|insert|update|delete)\b.*\{"#, &[][..], "SQL built from strings allows injection.", "Use query parameters."),
        rule("tls-off", High, r"\bverify\s*=\s*False\b|rejectUnauthorized\s*:\s*false|InsecureSkipVerify\s*:\s*true|danger_accept_invalid_\w+\(\s*true|NODE_TLS_REJECT_UNAUTHORIZED.{0,6}0|\bCERT_NONE\b|\bcurl\b.*\s(-k|--insecure)\b", &[][..], "Certificate verification is disabled, so traffic can be intercepted.", "Keep verification on; trust a specific CA if needed."),
        rule("permissive-mode", Medium, r"\bchmod\b.*\b(-R\s+)?0?(777|666)\b|\b0o(777|666)\b|\bumask\(\s*0\s*\)", &[][..], "Any local user can read or change the file.", "Use the narrowest mode, such as 0o600 or 0o755."),
    ]
    .into_iter()
    .flatten()
    .collect()
});

/// Replace every recognised secret in `text`.
pub(super) fn redact(text: &str) -> String {
    SECRETS.iter().fold(text.to_string(), |t, p| {
        p.replace_all(&t, "[REDACTED]").into_owned()
    })
}

fn is_dependency_file(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
        matches!(
            n,
            "Cargo.toml"
                | "Cargo.lock"
                | "package.json"
                | "package-lock.json"
                | "pnpm-lock.yaml"
                | "yarn.lock"
                | "bun.lock"
                | "pyproject.toml"
                | "poetry.lock"
                | "uv.lock"
                | "go.mod"
                | "go.sum"
        ) || (n.starts_with("requirements") && n.ends_with(".txt"))
    })
}

/// Files that hold credentials by name. They are flagged, never opened.
fn is_credential_file(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
        let n = n.to_lowercase();
        (n.starts_with(".env") && !n.ends_with(".example") && !n.ends_with(".sample"))
            || n.starts_with(".credentials")
            || matches!(n.as_str(), "auth.json" | "id_rsa" | "id_ed25519")
            || n.ends_with(".pem")
            || n.ends_with(".key")
    })
}

/// Local static checks over the changed files.
pub fn scan(workspace: &Workspace, changed: &[PathBuf]) -> SecurityReport {
    let mut findings = Vec::new();
    let mut assessed = Vec::new();
    let mut unassessed: Vec<String> = NOT_ASSESSED.map(String::from).to_vec();
    for requested in plan(changed).changed {
        let shown = requested.display().to_string();
        let Ok(path) = workspace.resolve(&requested) else {
            unassessed.push(format!("{shown}: outside the workspace, not read"));
            continue;
        };
        let name = workspace.relative(&path).to_path_buf();
        let mut find = |line, severity, rule: &str, why: &str, fix: &str| {
            findings.push(Finding {
                path: name.clone(),
                line,
                severity,
                rule: rule.into(),
                why: why.into(),
                fix: fix.into(),
            });
        };
        if is_dependency_file(&name) {
            find(
                0,
                Severity::Info,
                "dependency-change",
                "Dependencies or the lockfile changed.",
                "Confirm each new or upgraded package and its source, then run an audit tool.",
            );
        }
        if is_credential_file(&name) || is_credential_file(&requested) {
            find(
                0,
                Severity::High,
                "credential-file",
                "A credential file is part of the change.",
                "Keep it out of version control and add it to .gitignore.",
            );
            unassessed.push(format!("{shown}: credential file, deliberately not read"));
            continue;
        }
        let small = path
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= MAX_FILE_BYTES);
        let text = small.then(|| std::fs::read_to_string(&path).ok()).flatten();
        let Some(text) = text.filter(|t| !t.contains('\0')) else {
            unassessed.push(format!("{shown}: deleted, binary, oversized or unreadable"));
            continue;
        };
        let extension = name.extension().and_then(|e| e.to_str()).unwrap_or("");
        for (index, line) in text.lines().enumerate() {
            if SECRETS.iter().any(|p| p.is_match(line)) {
                find(
                    index + 1,
                    Severity::Critical,
                    "hardcoded-secret",
                    "A secret value [REDACTED] is written in the file.",
                    "Revoke it, then load it from the environment or the keyring.",
                );
            }
            for rule in RULES.iter() {
                if (rule.only.is_empty() || rule.only.contains(&extension))
                    && rule.pattern.is_match(line)
                {
                    find(index + 1, rule.severity, rule.id, rule.why, rule.fix);
                }
            }
        }
        assessed.push(name);
    }
    findings.sort_by(|a, b| {
        b.severity
            .cmp(&a.severity)
            .then_with(|| (&a.path, a.line).cmp(&(&b.path, b.line)))
    });
    if findings.len() > MAX_FINDINGS {
        unassessed.push(format!(
            "{} lower-severity findings not listed",
            findings.len() - MAX_FINDINGS
        ));
        findings.truncate(MAX_FINDINGS);
    }
    SecurityReport {
        findings,
        assessed,
        unassessed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan_one(name: &str, text: &str) -> SecurityReport {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(name), text).unwrap();
        scan(&Workspace::at(dir.path()).unwrap(), &[PathBuf::from(name)])
    }

    #[test]
    fn every_rule_fires_with_its_line() {
        let cases = [
            ("a.py", "subprocess.run(c, shell=True)", "shell-true"),
            ("a.js", "const x = eval(input)", "eval"),
            ("a.py", "pickle.loads(blob)", "pickle"),
            ("a.py", "yaml.load(f)", "pickle"),
            ("a.tsx", "<div dangerouslySetInnerHTML={x}/>", "inner-html"),
            (
                "a.py",
                "q = f\"SELECT * FROM t WHERE id={uid}\"",
                "sql-string",
            ),
            (
                "a.js",
                "db.query(\"DELETE FROM t WHERE id=\" + id)",
                "sql-string",
            ),
            ("a.py", "requests.get(u, verify=False)", "tls-off"),
            (
                "a.rs",
                "builder.danger_accept_invalid_certs(true)",
                "tls-off",
            ),
            ("a.sh", "chmod -R 777 /srv", "permissive-mode"),
        ];
        for (name, line, rule) in cases {
            let report = scan_one(name, &format!("\n{line}\n"));
            assert!(
                report
                    .findings
                    .iter()
                    .any(|f| f.rule == rule && f.line == 2),
                "{line}: {report:?}"
            );
        }
        let clean = scan_one(
            "a.py",
            "model.eval()\nyaml.load(f, Loader=SafeLoader)\nq = 'SELECT a FROM t WHERE id=?'\n",
        );
        assert_eq!(clean.findings, []);
        assert!(!clean.unassessed.is_empty());
    }

    #[test]
    fn secret_values_never_appear_in_the_report() {
        // Built at runtime so this file holds nothing that looks like a key.
        let key = format!("sk-{}", "a1B2".repeat(8));
        for line in [
            format!("KEY = '{key}'"),
            "password = \"hunter2hunter2\"".to_string(),
        ] {
            let report = scan_one("a.py", &line);
            assert_eq!(report.findings[0].rule, "hardcoded-secret", "{line}");
            let json = serde_json::to_string(&report).unwrap();
            assert!(!json.contains(&key) && !json.contains("hunter2"));
        }
        assert!(!redact(&format!("run --key {key}")).contains(&key));
    }

    #[test]
    fn unread_surfaces_are_listed_never_cleared() {
        let report = scan_one(".env", "X=1");
        assert_eq!(report.findings[0].rule, "credential-file");
        assert!(report.assessed.is_empty());
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        let report = scan(&ws, &["../x".into(), "gone.py".into(), "Cargo.lock".into()]);
        assert!(report.assessed.is_empty());
        assert_eq!(report.unassessed.len(), NOT_ASSESSED.len() + 3);
        assert_eq!(report.findings[0].rule, "dependency-change");
    }

    #[test]
    fn plan_picks_boundaries_deterministically() {
        let changed: Vec<PathBuf> = vec!["src/auth/mod.rs".into(), "Cargo.toml".into()];
        let reversed: Vec<PathBuf> = changed.iter().rev().cloned().collect();
        assert_eq!(plan(&changed), plan(&reversed));
        let names: Vec<String> = plan(&changed)
            .boundaries
            .into_iter()
            .map(|b| b.name)
            .collect();
        assert_eq!(names, ["authentication", "supply-chain"]);
    }
}
