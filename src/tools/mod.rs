//! Provider-neutral tools. A tool never decides its own permission; it declares what it touches.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::config::{PermissionConfig, ResearchConfig};
use crate::media::Media;
use crate::protocol::{LiveSink, ToolSpec};
use crate::workspace::Workspace;
use crate::{Error, Result};
use background::Commands;

pub mod ask;
pub mod background;
pub(crate) mod bash;
mod edit;
mod fetch;
mod format;
mod read;
mod search;
mod todo;
mod web_search;

#[cfg(all(test, unix))]
mod format_tests;

pub(crate) use edit::diff;
pub use format::Format;

/// Longest text a tool returns to the model. Longer output is cut in the middle with a note.
pub const MAX_OUTPUT_BYTES: usize = 30_000;

/// What one call would touch. The permission policy judges these, not the tool name alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Subject {
    /// Resolved, inside the workspace.
    Read(PathBuf),
    /// Every file below a folder, or those whose names fit one of these patterns.
    Search {
        folder: PathBuf,
        only: Vec<String>,
    },
    Write(PathBuf),
    Exec(String),
    Network(String),
    /// Varuna's own state: todo list, skill loading.
    Internal,
    /// An MCP or extension tool with unknown effects.
    External(String),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolOutput {
    pub content: String,
    pub diff: Option<String>,
    pub data: Value,
    /// For the model to look at. The engine stores them.
    pub media: Vec<Media>,
    /// The tool ran but reports failure (non-zero exit). Not the same as `Err`.
    pub is_error: bool,
}

impl ToolOutput {
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Todo {
    pub text: String,
    /// "pending", "in_progress" or "done".
    pub status: String,
    /// Required to mark an item done.
    #[serde(default)]
    pub evidence: Option<String>,
}

/// State shared by every tool in a session.
#[derive(Debug, Default)]
pub struct SharedState {
    /// SHA-256 of each file as the model last saw it. An edit to a changed file is refused.
    pub seen: HashMap<PathBuf, String>,
    /// The formatter of each file that was changed.
    pub(crate) formatters: HashMap<PathBuf, String>,
    pub todos: Vec<Todo>,
}

#[derive(Clone)]
pub struct ToolCtx {
    pub workspace: Workspace,
    pub state: Arc<Mutex<SharedState>>,
    pub live: LiveSink,
    pub format: Format,
    pub cancel: CancellationToken,
    pub call_id: String,
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;
    /// Validate arguments and name what the call touches. Runs before permission and before `run`.
    fn subjects(&self, args: &Value, workspace: &Workspace) -> Result<Vec<Subject>>;
    /// An error when `run` would refuse this as things are now. It runs before the user is asked, who
    /// would answer for nothing.
    fn check(&self, _args: &Value, _ctx: &ToolCtx) -> Result<()> {
        Ok(())
    }
    /// May be run alongside other read-only calls.
    fn read_only(&self) -> bool {
        false
    }
    async fn run(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput>;
}

#[derive(Clone, Default)]
pub struct Registry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
}

impl Registry {
    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        self.tools.insert(tool.spec().name, tool);
    }

    pub fn remove(&mut self, name: &str) {
        self.tools.remove(name);
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    /// Sorted by name, so the prompt prefix is stable.
    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools.values().map(|t| t.spec()).collect()
    }

    pub fn read_only(&self) -> Self {
        Self {
            tools: self
                .tools
                .iter()
                .filter(|(_, t)| t.read_only())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        }
    }
}

/// read, ls, glob, grep, edit, write, bash, todo, fetch, web_search. `glob` and `grep` leave out what
/// the `read` rules cover.
pub fn builtin(rules: &PermissionConfig, research: &ResearchConfig) -> Registry {
    let mut registry = Registry::default();
    let kept: Vec<String> = rules.deny.iter().chain(&rules.ask).cloned().collect();
    let tools: [Arc<dyn Tool>; 10] = [
        Arc::new(read::Read),
        Arc::new(search::Ls),
        Arc::new(search::Glob {
            rules: kept.clone(),
        }),
        Arc::new(search::Grep { rules: kept }),
        Arc::new(edit::Edit),
        Arc::new(edit::Write),
        Arc::new(bash::Bash::new(None)),
        Arc::new(todo::TodoTool),
        Arc::new(fetch::Fetch::default()),
        Arc::new(web_search::WebSearch::new(research)),
    ];
    for tool in tools {
        registry.register(tool);
    }
    registry
}

/// A `bash` that lets a command go on in the background, and `background` to look after those. For
/// whoever tells the model how they ended.
pub fn for_commands(commands: &Commands) -> [Arc<dyn Tool>; 2] {
    [
        Arc::new(bash::Bash::new(Some(commands.clone()))),
        Arc::new(background::Background(commands.clone())),
    ]
}

