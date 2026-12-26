//! Layered configuration: defaults < user < varuna.toml < varuna.local.toml < VARUNA_* env < CLI.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::protocol::Role;
use crate::{Result, workspace::Workspace};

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

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpServerConfig {
    pub command: Option<String>,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// Streamable HTTP endpoint, instead of `command`.
    pub url: Option<String>,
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
    pub mcp: BTreeMap<String, McpServerConfig>,
    /// Extra directories that hold `<name>/SKILL.md`.
    pub skill_dirs: Vec<String>,
    /// Verify failures allowed on one step before a stronger model is tried.
    pub escalate_after: u32,
    pub max_steps: u32,
    /// Agents running at once in a swarm.
    pub swarm_parallel: usize,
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
            mcp: BTreeMap::new(),
            skill_dirs: Vec::new(),
            escalate_after: 2,
            max_steps: 100,
            swarm_parallel: 4,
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
/// `trusted` is false for a project the user has not trusted: then `mcp`, `providers`,
/// `permissions.allow`, `verify` and `skill_dirs` from project files are ignored, with a note in `provenance`.
pub fn load(_workspace: &Workspace, _overrides: &[String], _trusted: bool) -> Result<Loaded> {
    todo!("group A")
}

/// Per-user directories. `VARUNA_HOME` overrides both for tests.
pub fn user_config_dir() -> std::path::PathBuf {
    todo!("group A")
}

pub fn user_data_dir() -> std::path::PathBuf {
    todo!("group A")
}
