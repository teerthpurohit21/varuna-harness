//! What codex holds itself to while it works for us: its sandbox, which files stay closed, and when it
//! asks. All of it is ours, none is left to the user's own codex settings, and it is read back.

use std::ffi::OsString;
use std::path::PathBuf;

use serde_json::{Map, Value, json};

use super::files::{Files, PROJECT};
use super::{apart, files};
use crate::backends::agent::deny;
use crate::permissions::Consent;
use crate::protocol::{DelegateAccess, Delegation};

const READ: &str = "read";
const WRITE: &str = "write";
/// Codex writes every path of our profile into each request to its provider, unless these are off. Then we
/// say what the model has to know, in `in_words`.
const TOLD_THE_PROVIDER: [&str; 2] = [
    "include_permissions_instructions",
    "include_environment_context",
];
const US: &str = "user";
/// Lets a command ask for more than its sandbox allows, in the same call. For one that the user's own codex
/// rules allow it gets that without a question, so it is always off.
const MORE_IN_PASSING: &str = "exec_permission_approvals";
/// Lets codex ask for more on its own, which is always a question.
const MORE_BY_ASKING: &str = "request_permissions_tool";
/// More than codex has features, so that they come on one page.
const EVERY_FEATURE: u32 = 1000;

/// What codex may ask while it works. The rest of what its sandbox does not allow fails.
#[derive(Clone, Copy, PartialEq)]
enum Asks {
    Everything,
    /// While it may change nothing. A yes to a command would let that out of the sandbox.
    ForFolders,
    Nothing,
}

impl Asks {
    /// The same in codex's words.
    fn policy(self) -> Value {
        match self {
            Self::Everything => json!("on-request"),
            Self::ForFolders => json!({"granular": {
                "sandbox_approval": false,
                "rules": false,
                "skill_approval": false,
                "request_permissions": true,
                "mcp_elicitations": false,
            }}),
            Self::Nothing => json!("never"),
        }
    }
}

pub(super) struct Limits<'a> {
    /// The name of our permission profile, new each time. Codex adds up what it finds under one name, and a
    /// project's own settings could add to one that is known.
    profile: String,
    /// What it may do in the project without a question.
    may: &'static str,
    asks: Asks,
    files: &'a Files,
}

impl<'a> Limits<'a> {
    /// Plan and ask mode only read. In ask mode each change is one that it has to ask for, and so it is
    /// one that we show. That is also how a rule of the user about commands comes to be looked at: inside a
    /// sandbox that allows them, codex runs them without a word.
    pub(super) fn of(task: &Delegation, files: &'a Files) -> Self {
        Self::with(task, files, task.consent.as_ref())
    }

    /// For a way of running codex in which nobody hears its questions.
    pub(super) fn unasked(task: &Delegation, files: &'a Files) -> Self {
        Self::with(task, files, None)
    }

    fn with(task: &Delegation, files: &'a Files, consent: Option<&Consent>) -> Self {
        let asks = match (consent, task.access) {
            (None, _) => Asks::Nothing,
            (_, DelegateAccess::ReadOnly) => Asks::ForFolders,
            _ => Asks::Everything,
        };
        let ruled = consent.is_some_and(|consent| {
            let rules = &consent.policy.rules;
            let mut rules = rules.deny.iter().chain(&rules.ask);
            rules.any(|rule| deny::is_about_commands(rule))
        });
        let writes = task.access == DelegateAccess::WorkspaceWrite && !ruled;
        Self {
            profile: format!("varuna_{}", uuid::Uuid::new_v4().simple()),
            may: match writes && !deny::denies_every_edit(&task.deny) {
                true => WRITE,
                false => READ,
            },
            asks,
            files,
        }
    }

