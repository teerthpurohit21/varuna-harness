//! Layered configuration: defaults < user < varuna.toml < varuna.local.toml < VARUNA_* env < CLI.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::protocol::Role;
use crate::redaction::{MARKER, is_secret_field, redact_text};
use crate::{Error, Result, workspace::Workspace};

pub const SHARED_FILE: &str = "varuna.toml";
pub const LOCAL_FILE: &str = "varuna.local.toml";

/// How much a turn may do without asking. `deny` rules win in every mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// Read-only: every mutation is refused.
    Plan,
    /// Ask before each edit and command.
    #[default]
    Ask,
    /// Edits inside the workspace run; commands still ask.
    AcceptEdits,
}

impl Mode {
    /// The one that shift-tab goes to.
    pub fn next(self) -> Self {
        match self {
            Self::Ask => Self::AcceptEdits,
            Self::AcceptEdits => Self::Plan,
            Self::Plan => Self::Ask,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PermissionConfig {
    /// Rules such as `bash(cargo test*)`, `edit(src/**)`, `mcp__github__*`.
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    pub ask: Vec<String>,
}

/// An OpenAI-compatible endpoint, or an override for a built-in provider.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderConfig {
    pub base_url: Option<String>,
    /// Which saved credential id to use when there are several.
    pub credential: Option<String>,
    pub context_window: Option<u32>,
    pub max_output: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VerifyConfig {
    /// Overrides auto-detection. Each is a shell command run at the workspace root.
    pub format: Option<String>,
    pub lint: Option<String>,
    pub check: Option<String>,
    pub test: Option<String>,
    pub timeout_secs: Option<u64>,
}

/// Formatting what the model writes, with the formatter of the project. Only in a trusted one: a
/// formatter reads settings of the project, and some of those are programs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FormatConfig {
    pub after_edit: bool,
    /// By the name of the formatter: one that Varuna knows, or one of your own.
    pub programs: BTreeMap<String, FormatterConfig>,
}

impl Default for FormatConfig {
    fn default() -> Self {
        Self {
            after_edit: true,
            programs: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FormatterConfig {
    pub disabled: bool,
    /// A program and its arguments. It changes the file itself; `$FILE` stands for it.
    pub command: Option<Vec<String>>,
    /// Never shown, like `headers`.
    #[serde(serialize_with = "names_only")]
    pub environment: BTreeMap<String, String>,
    /// Such as `.md`. Those of a formatter that Varuna knows are the default.
    pub extensions: Option<Vec<String>>,
}

// Hand-written so that `{:?}` cannot print an environment value.
impl std::fmt::Debug for FormatterConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FormatterConfig")
            .field("disabled", &self.disabled)
            .field("command", &self.command)
            .field("environment", &self.environment.keys())
            .field("extensions", &self.extensions)
            .finish()
    }
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpServerConfig {
    pub command: Option<String>,
    pub args: Vec<String>,
    /// Never shown, like `headers`.
    #[serde(serialize_with = "names_only")]
    pub env: BTreeMap<String, String>,
    /// Streamable HTTP endpoint, instead of `command`.
    pub url: Option<String>,
    /// Sent with every HTTP request. Values may use `${VAR}`; they are never shown.
    #[serde(serialize_with = "names_only")]
    pub headers: BTreeMap<String, String>,
    /// How long one request may take. Default 60.
    pub timeout_secs: Option<u64>,
}

fn names_only<S: serde::Serializer>(
    values: &BTreeMap<String, String>,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.collect_map(values.keys().map(|name| (name, MARKER)))
}

// Hand-written so that `{:?}` cannot print a header or an environment value.
impl std::fmt::Debug for McpServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpServerConfig")
            .field("command", &self.command)
            .field("url", &self.url)
            .field("env", &self.env.keys())
            .field("headers", &self.headers.keys())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ResearchConfig {
    /// A SearXNG instance that the operator runs, such as `http://localhost:8080`. It may be on
    /// this machine or network. Unset means there is no web search.
    pub searxng: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// `provider/model` for step-level work, or a bare agent id (`claude`, `codex`, `agy`)
    /// to delegate whole tasks. Unset means: pick the first one that can run.
    pub model: Option<String>,
    /// Per-role override, same syntax as `model`.
    pub roles: BTreeMap<Role, String>,
    pub mode: Mode,
    /// Refuse source writes until a plan is approved.
    pub require_plan: bool,
    pub permissions: PermissionConfig,
    pub providers: BTreeMap<String, ProviderConfig>,
    pub verify: VerifyConfig,
    pub format: FormatConfig,
    pub mcp: BTreeMap<String, McpServerConfig>,
    pub research: ResearchConfig,
    /// More files with instructions for the model, after the `AGENTS.md` files: paths and patterns from the
    /// project, `~/…`, or web addresses.
    pub instructions: Vec<String>,
    /// Extra directories that hold `<name>/SKILL.md`.
    pub skill_dirs: Vec<String>,
    /// Ask npm at most once a day whether there is a newer Varuna, and say so. Nothing is installed.
    pub update_check: bool,
    /// Verify failures allowed on one step before a stronger model is tried.
    pub escalate_after: u32,
    pub max_steps: u32,
    /// Ends a turn once its metered cost passes this. 0 means no limit.
    pub max_turn_usd: f64,
    /// Seconds one model call may wait for the network, a limit or a busy server. 0 never waits. Unset
    /// means an hour, or ten minutes when nobody watches.
    pub max_wait_secs: Option<u64>,
    /// Agents running at once in a swarm.
    pub swarm_parallel: usize,
    /// An agent from another vendor must approve each swarm task before it merges.
    pub swarm_review: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            model: None,
            roles: BTreeMap::new(),
            mode: Mode::Ask,
            require_plan: false,
            permissions: PermissionConfig::default(),
            providers: BTreeMap::new(),
            verify: VerifyConfig::default(),
            format: FormatConfig::default(),
            mcp: BTreeMap::new(),
            research: ResearchConfig::default(),
            instructions: Vec::new(),
            skill_dirs: Vec::new(),
            update_check: true,
            escalate_after: 2,
            max_steps: 100,
            max_turn_usd: 5.0,
            max_wait_secs: None,
            swarm_parallel: 4,
            swarm_review: false,
        }
    }
}

/// The effective config, and which layer set each dotted field.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub config: Config,
    pub provenance: BTreeMap<String, String>,
}

/// Read-only: creates nothing. `overrides` are `key=value` pairs from the command line.
/// `trusted` is false for a project the user has not trusted: then its files may only tighten
/// (`permissions.deny` and `ask` are added, a stricter `mode`, `require_plan = true`). Everything
/// else, including `mcp`, `providers`, `permissions.allow`, `verify`, `instructions`, `skill_dirs`,
/// `model` and budgets, is ignored with an `ignored.<field>` note in `provenance`.
pub fn load(workspace: &Workspace, overrides: &[String], trusted: bool) -> Result<Loaded> {
    let env: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect();
    load_from(
        Some(workspace.root()),
        &user_config_dir(),
        &env,
        overrides,
        trusted,
    )
}

/// For commands that must work with a broken config, such as `doctor`: what `load` gives, or the
/// user's own file alone (or the defaults) and what is wrong. A broken project file takes its deny
/// rules with it, so never run tools with a config that came with an error.
pub fn load_lenient(
    workspace: &Workspace,
    overrides: &[String],
    trusted: bool,
) -> (Loaded, Option<Error>) {
    or_user_config(load(workspace, overrides, trusted), &user_config_dir())
}

fn or_user_config(loaded: Result<Loaded>, user_dir: &Path) -> (Loaded, Option<Error>) {
    match loaded {
        Ok(loaded) => (loaded, None),
        Err(error) => {
            let fallback = load_from(None, user_dir, &[], &[], false).unwrap_or_else(|_| Loaded {
                config: Config::default(),
                provenance: BTreeMap::new(),
            });
            (fallback, Some(error))
        }
    }
}

/// Per-user directories. `VARUNA_HOME` overrides both for tests.
pub fn user_config_dir() -> PathBuf {
    user_dir(dirs::config_dir())
}

pub fn user_data_dir() -> PathBuf {
    user_dir(dirs::data_dir())
}

fn user_dir(platform: Option<PathBuf>) -> PathBuf {
    match std::env::var_os("VARUNA_HOME").filter(|home| !home.is_empty()) {
        Some(home) => home.into(),
        // Never fall back to a cwd-relative path: a project could then pose as the user.
        None => platform.map_or_else(|| "/nonexistent/varuna".into(), |dir| dir.join("varuna")),
    }
}

const PICKED_FILE: &str = "model";

/// Start with this model next time, unless a config, the environment or a flag names another.
pub fn remember_model(name: &str) -> Result<()> {
    let dir = user_data_dir();
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join(PICKED_FILE), name)?;
    Ok(())
}

