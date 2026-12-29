//! Claude Code hook format. A hook may deny or add context; it can never grant.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use regex::Regex;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::config::Config;
use crate::process::{self, End};
use crate::protocol::{ToolCall, ToolResult};
use crate::workspace::Workspace;

use super::{clip, read_small};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_OUTPUT: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookVerdict {
    Abstain,
    Deny(String),
}

#[derive(Debug, Clone, Default)]
pub struct Hooks {
    entries: Vec<Entry>,
    root: PathBuf,
    state: Arc<Mutex<State>>,
}

#[derive(Debug, Clone)]
struct Entry {
    event: String,
    matcher: Option<Regex>,
    command: String,
    timeout: Duration,
}

#[derive(Debug, Default)]
struct State {
    warnings: Vec<String>,
    missing: HashSet<(String, String)>,
    /// PreToolUse context, delivered with that call's result.
    pending: HashMap<String, String>,
}

/// What one hook run said.
#[derive(Default)]
struct Reply {
    deny: Option<String>,
    context: Option<String>,
}

impl Hooks {
    /// `.claude/settings.json` hooks, only when the project is trusted.
    pub fn load(workspace: &Workspace, _config: &Config, trusted: bool) -> Self {
        let mut hooks = Self {
            root: workspace.root().to_path_buf(),
            ..Self::default()
        };
        if !trusted {
            return hooks;
        }
        let mut disabled = false;
        for file in [".claude/settings.json", ".claude/settings.local.json"] {
            let Some(text) = read_small(&hooks.root.join(file)) else {
                continue;
            };
            let Ok(settings) = serde_json::from_str::<Value>(&text) else {
                hooks.warn(format!(
                    "{file} is not valid JSON; its hooks are not loaded."
                ));
                continue;
            };
            disabled = settings["disableAllHooks"].as_bool().unwrap_or(disabled);
            for (event, groups) in settings["hooks"].as_object().into_iter().flatten() {
                for group in groups.as_array().into_iter().flatten() {
                    hooks.add(event, group);
                }
            }
        }
        if disabled {
            hooks.entries.clear();
        }
        hooks
    }

    fn add(&mut self, event: &str, group: &Value) {
        let matcher = match group["matcher"].as_str() {
            None | Some("") | Some("*") => None,
            Some(pattern) => match Regex::new(&format!("^(?:{pattern})$")) {
                Ok(regex) => Some(regex),
                Err(_) => {
                    self.warn(format!(
                        "Hook matcher '{pattern}' is not a valid regex; skipped."
                    ));
                    return;
                }
            },
        };
        for hook in group["hooks"].as_array().into_iter().flatten() {
            let Some(command) = hook["command"].as_str() else {
                continue;
            };
            self.entries.push(Entry {
                event: event.to_string(),
                matcher: matcher.clone(),
                command: command.to_string(),
                timeout: hook["timeout"]
                    .as_u64()
                    .map_or(DEFAULT_TIMEOUT, Duration::from_secs),
            });
        }
    }

