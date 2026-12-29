//! What agy is told for one run: to ask about everything. It stands beside the user's own settings, which
//! stay as they are.

use std::ffi::OsString;
use std::io::{Error, ErrorKind, Write};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::process::{Scrap, clear_left};
use crate::protocol::DelegateAccess;
use crate::workspace::Workspace;

/// agy's own folder in the user's home.
const DATA: &str = ".gemini/antigravity-cli";
const PREFIX: &str = "varuna-";
const SETTINGS: &str = "settings.json";
/// The folder with our hook, which agy takes for a second project.
const RULES: &str = "rules";
/// All that agy has rules for. Its hooks reach the other tools too, but one that fails counts as a yes.
const ASK: [&str; 6] = [
    "command(*)",
    "write_file(*)",
    "read_file(*)",
    "read_url(*)",
    "execute_url(*)",
    "mcp(*)",
];
/// Only this answer leaves the user's own deny rules for agy in force. A forced question would not.
const HOOK: &str = if cfg!(windows) {
    r#"echo {"decision":"ask"}"#
} else {
    r#"cat >/dev/null; echo '{"decision":"ask"}'"#
};

/// It goes when this is dropped, so that has to be after agy has ended.
pub(in super::super) struct Folder {
    scrap: Scrap,
    data: PathBuf,
}

impl Folder {
    pub(in super::super) fn new(home: &Path, access: DelegateAccess) -> std::io::Result<Self> {
        let data = home.join(DATA);
        let file = data.join(SETTINGS);
        let settings = with_questions(&file, access).map_err(|e| {
            let why = format!(
                "{} cannot be used: {e}. agy would leave out all of it, your own rules too. Correct it first",
                file.display()
            );
            Error::new(ErrorKind::InvalidData, why)
        })?;
        let scrap = Scrap::new(&data, PREFIX)?;
        let agents = scrap.path().join(RULES).join(".agents");
        std::fs::create_dir_all(&agents)?;
        let hook = json!({"type": "command", "command": HOOK});
        let hooks = json!({"varuna": {"PreToolUse": [{"matcher": "*", "hooks": [hook]}]}});
        write(&agents.join("hooks.json"), &hooks)?;
        write(&scrap.path().join(SETTINGS), &settings)?;
        Ok(Self { scrap, data })
    }

    /// No other server can be called this, because nobody can guess it.
    pub(super) fn name(&self) -> String {
        let name = self.scrap.path().file_name().unwrap_or_default();
        name.to_string_lossy().into_owned()
    }

    pub(super) fn args(&self) -> [OsString; 4] {
        [
            "--cli_dir_name".into(),
            self.name().into(),
            "--add-dir".into(),
            self.scrap.path().join(RULES).into(),
        ]
    }

    /// Whether agy keeps this file for itself: plans and long output of one conversation.
    pub(super) fn is_note(&self, conversation: &str, path: &str) -> bool {
        !conversation.is_empty() && self.has(&format!("brain/{conversation}"), path)
    }

    /// Whether agy came with this file, to look up how it works itself.
    pub(super) fn is_handbook(&self, path: &str) -> bool {
        self.has("builtin", path)
    }

    fn has(&self, folder: &str, path: &str) -> bool {
        // It follows every link, so that none leads out of there.
        let file = Workspace::at(&self.data).and_then(|data| {
            let file = data.resolve(path)?;
            Ok(file.starts_with(data.root().join(folder)))
        });
        // What cannot be found out is none of agy's.
        file.unwrap_or(false)
    }
}

/// What a killed Varuna left there.
pub(in super::super) fn clear_leftovers(home: &Path) {
    clear_left(&home.join(DATA), PREFIX);
}

/// The user's settings, without what lets agy act on its own.
fn with_questions(file: &Path, access: DelegateAccess) -> std::io::Result<Value> {
    let text = match std::fs::read_to_string(file) {
        Err(e) if e.kind() == ErrorKind::NotFound => "{}".into(),
        read => read?,
    };
    let mut settings: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))?;
    let wrong = |what: &str| Error::new(ErrorKind::InvalidData, format!("{what} in it"));
    let Some(fields) = settings.as_object_mut() else {
        return Err(wrong("there is no object"));
    };
    let theirs = |key: &str| match &fields["permissions"][key] {
        Value::Null => Ok(Vec::new()),
        Value::Array(rules) => Ok(rules.clone()),
        _ => Err(wrong(&format!("permissions.{key} is no list"))),
    };
    let theirs = match fields.get("permissions") {
        None | Some(Value::Null) => [Vec::new(), Vec::new()],
        Some(Value::Object(_)) => [theirs("ask")?, theirs("deny")?],
        Some(_) => return Err(wrong("permissions is no object")),
    };
    let [mut ask, mut deny] = theirs;
    ask.extend(ASK.map(Value::from));
    if access == DelegateAccess::ReadOnly {
        // It goes on after this, and ends its turn after a no of ours.
        deny.push("write_file(*)".into());
    }
    for (key, value) in [
        ("toolPermission", json!("request-review")),
        ("agentMode", json!("")),
        ("allowNonWorkspaceAccess", json!(false)),
        ("permissions", json!({"ask": ask, "deny": deny})),
    ] {
        fields.insert(key.into(), value);
    }
    Ok(settings)
}