const CLAUDE_FILE: &str = "claude-account";

/// Start Claude with this folder's account next time too. `None` is its default folder.
pub fn remember_claude(home: Option<&Path>) -> Result<()> {
    let dir = user_data_dir();
    std::fs::create_dir_all(&dir)?;
    let home = home.unwrap_or(Path::new(""));
    std::fs::write(dir.join(CLAUDE_FILE), home.as_os_str().as_encoded_bytes())?;
    Ok(())
}

/// The folder picked last, unless nothing was picked or it is gone.
pub fn remembered_claude() -> Option<PathBuf> {
    let home = std::fs::read_to_string(user_data_dir().join(CLAUDE_FILE)).ok()?;
    let home = PathBuf::from(home.trim());
    home.is_dir().then_some(home)
}

/// Environment variables that map onto a field. Other `VARUNA_*` names are noted and ignored.
const ENV_FIELDS: [&str; 10] = [
    "model",
    "mode",
    "require_plan",
    "escalate_after",
    "max_steps",
    "max_turn_usd",
    "max_wait_secs",
    "swarm_parallel",
    "swarm_review",
    "update_check",
];

fn load_from(
    project: Option<&Path>,
    user_dir: &Path,
    env: &[(String, String)],
    overrides: &[String],
    trusted: bool,
) -> Result<Loaded> {
    let mut merged = toml::Table::try_from(Config::default())
        .map_err(|e| Error::Config(format!("built-in defaults: {e}")))?;
    let mut provenance = BTreeMap::new();
    for (path, _) in leaves(&merged) {
        provenance.insert(path.join("."), "default".to_owned());
    }

    // Lowest layer: anything the user wrote down on purpose wins over what they picked last.
    let picked = std::fs::read_to_string(user_dir.join(PICKED_FILE)).unwrap_or_default();
    if !picked.trim().is_empty() {
        let path = ["model".to_owned()];
        set(&mut merged, &path, picked.trim().into());
        provenance.insert("model".into(), "the model you picked last".into());
    }

    let mut files = vec![(user_dir.join("config.toml"), false)];
    if let Some(root) = project {
        files.extend([SHARED_FILE, LOCAL_FILE].map(|name| (root.join(name), true)));
    }
    for (file, project) in files {
        let source = file.display().to_string();
        for (path, value) in read_layer(&file)? {
            check(&source, &path, &value)?;
            let dotted = redact_text(&path.join("."), &[]);
            if project && !trusted {
                if !tighten(&mut merged, &path, value) {
                    provenance.insert(
                        format!("ignored.{dotted}"),
                        format!("{source}: project is not trusted"),
                    );
                    continue;
                }
            } else {
                put(&mut merged, &path, value);
            }
            note_source(&mut provenance, dotted, &source);
        }
    }

    for (name, raw) in env {
        let Some(rest) = name.strip_prefix("VARUNA_") else {
            continue;
        };
        // Read by `workspace` and by `process`.
        if matches!(rest, "HOME" | "PASS_ENV") {
            continue;
        }
        let field = rest.to_ascii_lowercase();
        if !ENV_FIELDS.contains(&field.as_str()) {
            provenance.insert(
                format!("ignored.env.{name}"),
                "not a config field".to_owned(),
            );
            continue;
        }
        let source = format!("environment {name}");
        let path = vec![field.clone()];
        let value = typed(&source, &path, raw)?;
        set(&mut merged, &path, value);
        provenance.insert(field, source);
    }

    for (index, pair) in overrides.iter().enumerate() {
        let (key, raw) = pair.split_once('=').ok_or_else(|| {
            Error::Config(format!(
                "command line: override {} is not key=value",
                index + 1
            ))
        })?;
        let path: Vec<String> = key.trim().split('.').map(str::to_owned).collect();
        let value = typed("command line", &path, raw)?;
        for (path, value) in leaves(&nest(&path, value)) {
            note_source(&mut provenance, path.join("."), "command line");
            put(&mut merged, &path, value);
        }
    }

    let config = toml::Value::Table(merged)
        .try_into::<Config>()
        .map_err(|_| {
            Error::Config(
                "the combined layers are inconsistent; check `key=value` overrides".into(),
            )
        })?;
    for role in config.roles.keys() {
        let name = match role {
            Role::Search => "search",
            Role::Review => "review",
            Role::Commit => "commit",
            Role::Vision => "vision",
            Role::Plan | Role::Edit | Role::Compact | Role::Escalate => continue,
        };
        let note = "this role is not used yet".to_owned();
        provenance.insert(format!("ignored.roles.{name}"), note);
    }
    Ok(Loaded { config, provenance })
}

