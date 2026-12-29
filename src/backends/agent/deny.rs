//! The user's deny rules in Claude's and in Codex's own words. agy has none to say them in.

use std::path::{Component, Path};

use serde_json::{Map, Value, json};

use crate::config::{user_config_dir, user_data_dir};
use crate::permissions::{executable_config, secret_patterns, split_rule, wildcard};
use crate::vcs::git;
use crate::workspace::{STATE_DIR, slashed};

/// Neither knows an "except", so `.env*` would take `.env.example` away too. These are the usual names.
const ENV_FILES: [&str; 8] = [
    ".env.local",
    ".env.*.local",
    ".env.dev",
    ".env.development",
    ".env.test",
    ".env.staging",
    ".env.prod",
    ".env.production",
];

/// Most patterns that one rule with `{a,b}` may become. Neither knows braces.
const MAX_PATTERNS: usize = 64;
/// How deep codex looks for files that match a pattern. It does so before each command, and in a project
/// of 86,000 files all of it took 0.17 s. Below the last level nothing is closed.
const SCAN_DEPTH: usize = 32;

/// The files that hold secrets, for a program that has to be told each name.
pub(super) fn secrets() -> impl Iterator<Item = &'static str> {
    secret_patterns().chain(ENV_FILES)
}

/// The user's own folder, when `workdir` is an agent's copy of it. A rule means the files there too: the
/// agent can reach them by their whole path.
pub(super) fn copied_from(workdir: &Path) -> Option<&Path> {
    // Below it come the state folder, the copies, the run and the task.
    git::copy_of(workdir)?.ancestors().nth(4)
}

/// Claude refuses what these flags name before it looks at anything that allows it.
pub(super) fn claude_args(deny: &[String], workdir: &Path) -> Vec<String> {
    // Claude does not edit a file it may not read.
    let mut rules: Vec<String> = secrets()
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
        "read" if id == "codex" => closed_to_codex(rule, workdir).is_none(),
        _ if id == "codex" => !closes_web_search(rule),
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
        ("web_search", None | Some("*")) => all(&["WebSearch"]),
        ("*", None) => all(&["*"]),
        (name, None) if name.starts_with("mcp__") => all(&[name]),
        _ => None,
    }
}

/// The rule that lets Claude read this one file, wherever it is.
pub(super) fn may_read(file: &Path) -> String {
    format!("Read(/{})", drive(&literal(&slashed(file))))
}

/// A path pattern the way Claude reads it: two slashes are the whole disk, so that a path in the
/// project means this project wherever the rule is read.
fn places(pattern: &str, workdir: &Path) -> Option<Vec<String>> {
    let pattern = with_slashes(pattern);
    let pattern = pattern.strip_prefix("./").unwrap_or(&pattern);
    let places = if pattern.starts_with("~/") {
        vec![String::new()]
    } else if is_absolute(pattern) {
        vec!["/".into()]
    } else {
        let roots = [Some(workdir), copied_from(workdir)].into_iter().flatten();
        roots
            .map(|root| format!("/{}/", drive(&literal(&slashed(root)))))
            .collect()
    };
    let mut found = Vec::new();
    for pattern in without_braces(pattern)? {
        for pattern in both_readings(&drive(&pattern)) {
            found.extend(places.iter().map(|place| format!("{place}{pattern}")));
        }
    }
    Some(found)
}

fn with_slashes(pattern: &str) -> String {
    if cfg!(windows) {
        pattern.replace('\\', "/")
    } else {
        pattern.to_owned()
    }
}

fn is_absolute(pattern: &str) -> bool {
    Path::new(pattern).is_absolute() || pattern.starts_with('/')
}

/// Like a deny rule of ours: `[id]` is a choice of letters and also the name of a folder.
fn both_readings(pattern: &str) -> Vec<String> {
    let named = pattern.replace('[', r"\[").replace(']', r"\]");
    if named == pattern {
        vec![named]
    } else {
        vec![named, pattern.to_owned()]
    }
}

/// Whether codex may change nothing at all.
pub(super) fn denies_every_edit(deny: &[String]) -> bool {
    let every = |name: &str| ["edit", "write"].iter().any(|tool| wildcard(name, tool));
    deny.iter()
        .map(|rule| split_rule(rule))
        .any(|(name, pattern)| pattern.is_none() && every(name))
}

/// Whether a rule is about commands. Codex cannot be told such a rule, so it has to ask about them.
pub(super) fn is_about_commands(rule: &str) -> bool {
    wildcard(split_rule(rule).0, "bash")
}

/// Codex looks things up on the web by itself, which no question of ours would stop.
pub(super) fn closes_web_search(rule: &str) -> bool {
    let (name, pattern) = split_rule(rule);
    matches!(pattern, None | Some("*")) && ["web_search", "fetch", "*"].contains(&name)
}