/// The settings can hold the password of a proxy.
fn write(file: &Path, value: &Value) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(file)?.write_all(value.to_string().as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A home with these settings, and what agy is given there.
    fn given(settings: Option<&str>, access: DelegateAccess) -> std::io::Result<Value> {
        let home = tempfile::tempdir().unwrap();
        let data = home.path().join(DATA);
        std::fs::create_dir_all(&data).unwrap();
        if let Some(settings) = settings {
            std::fs::write(data.join(SETTINGS), settings).unwrap();
        }
        let folder = Folder::new(home.path(), access)?;
        let given = std::fs::read(folder.scrap.path().join(SETTINGS)).unwrap();
        let hooks = folder.scrap.path().join(RULES).join(".agents/hooks.json");
        #[cfg(unix)]
        for file in [&hooks, &folder.scrap.path().join(SETTINGS)] {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let hooks: Value = serde_json::from_slice(&std::fs::read(hooks).unwrap()).unwrap();
        assert_eq!(hooks["varuna"]["PreToolUse"][0]["matcher"], "*");
        drop(folder);
        // The user's own file is as it was, and nothing else is there.
        let left = std::fs::read_dir(&data).unwrap().count();
        assert_eq!(left, usize::from(settings.is_some()));
        if let Some(settings) = settings {
            let theirs = std::fs::read_to_string(data.join(SETTINGS)).unwrap();
            assert_eq!(theirs, settings);
        }
        Ok(serde_json::from_slice(&given).unwrap())
    }

    #[test]
    fn agy_asks_about_everything_whatever_the_user_allows_it_elsewhere() {
        let theirs = r#"{"modelProvider":"gemini","toolPermission":"always-proceed","agentMode":"accept-edits",
            "allowNonWorkspaceAccess":true,"permissions":{"allow":["command(*)"],"ask":["command(rm)"],"deny":["read_file(.env)"]}}"#;
        let given = given(Some(theirs), DelegateAccess::WorkspaceWrite).unwrap();
        assert_eq!(given["modelProvider"], "gemini");
        assert_eq!(given["toolPermission"], "request-review");
        assert_eq!(given["agentMode"], "");
        assert_eq!(given["allowNonWorkspaceAccess"], false);
        let permissions = &given["permissions"];
        assert!(permissions["allow"].is_null(), "{permissions}");
        assert_eq!(permissions["deny"], json!(["read_file(.env)"]));
        let ask = permissions["ask"].as_array().unwrap();
        assert!(ask.contains(&json!("command(rm)")) && ask.contains(&json!("mcp(*)")));
        assert_eq!(ask.len(), 1 + ASK.len());
    }

    #[test]
    fn without_settings_or_with_a_mark_at_their_start_it_works_too() {
        for settings in [None, Some("{}"), Some("\u{feff}{\"permissions\":null}")] {
            let given = given(settings, DelegateAccess::Ask).unwrap();
            assert_eq!(given["permissions"]["deny"], json!([]), "{settings:?}");
        }
        let reads = given(None, DelegateAccess::ReadOnly).unwrap();
        assert_eq!(reads["permissions"]["deny"], json!(["write_file(*)"]));
    }

    #[test]
    fn settings_that_agy_would_leave_out_are_said_and_not_used() {
        for settings in [
            "{\"a\":1,}",
            "// mine\n{}",
            "[]",
            r#"{"permissions":["read"]}"#,
            r#"{"permissions":{"deny":"read_file(.env)"}}"#,
        ] {
            let error = given(Some(settings), DelegateAccess::Ask).unwrap_err();
            assert!(error.to_string().contains("settings.json cannot be used"));
        }
    }

    #[test]
    fn its_notes_are_only_those_of_this_conversation() {
        let home = tempfile::tempdir().unwrap();
        let folder = Folder::new(home.path(), DelegateAccess::Ask).unwrap();
        let brain = home.path().join(DATA).join("brain");
        let is_note = |file: &str| folder.is_note("one", brain.join(file).to_str().unwrap());
        // Before agy has made the folder, and after.
        assert!(is_note("one/plan.md"));
        std::fs::create_dir_all(brain.join("one")).unwrap();
        assert!(is_note("one/plan.md") && is_note("one/deeper/plan.md"));
        for other in [
            "two/plan.md",
            "one/../two/plan.md",
            "one/../../settings.json",
        ] {
            assert!(!is_note(other), "{other}");
        }
        assert!(!folder.is_note("", brain.join("one/plan.md").to_str().unwrap()));
        let help = home.path().join(DATA).join("builtin/skills/a.md");
        assert!(folder.is_handbook(help.to_str().unwrap()));
        assert!(!folder.is_handbook(brain.join("one/plan.md").to_str().unwrap()));
        if crate::workspace::symlink(home.path(), brain.join("one/link")).is_ok() {
            assert!(!is_note("one/link/.bashrc"));
        }
    }

    #[test]
    fn a_folder_without_its_varuna_goes_with_the_next_start() {
        let home = tempfile::tempdir().unwrap();
        let running = Folder::new(home.path(), DelegateAccess::Ask).unwrap();
        let data = home.path().join(DATA);
        let dead = data.join("varuna-dead");
        std::fs::create_dir_all(dead.join("cache")).unwrap();
        std::fs::write(dead.join("owner"), "").unwrap();
        clear_leftovers(home.path());
        assert!(!dead.exists());
        assert!(running.scrap.path().exists());
        assert_eq!(
            running.args()[1].to_str(),
            Some(running.name()).as_deref(),
            "agy looks for its settings there"
        );
    }
}