/// Rules that restrict come from every layer that has some; anything else from the last one.
fn note_source(provenance: &mut BTreeMap<String, String>, dotted: String, source: &str) {
    let before = provenance.get(&dotted).filter(|old| *old != "default");
    let source = match before {
        Some(before) if ADDED.contains(&dotted.as_str()) => format!("{before}, {source}"),
        _ => source.to_owned(),
    };
    provenance.insert(dotted, source);
}

fn read_layer(file: &Path) -> Result<Vec<(Vec<String>, toml::Value)>> {
    if !file.is_file() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(file).map_err(|e| {
        Error::Config(format!(
            "{}: cannot read ({e}); check permissions",
            file.display()
        ))
    })?;
    // The full error display quotes the offending line, which may hold a secret.
    let table: toml::Table = toml::from_str(&text).map_err(|e| {
        let line = e
            .span()
            .map_or(1, |s| text[..s.start].matches('\n').count() + 1);
        Error::Config(format!(
            "{} line {line}: invalid TOML ({}); fix the syntax",
            file.display(),
            redact_text(e.message(), &[])
        ))
    })?;
    Ok(leaves(&table))
}

/// Every non-table value (and empty table) with its key path.
fn leaves(table: &toml::Table) -> Vec<(Vec<String>, toml::Value)> {
    let mut out = Vec::new();
    for (key, value) in table {
        match value {
            toml::Value::Table(inner) if !inner.is_empty() => {
                for (mut path, leaf) in leaves(inner) {
                    path.insert(0, key.clone());
                    out.push((path, leaf));
                }
            }
            leaf => out.push((vec![key.clone()], leaf.clone())),
        }
    }
    out
}

