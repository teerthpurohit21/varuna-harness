//! The user's deny rules in Claude's own words. Codex and agy have none to say them in.

use std::path::Path;

use crate::permissions::{split_rule, wildcard};
use crate::workspace::slashed;

/// What `permissions::is_secret` refuses, as far as patterns can say it. There is no "except" for
/// `.env.example`, so the usual names are listed. Claude does not edit a file it may not read.
const SECRETS: [&str; 30] = [
    ".env",
    ".envrc",
    ".env.local",
    ".env.*.local",
    ".env.dev",
    ".env.development",
    ".env.test",
    ".env.staging",
    ".env.prod",
    ".env.production",
    "id_rsa",
    "id_dsa",
    "id_ecdsa",
    "id_ed25519",
    "*.pem",
    "*.p12",
    "*.pfx",
    ".netrc",
    ".git-credentials",
    ".pgpass",
    ".pypirc",
    "credentials.json",
    ".credentials.json",
    "client_secret.json",
    "application_default_credentials.json",
    ".aws/credentials",
    ".codex/auth.json",
    ".kube/config",
    ".docker/config.json",
    "keyrings/**",
];

/// Most patterns that one rule with `{a,b}` may become. Claude knows no braces.
const MAX_PATTERNS: usize = 64;

/// Claude refuses what these flags name before it looks at anything that allows it.
pub(super) fn claude_args(deny: &[String], workdir: &Path) -> Vec<String> {
    let mut rules: Vec<String> = SECRETS
        .iter()
        .flat_map(|file| [format!("Read(**/{file})"), format!("Read(//**/{file})")])
        .collect();
    rules.extend(
        deny.iter()
            .filter_map(|rule| for_claude(rule, workdir))
            .flatten(),
    );
    let mut args = vec![format!("--disallowedTools={}", rules.join(","))];
    // As a rule it would take away the tool that asks the user, too. This leaves only our server.
    if deny.iter().any(|rule| is_every_mcp(rule)) {
        args.push("--strict-mcp-config".into());
    }
    args
}

/// The rules this agent cannot be told and nobody else holds it to.
pub(super) fn untold<'a>(id: &str, deny: &'a [String], workdir: &Path) -> Vec<&'a str> {
    let open = |rule: &&String| match split_rule(rule).0 {
        // Checked after the agent has worked.
        "edit" | "write" => false,
        // Tools that only Varuna has.
        "agent" | "ask" | "graph" | "mcp_search" | "skill" | "todo" => false,
        _ => id != "claude" || !(is_every_mcp(rule) || for_claude(rule, workdir).is_some()),
    };
    deny.iter().filter(open).map(String::as_str).collect()
}

fn is_every_mcp(rule: &str) -> bool {
    let (name, _) = split_rule(rule);
    name == "mcp_call" || (name.starts_with("mcp") && wildcard(name, "mcp__varuna__approve"))
}

/// `None` when Claude has no words for it.
fn for_claude(rule: &str, workdir: &Path) -> Option<Vec<String>> {
    let (name, pattern) = split_rule(rule);
    let all = |names: &[&str]| Some(names.iter().map(|name| name.to_string()).collect());
    // A bracket of the pattern's own would end the rule.
    let about = |tool: &str, what: &str| {
        let what = what.replace('(', r"\(").replace(')', r"\)");
        format!("{tool}({what})")
    };
    let files = |tool: &str, pattern: &str| {
        let places = places(pattern, workdir)?;
        Some(places.iter().map(|place| about(tool, place)).collect())
    };
    let shells: &[&str] = if cfg!(windows) {
        &["Bash", "PowerShell"]
    } else {
        &["Bash"]
    };
    match (name, pattern) {
        _ if is_every_mcp(rule) => None,
        ("bash", None) => all(shells),
        ("bash", Some(command)) => Some(shells.iter().map(|tool| about(tool, command)).collect()),
        ("read", None) => all(&["Read", "Glob", "Grep"]),
        ("read", Some(pattern)) => files("Read", pattern),
        // With a path `Edit` stands for all of them.
        ("edit" | "write", None) => all(&["Edit", "Write", "NotebookEdit", "MultiEdit"]),
        ("edit" | "write", Some(pattern)) => files("Edit", pattern),
        ("glob", None) => all(&["Glob"]),
        ("grep", None) => all(&["Grep"]),
        ("fetch", None | Some("*")) => all(&["WebFetch"]),
        ("fetch", Some(host)) if !host.contains('/') => {
            Some(vec![about("WebFetch", &format!("domain:{host}"))])
        }
        ("*", None) => all(&["*"]),
        (name, None) if name.starts_with("mcp__") => all(&[name]),
        _ => None,
    }
}

/// A path pattern the way Claude reads it: two slashes are the whole disk, so that a path in the
/// project means this project wherever the rule is read.
fn places(pattern: &str, workdir: &Path) -> Option<Vec<String>> {
    let pattern = if cfg!(windows) {
        pattern.replace('\\', "/")
    } else {
        pattern.to_owned()
    };
    let pattern = pattern.strip_prefix("./").unwrap_or(&pattern);
    let place = if pattern.starts_with("~/") {
        String::new()
    } else if Path::new(pattern).is_absolute() || pattern.starts_with('/') {
        "/".into()
    } else {
        format!("/{}/", drive(&literal(&slashed(workdir))))
    };
    let mut found = Vec::new();
    for pattern in without_braces(pattern)? {
        // Like a deny rule of ours: `[id]` is a choice of letters and also the name of a folder.
        let pattern = drive(&pattern);
        let named = pattern.replace('[', r"\[").replace(']', r"\]");
        if named != pattern {
            found.push(format!("{place}{named}"));
        }
        found.push(format!("{place}{pattern}"));
    }
    Some(found)
}

/// `C:/a` is `/c/a` to Claude.
fn drive(path: &str) -> String {
    match path.split_once(":/") {
        Some((letter, rest)) if cfg!(windows) && letter.len() == 1 => {
            format!("/{}/{rest}", letter.to_lowercase())
        }
        _ => path.to_owned(),
    }
}

/// The path of a folder, none of it read as a pattern.
fn literal(path: &str) -> String {
    let mut out = String::new();
    for c in path.chars() {
        if ['*', '?', '[', ']', '\\'].contains(&c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn without_braces(pattern: &str) -> Option<Vec<String>> {
    let mut all = vec![pattern.to_owned()];
    // The last `{` has no other one inside it.
    let group = |pattern: &String| {
        let open = pattern.rfind('{')?;
        Some((open, open + pattern[open..].find('}')?))
    };
    while let Some((at, (open, close))) =
        (all.iter().enumerate()).find_map(|(at, pattern)| Some((at, group(pattern)?)))
    {
        let pattern = all.swap_remove(at);
        let (before, after) = (&pattern[..open], &pattern[close + 1..]);
        let each = pattern[open + 1..close].split(',');
        all.extend(each.map(|one| format!("{before}{one}{after}")));
        if all.len() > MAX_PATTERNS {
            return None;
        }
    }
    Some(all)
}