    /// Notices collected since the last call. Hooks never fail a turn; show these instead.
    pub fn take_warnings(&self) -> Vec<String> {
        std::mem::take(&mut self.state().warnings)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn warn(&self, message: String) {
        self.state().warnings.push(message);
    }

    /// A broken or missing hook command abstains with a notice; exit code 2 or a deny decision denies.
    pub async fn pre_tool(&self, session_id: &str, call: &ToolCall) -> HookVerdict {
        let (names, input) = self.claude_view(call);
        let extra = json!({"tool_name": names[0], "tool_input": input});
        let mut context = Vec::new();
        for entry in self.matching("PreToolUse", &names) {
            let reply = self.run(entry, session_id, &extra).await;
            if let Some(reason) = reply.deny {
                return HookVerdict::Deny(reason);
            }
            context.extend(reply.context);
        }
        if !context.is_empty() {
            self.state()
                .pending
                .insert(call.id.clone(), context.join("\n"));
        }
        HookVerdict::Abstain
    }

    /// Text to append for the model, if any.
    pub async fn post_tool(
        &self,
        session_id: &str,
        call: &ToolCall,
        result: &ToolResult,
    ) -> Option<String> {
        let mut said: Vec<String> = self.state().pending.remove(&call.id).into_iter().collect();
        let (names, input) = self.claude_view(call);
        let extra = json!({"tool_name": names[0], "tool_input": input, "tool_response": result});
        for entry in self.matching("PostToolUse", &names) {
            let reply = self.run(entry, session_id, &extra).await;
            said.extend(reply.deny);
            said.extend(reply.context);
        }
        (!said.is_empty()).then(|| said.join("\n"))
    }

    pub async fn session_start(&self, session_id: &str) -> Option<String> {
        let mut said = Vec::new();
        for entry in self.matching("SessionStart", &["startup".to_string()]) {
            said.extend(
                self.run(entry, session_id, &json!({"source": "startup"}))
                    .await
                    .context,
            );
        }
        (!said.is_empty()).then(|| said.join("\n"))
    }

    fn matching<'a>(
        &'a self,
        event: &'a str,
        names: &'a [String],
    ) -> impl Iterator<Item = &'a Entry> {
        self.entries.iter().filter(move |e| {
            e.event == event
                && e.matcher
                    .as_ref()
                    .is_none_or(|m| names.iter().any(|n| m.is_match(n)))
        })
    }

    /// The names a matcher may use (Claude's first) and the arguments as Claude hooks expect them.
    fn claude_view(&self, call: &ToolCall) -> (Vec<String>, Value) {
        let mut input = call.arguments.clone();
        let claude = match call.name.as_str() {
            "bash" => Some("Bash"),
            "edit" => Some("Edit"),
            "write" => Some("Write"),
            "read" => Some("Read"),
            "glob" => Some("Glob"),
            "grep" => Some("Grep"),
            "fetch" => Some("WebFetch"),
            "web_search" => Some("WebSearch"),
            _ => None,
        };
        let mut names = Vec::new();
        if call.name == "mcp_call"
            && let (Some(server), Some(tool)) = (input["server"].as_str(), input["tool"].as_str())
        {
            names.push(format!("mcp__{server}__{tool}"));
            input = input.get("arguments").cloned().unwrap_or_else(|| json!({}));
        }
        // Claude hooks read `file_path`; a guard that finds nothing there silently passes.
        if matches!(claude, Some("Edit" | "Write" | "Read"))
            && input.get("file_path").is_none()
            && let Some(path) = input["path"].as_str()
        {
            // In one way of writing: Windows takes both kinds of slash.
            let path: PathBuf = self.root.join(path).components().collect();
            input["file_path"] = json!(path);
        }
        for (ours, its) in [("old", "old_string"), ("new", "new_string")] {
            if claude == Some("Edit") && input.get(its).is_none() && input.get(ours).is_some() {
                input[its] = input[ours].clone();
            }
        }
        names.extend(claude.map(str::to_string));
        names.push(call.name.clone());
        (names, input)
    }

    async fn run(&self, entry: &Entry, session_id: &str, extra: &Value) -> Reply {
        let mut input = json!({
            "session_id": session_id,
            "cwd": self.root,
            "hook_event_name": entry.event,
        });
        if let (Some(input), Some(extra)) = (input.as_object_mut(), extra.as_object()) {
            input.extend(extra.clone());
        }
        // Only the program name: the rest of a command line may carry a token.
        let program = entry.command.split_whitespace().next().unwrap_or("?");

        let done = async {
            let mut command = process::shell("/bin/sh", &entry.command)?;
            command
                .current_dir(&self.root)
                .env("CLAUDE_PROJECT_DIR", &self.root);
            let input = Some(input.to_string().into_bytes());
            process::capture(
                command,
                input,
                entry.timeout,
                MAX_OUTPUT,
                &CancellationToken::new(),
            )
            .await
        };
        let done = match done.await {
            Ok(done) => done,
            Err(e) => {
                self.warn(format!("Hook {program} could not start: {e}"));
                return Reply::default();
            }
        };
        if done.end != End::Exited {
            self.warn(format!(
                "Hook {program} timed out after {}s and was killed.",
                entry.timeout.as_secs()
            ));
            return Reply::default();
        }
        let out = String::from_utf8_lossy(&done.stdout);
        let err = clip(done.stderr.trim(), 4000);
        match done.status.code() {
            Some(0) => self.parse(entry, program, out.trim()),
            Some(2) => Reply {
                deny: Some(if err.is_empty() {
                    format!("Blocked by hook {program}")
                } else {
                    err
                }),
                context: None,
            },
            Some(127) => {
                let mut state = self.state();
                if state
                    .missing
                    .insert((session_id.to_string(), entry.command.clone()))
                {
                    state.warnings.push(format!(
                        "Hook program not found: {program}. It did not run; fix or remove it in .claude/settings.json."
                    ));
                }
                Reply::default()
            }
            code => {
                let line = err.lines().next().unwrap_or_default();
                let how = code.map_or("a signal".to_string(), |c| format!("exit {c}"));
                self.warn(format!(
                    "Hook {program} ended with {how} and was ignored. {line}"
                ));
                Reply::default()
            }
        }
    }

    fn parse(&self, entry: &Entry, program: &str, out: &str) -> Reply {
        let Ok(json) = serde_json::from_str::<Value>(out) else {
            // Plain stdout is context only at session start.
            let context =
                (entry.event == "SessionStart" && !out.is_empty()).then(|| clip(out, 16_000));
            return Reply {
                deny: None,
                context,
            };
        };
        let specific = &json["hookSpecificOutput"];
        let permission = specific["permissionDecision"].as_str();
        let reason = [&specific["permissionDecisionReason"], &json["reason"]]
            .iter()
            .find_map(|v| v.as_str())
            .map(|r| clip(r, 4000));
        // "ask" cannot be relayed from here, so it fails closed. "allow" grants nothing.
        let denied = matches!(permission, Some("deny" | "ask")) || json["decision"] == "block";
        if permission == Some("ask") {
            self.warn(format!(
                "Hook {program} asked for confirmation; the call was denied instead."
            ));
        }
        Reply {
            deny: denied.then(|| reason.unwrap_or_else(|| format!("Blocked by hook {program}"))),
            context: specific["additionalContext"]
                .as_str()
                .or_else(|| json["additionalContext"].as_str())
                .map(|c| clip(c, 16_000)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Outcome;

    fn hooks(settings: Value, trusted: bool) -> (tempfile::TempDir, Hooks) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".claude")).unwrap();
        std::fs::write(
            dir.path().join(".claude/settings.json"),
            settings.to_string(),
        )
        .unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        let hooks = Hooks::load(&ws, &Config::default(), trusted);
        (dir, hooks)
    }

    fn pre(matcher: &str, command: &str) -> Value {
        json!({"hooks": {"PreToolUse": [{"matcher": matcher, "hooks": [{"type": "command", "command": command}]}]}})
    }

    fn call(name: &str, arguments: Value) -> ToolCall {
        ToolCall {
            id: "c1".into(),
            name: name.into(),
            arguments,
        }
    }

    async fn verdict(command: &str) -> (HookVerdict, Vec<String>) {
        let (_dir, hooks) = hooks(pre("Bash", command), true);
        let verdict = hooks
            .pre_tool("s", &call("bash", json!({"command": "ls"})))
            .await;
        (verdict, hooks.take_warnings())
    }

    #[tokio::test]
    async fn exit_codes_and_decisions() {
        assert_eq!(
            verdict("echo no way >&2; exit 2").await.0,
            HookVerdict::Deny("no way".into())
        );
        let deny = r#"echo '{"hookSpecificOutput":{"permissionDecision":"deny","permissionDecisionReason":"r"}}'"#;
        assert_eq!(verdict(deny).await.0, HookVerdict::Deny("r".into()));
        let block = r#"echo '{"decision":"block","reason":"b"}'"#;
        assert_eq!(verdict(block).await.0, HookVerdict::Deny("b".into()));
        for quiet in [
            "true",
            "echo hello",
            r#"echo '{"hookSpecificOutput":{"permissionDecision":"allow"}}'"#,
        ] {
            assert_eq!(
                verdict(quiet).await,
                (HookVerdict::Abstain, vec![]),
                "{quiet}"
            );
        }
        let (broken, warnings) = verdict("exit 1").await;
        assert_eq!((broken, warnings.len()), (HookVerdict::Abstain, 1));
    }

    #[tokio::test]
    async fn missing_program_is_reported_once_per_session() {
        let (_dir, hooks) = hooks(pre("", "/no/such/graphify.EXE --token abc"), true);
        let call = call("bash", json!({}));
        for _ in 0..3 {
            assert_eq!(hooks.pre_tool("s", &call).await, HookVerdict::Abstain);
        }
        let warnings = hooks.take_warnings();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("graphify.EXE") && !warnings[0].contains("abc"));
        hooks.pre_tool("other", &call).await;
        assert_eq!(hooks.take_warnings().len(), 1);
    }

    #[tokio::test]
    async fn stdin_matcher_env_and_context() {
        let script = r#"input=$(cat); [ -d "$CLAUDE_PROJECT_DIR/.claude" ] || exit 3; dir=$(printf %s "$CLAUDE_PROJECT_DIR" | sed 's/\\/&&/g'); case "$input" in *'"tool_name":"Edit"'*'"file_path":"'"$dir"[/\\]*'a.rs"'*) echo '{"hookSpecificOutput":{"additionalContext":"seen"}}';; *) exit 2;; esac"#;
        let (_dir, hooks) = hooks(pre("Edit|Write", script), true);
        let edit = call("edit", json!({"path": "a.rs"}));
        assert_eq!(hooks.pre_tool("s", &edit).await, HookVerdict::Abstain);
        let result = ToolResult {
            call_id: "c1".into(),
            outcome: Outcome::Success,
            content: "ok".into(),
            diff: None,
            data: Value::Null,
            attachments: Vec::new(),
        };
        assert_eq!(
            hooks.post_tool("s", &edit, &result).await.as_deref(),
            Some("seen")
        );
        assert_eq!(
            hooks.pre_tool("s", &call("bash", json!({}))).await,
            HookVerdict::Abstain
        );
        assert!(hooks.take_warnings().is_empty());
    }

    #[tokio::test]
    async fn mcp_calls_match_their_claude_name() {
        let (_dir, hooks) = hooks(pre("mcp__gh__.*", "exit 2"), true);
        let mcp = call("mcp_call", json!({"server": "gh", "tool": "merge"}));
        assert!(matches!(
            hooks.pre_tool("s", &mcp).await,
            HookVerdict::Deny(_)
        ));
    }

    #[tokio::test]
    async fn untrusted_loads_nothing_and_session_start_returns_stdout() {
        let settings = json!({"hooks": {"SessionStart": [{"hooks": [{"command": "echo hi"}]}]}});
        let (_a, untrusted) = hooks(settings.clone(), false);
        assert_eq!(untrusted.session_start("s").await, None);
        let (_b, trusted) = hooks(settings, true);
        assert_eq!(trusted.session_start("s").await.as_deref(), Some("hi"));
    }

    #[tokio::test]
    async fn timeout_kills_the_whole_group() {
        let (dir, mut hooks) = hooks(pre("", "sleep 30 & echo $! > pid; wait"), true);
        // Long enough for the shell to write the pid, also on a busy Windows, and far from the 30 seconds.
        hooks.entries[0].timeout = Duration::from_secs(3);
        let started = std::time::Instant::now();
        assert_eq!(
            hooks.pre_tool("s", &call("bash", json!({}))).await,
            HookVerdict::Abstain
        );
        assert!(started.elapsed() < Duration::from_secs(20));
        assert!(hooks.take_warnings()[0].contains("timed out"));
        let pid = std::fs::read_to_string(dir.path().join("pid")).unwrap();
        crate::extend::eventually(|| crate::extend::process_gone(&pid)).await;
    }

    #[test]
    fn a_settings_file_with_a_bom_still_has_its_hooks() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".claude")).unwrap();
        let text = r#"{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "true"}]}]}}"#;
        let file = dir.path().join(".claude/settings.json");
        std::fs::write(file, format!("\u{feff}{text}")).unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        let hooks = Hooks::load(&ws, &Config::default(), true);
        assert_eq!(hooks.entries.len(), 1);
        assert_eq!(hooks.take_warnings(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_guard_written_for_claude_sees_our_calls_as_claudes() {
        let edit = json!({"path": "a", "old": "x", "new": "SECRET"});
        for (matcher, said, name, arguments) in [
            ("Edit", r#""new_string":"SECRET""#, "edit", edit.clone()),
            ("Edit", r#""old_string":"x""#, "edit", edit),
            (
                "Write",
                r#""content":"SECRET""#,
                "write",
                json!({"path": "a", "content": "SECRET"}),
            ),
            (
                "WebFetch",
                r#""tool_name":"WebFetch""#,
                "fetch",
                json!({"url": "http://x"}),
            ),
            (
                "WebSearch",
                r#""query":"SECRET""#,
                "web_search",
                json!({"query": "SECRET"}),
            ),
        ] {
            let guard = format!(r#"case "$(cat)" in *'{said}'*) exit 2;; esac"#);
            let (_dir, hooks) = hooks(pre(matcher, &guard), true);
            let verdict = hooks.pre_tool("s", &call(name, arguments)).await;
            assert!(matches!(verdict, HookVerdict::Deny(_)), "{matcher}: {said}");
        }
    }

    #[tokio::test]
    async fn a_no_counts_although_a_helper_of_the_hook_lives_on() {
        let helper = crate::extend::SLEEP_IN_OWN_SESSION;
        let command = format!("{helper} & sleep 0.5; echo no >&2; exit 2");
        assert_eq!(verdict(&command).await.0, HookVerdict::Deny("no".into()));
    }
}