fn spec(name: &str, description: &str, properties: Value, required: &[&str]) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: description.into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        }),
    }
}

fn str_arg<'a>(args: &'a Value, name: &str) -> Result<&'a str> {
    args.get(name).and_then(Value::as_str).ok_or_else(|| {
        Error::tool(format!(
            "Missing string argument `{name}`. Pass it and retry."
        ))
    })
}

fn opt_str<'a>(args: &'a Value, name: &str) -> Result<Option<&'a str>> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => str_arg(args, name).map(Some),
    }
}

fn int_arg(args: &Value, name: &str, default: u64, min: u64, max: u64) -> Result<u64> {
    let value = match args.get(name) {
        None | Some(Value::Null) => return Ok(default),
        // Models often quote numbers and booleans.
        Some(v) => v
            .as_u64()
            .or_else(|| v.as_str().and_then(|text| text.trim().parse().ok())),
    };
    value.filter(|v| (min..=max).contains(v)).ok_or_else(|| {
        Error::tool(format!(
            "`{name}` must be a whole number from {min} to {max}."
        ))
    })
}

fn bool_arg(args: &Value, name: &str) -> Result<bool> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(false),
        Some(v) => v
            .as_bool()
            .or_else(|| v.as_str().and_then(|text| text.trim().parse().ok()))
            .ok_or_else(|| Error::tool(format!("`{name}` must be true or false."))),
    }
}

/// Keep the head and tail of long text, on char boundaries.
pub(crate) fn cut_middle(text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let half = max.saturating_sub(80) / 2;
    let mut head = half;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = text.len() - half;
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    format!(
        "{}\n[... {} bytes omitted ...]\n{}",
        &text[..head],
        tail - head,
        &text[tail..]
    )
}

const SAVED_FILES: usize = 20;
const SAVED_BYTES: usize = 4_000_000;

/// Writes one tool's full output, redacted, where the model can `read` and `grep` it.
fn save_output(text: &str, workspace: &Workspace, secrets: &[String]) -> Result<PathBuf> {
    use std::io::Write;

    let dir = workspace.state_dir().join("outputs");
    crate::state::ignored_folder(&dir)?;
    let text = cut_middle(crate::redaction::redact_text(text, secrets), SAVED_BYTES);
    // tempfile creates it with mode 0600. The name sorts by time.
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S-%6f-").to_string();
    let mut file = tempfile::Builder::new()
        .prefix(&stamp)
        .suffix(".txt")
        .tempfile_in(&dir)?;
    file.write_all(text.as_bytes())?;
    let (_, path) = file.keep().map_err(|e| Error::Io(e.error))?;
    let mut saved: Vec<PathBuf> = std::fs::read_dir(&dir)?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == "txt"))
        .collect();
    saved.sort();
    for old in saved.iter().rev().skip(SAVED_FILES) {
        let _ = std::fs::remove_file(old);
    }
    Ok(path)
}

/// Saves the text and says where. Empty when it could not be saved: the cut text must still arrive.
async fn saved_note(text: String, workspace: &Workspace) -> String {
    let workspace = workspace.clone();
    let saving = tokio::task::spawn_blocking(move || {
        // Tests must not reach the real keyring.
        let secrets = if cfg!(test) {
            Vec::new()
        } else {
            crate::auth::known_secrets()
        };
        let path = save_output(&text, &workspace, &secrets)?;
        Ok::<_, Error>(workspace.relative(&path).display().to_string())
    });
    match saving.await {
        Ok(Ok(path)) => {
            format!("\n[cut; the full output is in {path} ; use `grep` or `read` on it]")
        }
        _ => String::new(),
    }
}

/// `cut_middle`, but nothing is lost: longer text is saved to a file that the result names.
pub(crate) async fn bounded(text: String, max: usize, workspace: &Workspace) -> String {
    if text.len() <= max {
        return text;
    }
    let note = saved_note(text.clone(), workspace).await;
    cut_middle(text, max.saturating_sub(note.len())) + &note
}