    fn features(&self) -> [(&'static str, bool); 2] {
        [
            (MORE_IN_PASSING, false),
            (MORE_BY_ASKING, self.asks != Asks::Nothing),
        ]
    }

    /// Codex's own configuration for this one conversation.
    fn config(&self, task: &Delegation) -> Map<String, Value> {
        let asks = self.asks == Asks::Everything;
        let mut files = deny::codex_files(&task.deny, &task.workdir, asks);
        self.files.add_to(&mut files);
        let mut config = Map::new();
        config.extend(silent());
        config.insert("default_permissions".into(), json!(self.profile));
        config.insert(
            "permissions".into(),
            json!({self.profile.as_str(): profile(files, self.may)}),
        );
        config.insert("projects".into(), trusted(task));
        // Also after a yes a command has no network, because files that stay closed keep the sandbox on. So
        // codex needs a way to ask for it.
        let features: Map<_, _> = (self.features().into_iter())
            .map(|(name, on)| (name.to_owned(), json!(on)))
            .collect();
        config.insert("features".into(), features.into());
        config.insert("suppress_unstable_features_warning".into(), json!(true));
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
            "approvalPolicy": self.asks.policy(),
            // The user's settings can name a model that answers in their place.
            "approvalsReviewer": US,
            "config": self.config(task),
        })
    }

    /// For `codex exec`, which says nothing back. With `--strict-config` it ends before it starts
    /// when it does not know one of them.
    pub(super) fn as_flags(&self, task: &Delegation) -> Vec<OsString> {
        let mut config = self.config(task);
        config.insert("approval_policy".into(), self.asks.policy());
        config.insert("approvals_reviewer".into(), json!(US));
        let mut args = vec!["--strict-config".into()];
        args.extend(flags(config));
        args
    }

    /// Where codex may write without a question.
    pub(super) fn writable(&self, task: &Delegation) -> Vec<PathBuf> {
        if self.may != WRITE {
            return Vec::new();
        }
        // Without one codex would not have started.
        let temp = apart::own_temp().ok();
        let shared = (!cfg!(target_os = "linux")).then(|| PathBuf::from("/tmp"));
        let folders = [Some(task.workdir.clone()), temp, shared];
        folders.into_iter().flatten().map(files::real).collect()
    }

    /// What the model has to know about its limits, without a path: this goes to the provider.
    pub(super) fn in_words(&self) -> String {
        const SEES: &str = "Your commands run in a sandbox. They see this project, the system's own programs and the usual folders of build tools. Everything else, such as another project or the rest of the home folder, looks as if it did not exist. So `No such file or directory` and `command not found` can mean that something is closed, not that it is missing.";
        const ASK: &str = "If the work needs such a folder, ask for exactly that one with `request_permissions`, under `file_system.read` and with a reason. The user decides, and a yes lasts for this turn.";
        const NETWORK: &str = "There is no network either, and you can ask for it in the same way.";
        const NO_MORE: &str = "Nothing else can be opened now, and there is no network.";
        const NOBODY: &str = "Nobody can open more while you work, and there is no network. If the work needs a folder that is closed, say in your answer which one and what for.";
        const WRITES: &str = "You may change files in this project and in `$TMPDIR`. Git's own folder and the folders of build tools are only read, so give a tool that has to write to its cache one below `$TMPDIR`.";
        const EDITS: &str = "Your commands can only read. Change files with your edit tool, and the user is asked about each change.";
        const READS: &str = "You can only read, and a command that changes something fails.";
        const ESCALATE: &str = "For a command that has to do more than this, set `sandbox_permissions` to `require_escalated` and put a short question into `justification`.";
        const CLOSED: &str = "Files with secrets, and those that the user has closed, stay closed. Do not look for a way around that.";

        let mut words = vec![SEES];
        words.extend(match self.asks {
            Asks::Everything => &[ASK, NETWORK][..],
            Asks::ForFolders => &[ASK, NO_MORE],
            Asks::Nothing => &[NOBODY],
        });
        words.push(match (self.may, self.asks) {
            (WRITE, _) => WRITES,
            (_, Asks::Everything) => EDITS,
            _ => READS,
        });
        if self.asks == Asks::Everything {
            words.push(ESCALATE);
        }
        words.push(CLOSED);
        let today = chrono::Local::now().format("%Y-%m-%d");
        format!("{}\nToday is {today}.", words.join("\n"))
    }

    /// What codex says it will hold itself to, against what we asked for. `Err` names the difference.
    pub(super) fn check(&self, thread: &Value) -> Result<(), String> {
        let sandbox = match self.may {
            WRITE => "workspaceWrite",
            _ => "readOnly",
        };
        let profile = &thread["activePermissionProfile"];
        let got = &thread["sandbox"];
        let more = got["writableRoots"]
            .as_array()
            .is_some_and(|more| !more.is_empty());
        let wanted = [
            ("who is asked", json!(US), &thread["approvalsReviewer"]),
            (
                "when it asks",
                self.asks.policy(),
                &thread["approvalPolicy"],
            ),
            ("its limits", json!(self.profile), &profile["id"]),
            ("their base", Value::Null, &profile["extends"]),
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

    /// The same for the features. One that is not in the list may be on for good, so that is a difference.
    pub(super) fn check_features(&self, listed: &Value) -> Result<(), String> {
        let listed = listed["data"].as_array().map_or(&[][..], Vec::as_slice);
        for (name, asked) in self.features() {
            let got = listed.iter().find(|feature| feature["name"] == name);
            let got = got.map_or(&Value::Null, |feature| &feature["enabled"]);
            if *got != asked {
                return Err(format!("{name}: asked for {asked}, got {got}"));
            }
        }
        Ok(())
    }
}

/// For `experimentalFeature/list`, which says what is on in this conversation.
pub(super) fn features_of(thread: &str) -> Value {
    json!({"threadId": thread, "limit": EVERY_FEATURE})
}

/// Whether codex trusts this folder. Varuna has asked the user before it starts any agent here. Without it
/// codex leaves out the project's `AGENTS.md`, or notes its own answer in the user's settings.
fn trusted(task: &Delegation) -> Value {
    let folder = task.workdir.display().to_string();
    json!({folder: {"trust_level": "trusted"}})
}

fn silent() -> impl Iterator<Item = (String, Value)> {
    TOLD_THE_PROVIDER
        .map(|name| (name.into(), json!(false)))
        .into_iter()
}

/// Without a base, so that nothing is open but what stands here and the system's own programs.
fn profile(mut files: Value, may: &str) -> Value {
    files[PROJECT]["."] = json!(may);
    files[":minimal"] = json!(READ);
    files[":tmpdir"] = json!(may);
    if files[":slash_tmp"].is_null() {
        files[":slash_tmp"] = json!(may);
    }
    json!({"filesystem": files})
}

/// For the start of `codex app-server`, which reads the project's settings before it hears more. In a
/// conversation a newer codex says nothing about a setting that it does not know, and here it ends.
pub(super) fn first_flags(task: &Delegation) -> Vec<OsString> {
    let trusted = ("projects".to_owned(), trusted(task));
    flags(silent().chain([trusted]))
}

/// For a codex that is only asked what it knows.
pub(super) fn silent_flags() -> Vec<OsString> {
    flags(silent())
}

/// Whether codex knows the settings that keep our profile from its provider. An older one takes any name.
pub(super) fn is_silent(config: &Value) -> bool {
    TOLD_THE_PROVIDER.iter().all(|name| config[name] == false)
}

/// For `codex sandbox`: something that does nothing, in a profile like ours. It is on the command line, where
/// everybody on this computer can read it, so it does not say what the user has closed.
pub(super) fn trial(task: &Delegation, files: &Files) -> Vec<OsString> {
    let name = format!("varuna_{}", uuid::Uuid::new_v4().simple());
    let mut named = deny::codex_files(&[], &task.workdir, false);
    files.without_names().add_to(&mut named);
    let settings = [
        ("projects", trusted(task)),
        ("permissions", json!({name.as_str(): profile(named, READ)})),
    ];
    let mut args = vec!["sandbox".into()];
    args.extend(flags(settings.map(|(name, value)| (name.into(), value))));
    args.extend(["-P", name.as_str(), "--"].map(OsString::from));
    let nothing: &[&str] = match cfg!(windows) {
        true => &["cmd", "/c", "exit 0"],
        false => &["true"],
    };
    args.extend(nothing.iter().map(OsString::from));
    args
}

fn flags(settings: impl IntoIterator<Item = (String, Value)>) -> Vec<OsString> {
    let settings = settings.into_iter();
    let flags =
        settings.flat_map(|(name, value)| ["-c".into(), format!("{name}={}", toml(&value)).into()]);
    flags.collect()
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