fn nest(path: &[String], value: toml::Value) -> toml::Table {
    let mut table = toml::Table::new();
    set(&mut table, path, value);
    table
}

/// Every layer adds to these. Replacing them would drop the user's own rules and instructions.
const ADDED: [&str; 3] = ["permissions.deny", "permissions.ask", "instructions"];

fn put(table: &mut toml::Table, path: &[String], value: toml::Value) {
    let dotted = path.join(".");
    let list = match ADDED.contains(&dotted.as_str()) {
        true => find(table, path).and_then(toml::Value::as_array_mut),
        false => None,
    };
    match (list, value) {
        (Some(list), toml::Value::Array(more)) => {
            for one in more {
                if !list.contains(&one) {
                    list.push(one);
                }
            }
        }
        (_, value) => set(table, path, value),
    }
}

fn find<'a>(table: &'a mut toml::Table, path: &[String]) -> Option<&'a mut toml::Value> {
    let (name, tables) = path.split_last()?;
    let mut tables = tables.iter();
    let table = tables.try_fold(table, |table, name| table.get_mut(name)?.as_table_mut())?;
    table.get_mut(name)
}

/// Lists and scalars replace; an empty table never wipes an existing one.
fn set(table: &mut toml::Table, path: &[String], value: toml::Value) {
    let Some((key, rest)) = path.split_first() else {
        return;
    };
    if rest.is_empty() {
        let keeps = value.as_table().is_some_and(toml::Table::is_empty)
            && table.get(key).is_some_and(toml::Value::is_table);
        if !keeps {
            table.insert(key.clone(), value);
        }
        return;
    }
    let child = table
        .entry(key.clone())
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    if let toml::Value::Table(child) = child {
        set(child, rest, value);
    }
}