pub(crate) fn hash(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A panicked tool must not poison the session for every later call.
fn lock(state: &Mutex<SharedState>) -> std::sync::MutexGuard<'_, SharedState> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
pub(crate) fn test_ctx(dir: &std::path::Path) -> ToolCtx {
    ToolCtx {
        workspace: Workspace::at(dir).unwrap(),
        state: Arc::default(),
        live: LiveSink::null(),
        format: Format::default(),
        cancel: CancellationToken::new(),
        call_id: "c1".into(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// The file a cut output points to.
    pub(super) fn saved(output: &str, workspace: &Workspace) -> String {
        let at = output.find(".varuna/outputs/").expect(output);
        let path = output[at..].split([' ', ';', ']']).next().unwrap();
        std::fs::read_to_string(workspace.root().join(path)).unwrap()
    }

    #[tokio::test]
    async fn long_output_is_saved_redacted_private_and_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        assert_eq!(bounded("short".into(), 100, &ws).await, "short");
        assert!(!ws.state_dir().exists());

        let long = format!("HEAD\n{}MIDDLE\n{0}TAIL", "é\n".repeat(2000));
        let shown = bounded(long.clone(), 1000, &ws).await;
        assert!(shown.len() <= 1000 && !shown.contains("MIDDLE"));
        assert!(shown.contains("HEAD") && shown.contains("TAIL"));
        assert_eq!(saved(&shown, &ws), long);

        let key = format!("sk-{}", "a1".repeat(12));
        let text = format!("{key} known-secret-value {}", "x".repeat(SAVED_BYTES));
        let path = save_output(&text, &ws, &["known-secret-value".into()]).unwrap();
        let kept = std::fs::read_to_string(&path).unwrap();
        assert!(kept.starts_with("[REDACTED] [REDACTED] x") && kept.len() <= SAVED_BYTES);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }

        let mut last = path;
        for i in 0..SAVED_FILES + 3 {
            last = save_output(&i.to_string(), &ws, &[]).unwrap();
        }
        let dir = last.parent().unwrap();
        let left: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().collect();
        let texts = left
            .iter()
            .filter(|e| e.path().extension().is_some_and(|e| e == "txt"));
        assert_eq!(texts.count(), SAVED_FILES);
        assert!(last.exists(), "the newest ones stay");
        assert_eq!(
            std::fs::read_to_string(dir.join(".gitignore")).unwrap(),
            "*\n"
        );
    }

    #[tokio::test]
    async fn output_that_cannot_be_saved_is_still_shown() {
        if !crate::workspace::can_link() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("mine.txt"), "keep").unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        std::fs::create_dir(ws.state_dir()).unwrap();
        // Old files are deleted from this directory, so it must be ours.
        crate::workspace::symlink(outside.path(), ws.state_dir().join("outputs")).unwrap();
        let shown = bounded("a".repeat(500), 200, &ws).await;
        assert!(shown.starts_with("aaa") && shown.contains("omitted") && shown.len() <= 200);
        assert!(!shown.contains("outputs/"));
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn saving_an_output_leaves_the_file_behind_a_link_alone() {
        let Some(theirs) = crate::state::tests::Theirs::new() else {
            return;
        };
        for target in ["notes.txt", "missing"] {
            let dir = tempfile::tempdir().unwrap();
            let ws = Workspace::at(dir.path()).unwrap();
            theirs.link(target, &ws.state_dir().join("outputs/.gitignore"));
            let shown = bounded("a".repeat(500), 200, &ws).await;
            assert!(shown.contains("outputs/"), "{shown}");
            theirs.assert_untouched(target);
        }
    }

    #[test]
    fn arguments_accept_what_models_really_send() {
        let args = json!({"n": "20", "s": " 7 ", "yes": "true", "no": "false", "null": null,
                          "big": "99", "word": "x", "neg": "-1"});
        assert_eq!(int_arg(&args, "n", 1, 1, 50).unwrap(), 20);
        assert_eq!(int_arg(&args, "s", 1, 1, 50).unwrap(), 7);
        assert_eq!(int_arg(&args, "null", 5, 1, 50).unwrap(), 5);
        assert!(bool_arg(&args, "yes").unwrap() && !bool_arg(&args, "no").unwrap());
        assert!(!bool_arg(&args, "null").unwrap());
        assert_eq!(opt_str(&args, "null").unwrap(), None);
        for bad in ["big", "word", "neg", "yes"] {
            assert!(int_arg(&args, bad, 1, 1, 50).is_err(), "{bad}");
        }
        assert!(bool_arg(&args, "word").is_err() && bool_arg(&args, "n").is_err());
        assert!(str_arg(&args, "null").is_err());
    }

    #[test]
    fn registry_holds_the_ten_tools_with_object_schemas() {
        let all = super::builtin(&PermissionConfig::default(), &ResearchConfig::default());
        let names: Vec<String> = all.specs().into_iter().map(|s| s.name).collect();
        assert_eq!(
            names,
            [
                "bash",
                "edit",
                "fetch",
                "glob",
                "grep",
                "ls",
                "read",
                "todo",
                "web_search",
                "write"
            ]
        );
        assert!(
            all.specs()
                .iter()
                .all(|s| s.input_schema["type"] == "object")
        );
        let safe: Vec<String> = all
            .read_only()
            .specs()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(safe, ["fetch", "glob", "grep", "ls", "read", "web_search"]);
    }
}
