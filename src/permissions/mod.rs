//! Three-valued permission. The model proposes; this decides.

use async_trait::async_trait;

use crate::config::{Mode, PermissionConfig};
use crate::protocol::ToolCall;
use crate::tools::Subject;
use crate::workspace::Workspace;

pub mod checkpoint;
pub mod trust;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Reason shown to the model and the user.
    Deny(String),
    Ask(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Approval {
    Once,
    /// Also allow this exact rule for the rest of the session.
    Session(String),
    Deny(String),
}

/// Asks a human, inline, and resumes the same call.
#[async_trait]
pub trait Approver: Send + Sync {
    async fn approve(&self, call: &ToolCall, reason: &str, suggested_rule: &str) -> Approval;
}

/// For non-interactive runs: an unanswerable question means deny.
pub struct DenyAll;

#[async_trait]
impl Approver for DenyAll {
    async fn approve(&self, _call: &ToolCall, reason: &str, rule: &str) -> Approval {
        Approval::Deny(format!(
            "{reason}. This run cannot ask; allow it with permissions.allow = [\"{rule}\"]"
        ))
    }
}

#[derive(Debug, Clone)]
pub struct Policy {
    pub mode: Mode,
    pub rules: PermissionConfig,
    /// `require_plan` is on and no plan is approved yet.
    pub plan_pending: bool,
    #[allow(dead_code)]
    session_allow: Vec<String>,
}

impl Policy {
    pub fn new(mode: Mode, rules: PermissionConfig, plan_pending: bool) -> Self {
        Self { mode, rules, plan_pending, session_allow: Vec::new() }
    }

    /// Precedence: built-in deny > deny rule > plan gate > plan mode > ask rule > allow rule > mode default.
    /// A compound shell command is allowed only if every part is.
    pub fn decide(&self, _tool: &str, _subjects: &[Subject], _workspace: &Workspace) -> Decision {
        todo!("group D")
    }

    pub fn allow_for_session(&mut self, rule: String) {
        self.session_allow.push(rule);
    }

    /// The narrowest rule that would allow this call next time, e.g. `bash(cargo test*)`.
    pub fn suggest_rule(&self, _tool: &str, _subjects: &[Subject], _workspace: &Workspace) -> String {
        todo!("group D")
    }
}
