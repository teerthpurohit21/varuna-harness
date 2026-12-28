//! What codex holds itself to while it works for us: its sandbox, which files stay closed, and when it
//! asks. All of it is ours, none is left to the user's own codex settings, and it is read back.

use std::ffi::OsString;

use serde_json::{Map, Value, json};

use crate::backends::agent::deny;
use crate::protocol::{DelegateAccess, Delegation};

const READ_ONLY: &str = ":read-only";
const WORKSPACE: &str = ":workspace";
/// It stops before everything that its sandbox does not allow.
const ASKS: &str = "on-request";
/// What the sandbox does not allow fails.
const NEVER_ASKS: &str = "never";
const US: &str = "user";

pub(super) struct Limits {
    /// The name of our permission profile, new each time. Codex adds up what it finds under one name, and a
    /// project's own settings could add to one that is known.
    profile: String,
    /// The profile that ours starts from.
    extends: &'static str,
    asks: &'static str,
}

impl Limits {
    /// Plan and ask mode only read. In ask mode each change is one that it has to ask for, and so it is
    /// one that we show.
    pub(super) fn of(task: &Delegation) -> Self {
        let writes = task.access == DelegateAccess::WorkspaceWrite;
        let asks = task.access != DelegateAccess::ReadOnly && task.consent.is_some();
        Self {
            profile: format!("varuna_{}", uuid::Uuid::new_v4().simple()),
            extends: match writes && !deny::denies_every_edit(&task.deny) {
                true => WORKSPACE,
                false => READ_ONLY,
            },
            asks: if asks { ASKS } else { NEVER_ASKS },
        }
    }

    /// For a way of running codex in which nobody hears its questions.
    pub(super) fn unasked(task: &Delegation) -> Self {
        Self {
            asks: NEVER_ASKS,
            ..Self::of(task)
        }
    }

    /// Codex's own configuration for this one conversation.
    fn config(&self, task: &Delegation) -> Map<String, Value> {
        let asks = self.asks == ASKS;
        let files = deny::codex_files(&task.deny, &task.workdir, asks);
        let profile = json!({"extends": self.extends, "filesystem": files});
        let mut config = Map::new();
        config.insert("default_permissions".into(), json!(self.profile));
        config.insert(
            "permissions".into(),
            json!({self.profile.as_str(): profile}),
        );
        config.insert("projects".into(), trusted(task));
        if asks {
            // Without it a command that the user allows still has no network: files that stay closed keep
            // the sandbox on, also after a yes.
            config.insert(
                "features".into(),
                json!({"exec_permission_approvals": true}),
            );
            config.insert("suppress_unstable_features_warning".into(), json!(true));
        }
        if task.deny.iter().any(|rule| deny::closes_web_search(rule)) {
            config.insert("web_search".into(), json!("disabled"));
        }
        if let Some(tools) = &task.tools {
            let server = json!({
                "command": tools.command,
                "args": tools.args,
                "tool_timeout_sec": task.timeout.as_secs(),
                // It asks by itself before it starts anybody.
                "default_tools_approval_mode": "approve",
            });
            config.insert("mcp_servers".into(), json!({"varuna": server}));
        }
        config
    }

    /// For `thread/start` and for `thread/resume`: a conversation does not keep them.
    pub(super) fn of_thread(&self, task: &Delegation) -> Value {
        json!({
            "cwd": task.workdir,
            "approvalPolicy": self.asks,
            // The user's settings can name a model that answers in their place.
            "approvalsReviewer": US,
            "config": self.config(task),
        })
    }

    /// For `codex exec`, which says nothing back. With `--strict-config` it ends before it starts
    /// when it does not know one of them.
    pub(super) fn as_flags(&self, task: &Delegation) -> Vec<OsString> {
        let mut config = self.config(task);
        config.insert("approval_policy".into(), json!(self.asks));
        config.insert("approvals_reviewer".into(), json!(US));
        let mut flags = vec!["--strict-config".into()];
        for (key, value) in &config {
            flags.push("-c".into());
            flags.push(format!("{key}={}", toml(value)).into());
        }
        flags
    }

    /// What codex says it will hold itself to, against what we asked for. `Err` names the difference.
    pub(super) fn check(&self, thread: &Value) -> Result<(), String> {
        let sandbox = match self.extends {
            WORKSPACE => "workspaceWrite",
            _ => "readOnly",
        };
        let profile = &thread["activePermissionProfile"];
        let got = &thread["sandbox"];
        let more = got["writableRoots"]
            .as_array()
            .is_some_and(|more| !more.is_empty());
        let wanted = [
            ("who is asked", json!(US), &thread["approvalsReviewer"]),
            ("when it asks", json!(self.asks), &thread["approvalPolicy"]),
            ("its limits", json!(self.profile), &profile["id"]),
            ("their base", json!(self.extends), &profile["extends"]),
            ("its sandbox", json!(sandbox), &got["type"]),
            ("network", json!(false), &got["networkAccess"]),
        ];
        for (what, asked, got) in wanted {
            if asked != *got {
                return Err(format!("{what}: asked for {asked}, got {got}"));
            }
        }
        match more {
            true => Err(format!("it may also write in {}", got["writableRoots"])),
            false => Ok(()),
        }
    }
}

/// Whether codex trusts this folder. Varuna has asked the user before it starts any agent here. Without it
/// codex leaves out the project's `AGENTS.md`, or notes its own answer in the user's settings.
fn trusted(task: &Delegation) -> Value {
    let folder = task.workdir.display().to_string();
    json!({folder: {"trust_level": "trusted"}})
}

/// The same for the start of `codex app-server`, which reads the project's settings before it hears more.
pub(super) fn trusted_flags(task: &Delegation) -> [OsString; 2] {
    let trusted = format!("projects={}", toml(&trusted(task)));
    ["-c".into(), trusted.into()]
}

/// TOML on one line. The two write strings, numbers and lists alike.
fn toml(value: &Value) -> String {
    match value {
        Value::Object(fields) => {
            let fields = fields
                .iter()
                .map(|(key, value)| format!("{}={}", json!(key), toml(value)));
            format!("{{{}}}", fields.collect::<Vec<_>>().join(","))
        }
        other => other.to_string(),
    }
}