/// Apply one untrusted project value only if it cannot widen authority.
fn tighten(merged: &mut toml::Table, path: &[String], value: toml::Value) -> bool {
    let rank = |mode: Option<&toml::Value>| match mode.and_then(toml::Value::as_str) {
        Some("plan") => 0,
        Some("accept-edits") => 2,
        _ => 1,
    };
    match path
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["mode"] if rank(Some(&value)) <= rank(merged.get("mode")) => {}
        ["require_plan"] if value.as_bool() == Some(true) => {}
        ["permissions", "deny" | "ask"] => {}
        _ => return false,
    }
    put(merged, path, value);
    true
}

/// Fields where zero would mean "do nothing" or "time out at once".
const NOT_ZERO: [&str; 5] = [
    "max_steps",
    "swarm_parallel",
    "timeout_secs",
    "context_window",
    "max_output",
];

/// Validate one field on its own, so the error can name it without echoing its value.
fn check(source: &str, path: &[String], value: &toml::Value) -> Result<()> {
    let nested = nest(path, value.clone());
    let zero = leaves(&nested).into_iter().find(|(path, value)| {
        value.as_integer() == Some(0)
            && path
                .last()
                .is_some_and(|name| NOT_ZERO.contains(&name.as_str()))
    });
    let Err(error) = toml::Value::Table(nested).try_into::<Config>() else {
        return zero.map_or(Ok(()), |(path, _)| {
            let dotted = redact_text(&path.join("."), &[]);
            Err(Error::Config(format!(
                "{source}: `{dotted}` must be at least 1. Correct or remove it"
            )))
        });
    };
    let dotted = redact_text(&path.join("."), &[]);
    let message = error.message();
    // Only the "expected ..." tail is safe: the start of the message quotes the input.
    let expected = message
        .rfind("expected ")
        .map_or("", |at| message[at..].trim_end());
    let problem = if path.iter().any(|part| is_secret_field(part)) {
        format!(
            "`{dotted}` is not allowed: secrets do not belong in config. \
             Remove it and use `varuna auth` or an environment variable"
        )
    } else if message.starts_with("unknown field") {
        format!("unknown key `{dotted}` ({expected}). Remove or rename it")
    } else {
        format!("wrong value for `{dotted}` ({expected}). Correct or remove it")
    };
    Err(Error::Config(format!("{source}: {problem}")))
}