/// Which files codex keeps closed and which it only reads, as the `filesystem` of its permission profile.
/// Some are always closed. With none, codex takes a command that the user's own codex rules allow out of
/// its sandbox, and then even a plan could change files.
pub(super) fn codex_files(deny: &[String], workdir: &Path, asks: bool) -> Value {
    let mut here = Map::new();
    let mut elsewhere = Map::new();
    for file in secrets() {
        here.insert(format!("**/{file}"), json!("deny"));
        if let Some(original) = copied_from(workdir) {
            let original = literal(&slashed(original));
            elsewhere.insert(format!("{original}/**/{file}"), json!("deny"));
        }
    }
    let only_read = deny.iter().filter_map(|rule| read_by_codex(rule, workdir));
    // Never changed in silence. Without anybody to ask it is left to the checks, as for the others.
    let config = executable_config(workdir).into_iter().filter(|_| asks);
    let config = config.chain([STATE_DIR.into()]).map(Place::Here);
    // Whoever works in their home folder has these in the project.
    let own = [user_data_dir(), user_config_dir()];
    let config = config.chain(own.iter().filter_map(|dir| below(workdir, dir)));
    for place in only_read.flatten().chain(config) {
        // What does not exist would show up as an empty file, and get in the way of git.
        if place.path(workdir).exists() {
            place.insert("read", &mut here, &mut elsewhere);
        }
    }
    let closed = deny
        .iter()
        .filter_map(|rule| closed_to_codex(rule, workdir));
    for place in closed.flatten() {
        (place.or_pattern(workdir)).insert("deny", &mut here, &mut elsewhere);
    }
    if cfg!(target_os = "linux") {
        // Its sandbox makes folders such as `.git` wherever it may write. Everybody works in this one.
        elsewhere.insert(":slash_tmp".into(), json!("read"));
    }
    elsewhere.insert("glob_scan_max_depth".into(), json!(SCAN_DEPTH));
    elsewhere.insert(":workspace_roots".into(), here.into());
    elsewhere.into()
}

pub(super) fn below(workdir: &Path, dir: &Path) -> Option<Place> {
    let inside = dir.strip_prefix(workdir).ok()?;
    (inside != Path::new("")).then(|| Place::Here(slashed(inside)))
}

/// A path or a pattern as codex takes it: those in its working folder apart from the others.
#[derive(Debug, PartialEq)]
pub(super) enum Place {
    Here(String),
    Elsewhere(String),
}

impl Place {
    /// Without the end that stands for everything below it.
    fn path(&self, workdir: &Path) -> std::path::PathBuf {
        let (Self::Here(path) | Self::Elsewhere(path)) = self;
        let path = path.strip_suffix("/**").unwrap_or(path);
        match (path.strip_prefix("~/"), dirs::home_dir()) {
            (Some(path), Some(home)) => home.join(path),
            _ => workdir.join(path),
        }
    }

    /// What does not exist becomes a pattern. By its plain name codex makes an empty file of it while a
    /// command runs, which stays when it is killed. A pattern closes the real one before the next command.
    fn or_pattern(self, workdir: &Path) -> Self {
        if self.path(workdir).symlink_metadata().is_ok() {
            return self;
        }
        let as_pattern = |path: String| {
            let name = path.rfind('/').map_or(0, |at| at + 1);
            let letter = path[name..].find(|c: char| c.is_ascii_alphanumeric());
            match letter.map(|at| name + at) {
                Some(at) if !path.contains(['*', '?', '[']) => {
                    format!("{}[{}]{}", &path[..at], &path[at..=at], &path[at + 1..])
                }
                _ => path,
            }
        };
        match self {
            Self::Here(path) => Self::Here(as_pattern(path)),
            Self::Elsewhere(path) => Self::Elsewhere(as_pattern(path)),
        }
    }

    fn insert(
        self,
        access: &str,
        here: &mut Map<String, Value>,
        elsewhere: &mut Map<String, Value>,
    ) {
        match self {
            Self::Here(path) => here.insert(path, json!(access)),
            Self::Elsewhere(path) => elsewhere.insert(path, json!(access)),
        };
    }
}

/// The files of a `read` rule. `None` when codex has no words for it.
fn closed_to_codex(rule: &str, workdir: &Path) -> Option<Vec<Place>> {
    let ("read", Some(pattern)) = split_rule(rule) else {
        return None;
    };
    places_for_codex(pattern, workdir, &both_readings)
}

/// The files of an `edit` rule. Codex takes only a path here, or all below one; what else changes against
/// a rule is put back after the work.
fn read_by_codex(rule: &str, workdir: &Path) -> Option<Vec<Place>> {
    let ("edit" | "write", Some(pattern)) = split_rule(rule) else {
        return None;
    };
    let whole = pattern.strip_suffix("/**").unwrap_or(pattern);
    if whole.contains(['*', '?', '[', ']', '{', '}']) {
        return None;
    }
    places_for_codex(pattern, workdir, &|pattern| vec![pattern.to_owned()])
}

fn places_for_codex(
    pattern: &str,
    workdir: &Path,
    readings: &dyn Fn(&str) -> Vec<String>,
) -> Option<Vec<Place>> {
    let pattern = with_slashes(pattern);
    let pattern = pattern.strip_prefix("./").unwrap_or(&pattern);
    // It takes no other path that leads out of its folder, and refuses to start with one.
    if Path::new(pattern)
        .components()
        .any(|part| part == Component::ParentDir)
    {
        return None;
    }
    let mut found = Vec::new();
    for pattern in without_braces(pattern)?
        .iter()
        .flat_map(|one| readings(one))
    {
        if pattern.starts_with("~/") || is_absolute(&pattern) {
            found.push(Place::Elsewhere(pattern));
            continue;
        }
        if let Some(original) = copied_from(workdir) {
            let original = slashed(original);
            // Only in a pattern do these letters mean something.
            let original = match pattern.contains(['*', '?', '[']) {
                true => literal(&original),
                false => original,
            };
            found.push(Place::Elsewhere(format!("{original}/{pattern}")));
        }
        found.push(Place::Here(pattern));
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
pub(super) fn literal(path: &str) -> String {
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