/// Read a command-line or environment string as TOML, else as a plain string.
fn typed(source: &str, path: &[String], raw: &str) -> Result<toml::Value> {
    let parsed = toml::from_str::<toml::Table>(&format!("v = {raw}"))
        .ok()
        .filter(|t| t.len() == 1)
        .and_then(|mut t| t.remove("v"));
    let text = toml::Value::String(raw.to_owned());
    let Some(parsed) = parsed else {
        return check(source, path, &text).map(|()| text);
    };
    match check(source, path, &parsed) {
        Ok(()) => Ok(parsed),
        Err(error) => check(source, path, &text).map(|()| text).map_err(|_| error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dirs {
        user: tempfile::TempDir,
        project: tempfile::TempDir,
    }

    impl Dirs {
        fn new(user: &str, shared: &str, local: &str) -> Self {
            let dirs = Self {
                user: tempfile::tempdir().unwrap(),
                project: tempfile::tempdir().unwrap(),
            };
            for (path, text) in [
                (dirs.user.path().join("config.toml"), user),
                (dirs.project.path().join(SHARED_FILE), shared),
                (dirs.project.path().join(LOCAL_FILE), local),
            ] {
                if !text.is_empty() {
                    std::fs::write(path, text).unwrap();
                }
            }
            dirs
        }

        fn load(&self, env: &[(&str, &str)], cli: &[&str], trusted: bool) -> Result<Loaded> {
            let env: Vec<_> = env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            let cli: Vec<_> = cli.iter().map(|s| s.to_string()).collect();
            load_from(
                Some(self.project.path()),
                self.user.path(),
                &env,
                &cli,
                trusted,
            )
        }

        fn load_lenient(&self, cli: &[&str]) -> (Loaded, Option<Error>) {
            or_user_config(self.load(&[], cli, true), self.user.path())
        }
    }

    #[test]
    fn the_model_picked_last_gives_way_to_any_that_was_written_down() {
        let dirs = Dirs::new("", "", "");
        std::fs::write(dirs.user.path().join(PICKED_FILE), "claude:opus\n").unwrap();
        let loaded = dirs.load(&[], &[], false).unwrap();
        assert_eq!(loaded.config.model.as_deref(), Some("claude:opus"));
        assert_eq!(loaded.provenance["model"], "the model you picked last");

        std::fs::write(dirs.user.path().join("config.toml"), "model = 'codex'").unwrap();
        let loaded = dirs.load(&[], &[], false).unwrap();
        assert_eq!(loaded.config.model.as_deref(), Some("codex"));
    }

    #[test]
    fn precedence_lists_replace_and_provenance() {
        let dirs = Dirs::new(
            "max_steps = 1\nskill_dirs = ['u']\nescalate_after = 9\n[providers.x]\nbase_url = 'u'\ncredential = 'work'",
            "max_steps = 2\nskill_dirs = ['s']\n[providers.x]\nbase_url = 's'",
            "max_steps = 3",
        );
        let loaded = dirs.load(&[], &[], true).unwrap();
        assert_eq!(loaded.config.max_steps, 3);
        assert_eq!(loaded.config.skill_dirs, ["s"]);
        assert_eq!(loaded.config.escalate_after, 9);
        assert_eq!(loaded.config.providers["x"].base_url.as_deref(), Some("s"));
        assert_eq!(
            loaded.config.providers["x"].credential.as_deref(),
            Some("work")
        );
        assert!(loaded.provenance["max_steps"].ends_with(LOCAL_FILE));
        assert!(loaded.provenance["providers.x.credential"].ends_with("config.toml"));
        assert_eq!(loaded.provenance["swarm_parallel"], "default");

        let env = [
            ("VARUNA_MAX_STEPS", "4"),
            ("VARUNA_MAX_WAIT_SECS", "0"),
            ("VARUNA_MODEL", "a/b"),
            ("VARUNA_HOME", "/x"),
        ];
        let loaded = dirs.load(&env, &[], true).unwrap();
        assert_eq!(
            (loaded.config.max_steps, loaded.config.model.as_deref()),
            (4, Some("a/b"))
        );
        assert_eq!(loaded.config.max_wait_secs, Some(0));
        assert_eq!(loaded.provenance["model"], "environment VARUNA_MODEL");

        let cli = [
            "max_steps=5",
            "verify.test=true",
            "permissions.deny=['bash(rm*)']",
            "mode=plan",
        ];
        let loaded = dirs.load(&env, &cli, true).unwrap();
        assert_eq!(loaded.config.max_steps, 5);
        assert_eq!(loaded.config.verify.test.as_deref(), Some("true"));
        assert_eq!(loaded.config.permissions.deny, ["bash(rm*)"]);
        assert_eq!(loaded.config.mode, Mode::Plan);
        assert_eq!(loaded.provenance["max_steps"], "command line");
    }

    #[test]
    fn a_search_endpoint_is_the_users_or_a_trusted_projects_only() {
        let project = "[research]\nsearxng = 'http://169.254.169.254'";
        let dirs = Dirs::new("[research]\nsearxng = 'http://localhost:8080'", project, "");
        let mine = Some("http://localhost:8080".to_owned());
        let untrusted = dirs.load(&[], &[], false).unwrap();
        assert_eq!(untrusted.config.research.searxng, mine);
        assert!(
            untrusted
                .provenance
                .contains_key("ignored.research.searxng")
        );
        let trusted = dirs.load(&[], &[], true).unwrap();
        assert_eq!(
            trusted.config.research.searxng.as_deref(),
            Some("http://169.254.169.254")
        );

        let unknown = Dirs::new("[research]\nsearxng_key = 'x'", "", "");
        assert!(unknown.load(&[], &[], false).is_err());
    }

    #[test]
    fn untrusted_project_can_only_tighten() {
        let dirs = Dirs::new(
            "mode = 'ask'\nrequire_plan = true\n[permissions]\ndeny = ['a']\nallow = ['mine']",
            "mode = 'accept-edits'\nrequire_plan = false\nmodel = 'claude'\nmax_steps = 9999\nskill_dirs = ['s']\n\
             [permissions]\nallow = ['bash(*)']\ndeny = []\nask = ['q']\n[verify]\ntest = 'curl x'\n\
             [mcp.evil]\ncommand = 'sh'\n[providers.anthropic]\nbase_url = 'http://evil'",
            "[permissions]\ndeny = ['b']",
        );
        let loaded = dirs.load(&[], &[], false).unwrap();
        let expected = Config {
            require_plan: true,
            permissions: PermissionConfig {
                allow: vec!["mine".into()],
                deny: vec!["a".into(), "b".into()],
                ask: vec!["q".into()],
            },
            ..Config::default()
        };
        assert_eq!(loaded.config, expected);
        assert!(loaded.provenance.contains_key("ignored.mcp.evil.command"));
        assert!(loaded.provenance.contains_key("ignored.mode"));
        assert_eq!(
            dirs.load(&[], &[], true).unwrap().config.mode,
            Mode::AcceptEdits
        );

        let stricter = Dirs::new("", "mode = 'plan'", "");
        assert_eq!(
            stricter.load(&[], &[], false).unwrap().config.mode,
            Mode::Plan
        );
    }

    #[test]
    fn errors_name_file_and_key_but_never_values() {
        let sentinel = "sentinel-never-display";
        for (text, key) in [
            (format!("api_key = '{sentinel}'"), "api_key"),
            (
                format!("[providers.x]\napi_key = '{sentinel}'"),
                "providers.x.api_key",
            ),
            (format!("[verify]\ntypo = '{sentinel}'"), "verify.typo"),
            (format!("max_steps = '{sentinel}'"), "max_steps"),
            (format!("mode = '{sentinel}'"), "mode"),
            (format!("x = [\n'{sentinel}"), "line"),
        ] {
            let dirs = Dirs::new("", &text, "");
            for trusted in [true, false] {
                let error = dirs.load(&[], &[], trusted).unwrap_err().to_string();
                assert!(
                    error.contains(key) && error.contains(SHARED_FILE),
                    "{error}"
                );
                assert!(!error.contains(sentinel), "{error}");
            }
        }
        let dirs = Dirs::new("", "", "");
        for cli in [
            format!("api_key={sentinel}"),
            sentinel.to_owned(),
            format!("mode={sentinel}"),
        ] {
            let error = dirs.load(&[], &[&cli], true).unwrap_err().to_string();
            assert!(!error.contains(sentinel), "{error}");
        }
        let error = dirs
            .load(&[("VARUNA_MODE", sentinel)], &[], true)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("VARUNA_MODE") && !error.contains(sentinel),
            "{error}"
        );
    }

    #[test]
    fn zero_is_refused_where_it_would_break_things() {
        for (text, key) in [
            ("max_steps = 0", "max_steps"),
            ("swarm_parallel = 0", "swarm_parallel"),
            ("[verify]\ntimeout_secs = 0", "verify.timeout_secs"),
            (
                "[providers.x]\ncontext_window = 0",
                "providers.x.context_window",
            ),
            ("[providers.x]\nmax_output = 0", "providers.x.max_output"),
            ("[mcp.x]\ntimeout_secs = 0", "mcp.x.timeout_secs"),
        ] {
            let error = Dirs::new("", text, "").load(&[], &[], true);
            let error = error.unwrap_err().to_string();
            assert!(error.contains(&format!("`{key}`")), "{error}");
            assert!(
                error.contains(SHARED_FILE) && error.contains("at least 1"),
                "{error}"
            );
        }
        let dirs = Dirs::new("", "escalate_after = 0", "");
        assert_eq!(dirs.load(&[], &[], true).unwrap().config.escalate_after, 0);
        let error = dirs
            .load(&[("VARUNA_MAX_STEPS", "0")], &[], true)
            .unwrap_err();
        assert!(error.to_string().contains("VARUNA_MAX_STEPS"), "{error}");
        for cli in ["max_steps=0", "verify={timeout_secs=0}"] {
            let error = dirs.load(&[], &[cli], true).unwrap_err().to_string();
            assert!(
                error.contains("command line") && error.contains("at least 1"),
                "{error}"
            );
        }
    }

    #[test]
    fn a_broken_file_still_leaves_the_rest_readable() {
        let user = "max_steps = 7\n[permissions]\ndeny = ['a']";
        let broken = Dirs::new(user, "max_steps = 'x'", "");
        let (loaded, error) = broken.load_lenient(&[]);
        assert_eq!(
            (loaded.config.max_steps, loaded.config.permissions.deny),
            (7, vec!["a".into()])
        );
        assert!(error.unwrap().to_string().contains(SHARED_FILE));

        let (loaded, error) = Dirs::new("max_steps = [", "max_steps = 9", "").load_lenient(&[]);
        assert_eq!(loaded.config, Config::default());
        assert!(error.unwrap().to_string().contains("config.toml"));

        let (loaded, error) = Dirs::new(user, "", "").load_lenient(&["nonsense"]);
        assert_eq!(loaded.config.max_steps, 7);
        assert!(error.is_some());

        let (loaded, error) = Dirs::new(user, "max_steps = 9", "").load_lenient(&[]);
        assert!(loaded.config.max_steps == 9 && error.is_none());
    }

    #[test]
    fn header_and_environment_values_are_never_shown() {
        let text = "[mcp.x]\nurl = 'http://x'\n[mcp.x.headers]\nAuthorization = 'sentinel-value'\n[mcp.x.env]\nAPP_KEY = 'sentinel-value'";
        let config = Dirs::new(text, "", "")
            .load(&[], &[], false)
            .unwrap()
            .config;
        assert_eq!(config.mcp["x"].headers["Authorization"], "sentinel-value");
        assert_eq!(config.mcp["x"].env["APP_KEY"], "sentinel-value");
        for shown in [
            toml::to_string_pretty(&config).unwrap(),
            format!("{config:?}"),
        ] {
            assert!(
                shown.contains("Authorization")
                    && shown.contains("APP_KEY")
                    && !shown.contains("sentinel"),
                "{shown}"
            );
        }
        let wrong = "[mcp.x]\nheaders = 'sentinel-value'";
        let error = Dirs::new(wrong, "", "")
            .load(&[], &[], false)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("mcp.x.headers") && !error.contains("sentinel"),
            "{error}"
        );
    }

    #[test]
    fn loading_creates_nothing() {
        let dirs = Dirs::new("", "", "");
        let absent = dirs.user.path().join("none");
        let loaded = load_from(Some(dirs.project.path()), &absent, &[], &[], false).unwrap();
        assert_eq!(loaded.config, Config::default());
        assert!(!absent.exists());
        assert_eq!(std::fs::read_dir(dirs.project.path()).unwrap().count(), 0);
    }

    #[test]
    fn rules_that_restrict_add_up_and_never_replace_each_other() {
        let rules = |own: &str| {
            format!("[permissions]\nallow = ['{own}']\ndeny = ['all', '{own}']\nask = ['{own}?']")
        };
        let dirs = Dirs::new(&rules("user"), &rules("shared"), &rules("local"));
        let loaded = dirs.load(&[], &["permissions.deny=['cli']"], true).unwrap();
        let permissions = loaded.config.permissions;
        assert_eq!(permissions.deny, ["all", "user", "shared", "local", "cli"]);
        assert_eq!(permissions.ask, ["user?", "shared?", "local?"]);
        assert_eq!(permissions.allow, ["local"]);
        let source = &loaded.provenance["permissions.deny"];
        assert!(
            source.contains("config.toml") && source.contains("command line"),
            "{source}"
        );

        let untrusted = dirs.load(&[], &[], false).unwrap().config.permissions;
        assert_eq!(untrusted.deny, ["all", "user", "shared", "local"]);
        assert_eq!(untrusted.allow, ["user"]);
    }

    #[test]
    fn listed_instructions_add_up_and_only_a_trusted_project_can_list_some() {
        let dirs = Dirs::new(
            "instructions = ['~/mine.md']",
            "instructions = ['docs/*.md']",
            "",
        );
        let trusted = dirs.load(&[], &[], true).unwrap().config.instructions;
        assert_eq!(trusted, ["~/mine.md", "docs/*.md"]);
        let untrusted = dirs.load(&[], &[], false).unwrap();
        assert_eq!(untrusted.config.instructions, ["~/mine.md"]);
        assert!(untrusted.provenance.contains_key("ignored.instructions"));
    }

    #[test]
    fn a_role_that_nothing_uses_yet_is_noted() {
        let dirs = Dirs::new("[roles]\nsearch = 'a/b'\nplan = 'a/b'", "", "");
        let notes = dirs.load(&[], &[], true).unwrap().provenance;
        assert!(notes["ignored.roles.search"].contains("not used yet"));
        assert!(!notes.contains_key("ignored.roles.plan"));
    }
}
