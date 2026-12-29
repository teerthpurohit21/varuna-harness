//! How claude asks whether a tool may run: its program calls a tool that we offer. This translates its
//! question into ours and the answer back, and decides nothing.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::Result;
use crate::permissions::{Consent, NO_RULE, Request};
use crate::protocol::{Running, ToolCall, ToolSpec};
use crate::tools::{Subject, Tool, ToolCtx, ToolOutput};
use crate::workspace::{Workspace, elsewhere, on_windows};

/// The agent's program calls it; its model never sees it.
const NAME: &str = "approve";
/// The same as claude knows it.
pub(super) const OFFERED_AS: &str = "mcp__varuna__approve";

pub struct Approve {
    pub consent: Consent,
    pub running: Arc<AtomicUsize>,
}

/// Fields that do no more than the rest of the call: how long it may take, or which part is read.
const HARMLESS: &[&str] = &["timeout", "run_in_background", "offset", "limit", "pages"];

/// What a question about the call would not show, because our own tool has no such field.
fn unshown(input: &Value, shown: &[&str]) -> String {
    let fields = input.as_object().into_iter().flatten();
    let says_nothing = |key: &str, value: &Value| {
        key == "description" || key == "dangerouslyDisableSandbox" && *value == json!(false)
    };
    fields
        .filter(|(key, value)| !says_nothing(key, value) && !shown.contains(&key.as_str()))
        .map(|(key, value)| format!(", with {key}: {value}"))
        .collect()
}

fn searched(place: PathBuf, only: Vec<String>, workspace: &Workspace) -> Subject {
    match elsewhere(&place, workspace.root()).is_none() && place.is_file() {
        true => Subject::Read(place),
        false => Subject::Search {
            folder: place,
            only,
        },
    }
}

/// Windows takes `a\*` for `a/*`. Elsewhere a backslash is no way into a folder.
fn one_way(pattern: &str) -> String {
    match on_windows() {
        true => pattern.replace('\\', "/"),
        false => pattern.to_owned(),
    }
}

/// The folder that a pattern begins with, which may be anywhere, and the rest of the pattern.
fn fixed_part(pattern: &str) -> (&str, &str) {
    let Some(open) = pattern.find(['*', '?', '[', '{', '\\']) else {
        return (pattern, "");
    };
    let end = pattern[..open].rfind('/').map_or(0, |at| at + 1);
    pattern.split_at(end)
}

/// `*.ts,*.tsx` and `*.ts *.tsx` are two patterns, `*.{ts,tsx}` is one.
fn separate(patterns: &str) -> Vec<String> {
    let mut depth = 0_usize;
    let parts = patterns.split(|c: char| {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        depth == 0 && (c == ',' || c.is_whitespace())
    });
    let parts = parts.filter(|part| !part.is_empty());
    parts.map(String::from).collect()
}

/// The agent's call as the one of ours that does the same, what it would touch, and what else to show.
fn ours(
    name: &str,
    input: &Value,
    workspace: &Workspace,
) -> Result<(ToolCall, Vec<Subject>, String)> {
    // The fields that the question shows. `None` when it shows all of them.
    let mut shown: Option<&[&str]> = None;
    let text = |key: &str| input[key].as_str().unwrap_or_default();
    let (name, arguments, mut subjects) = match name {
        "Edit" | "Write" => {
            let file = workspace.resolve(text("file_path"))?;
            let path = workspace.relative(&file).display().to_string();
            let (name, arguments) = match name {
                "Edit" => (
                    "edit",
                    json!({
                        "path": path,
                        "old": input["old_string"],
                        "new": input["new_string"],
                        "replace_all": input["replace_all"],
                    }),
                ),
                _ => ("write", json!({"path": path, "content": input["content"]})),
            };
            shown = Some(match name {
                "edit" => &["file_path", "old_string", "new_string", "replace_all"],
                _ => &["file_path", "content"],
            });
            (name, arguments, vec![Subject::Write(file)])
        }
        // Shown whole, as it came: we have no tool like it.
        "NotebookEdit" => {
            let file = workspace.resolve(text("notebook_path"))?;
            (name, input.clone(), vec![Subject::Write(file)])
        }
        "Bash" => {
            shown = Some(&["command"]);
            let command = Subject::Exec(text("command").into());
            ("bash", input.clone(), vec![command])
        }
        "WebFetch" => (
            "fetch",
            input.clone(),
            vec![Subject::Network(text("url").into())],
        ),
        // Files here it reads without asking, so this is mostly somewhere else.
        "Read" => {
            let file = workspace.place(text("file_path"));
            shown = Some(&["file_path"]);
            let path = workspace.relative(&file).display().to_string();
            ("read", json!({"path": path}), vec![Subject::Read(file)])
        }
        "Glob" => {
            let pattern = one_way(text("pattern"));
            let (folder, rest) = fixed_part(&pattern);
            let start = workspace.place(Path::new(text("path")).join(folder));
            let subject = match rest {
                "" => Subject::Read(start),
                rest => searched(start, vec![rest.into()], workspace),
            };
            ("glob", input.clone(), vec![subject])
        }
        "Grep" => {
            let start = workspace.place(text("path"));
            let subject = searched(start, separate(&one_way(text("glob"))), workspace);
            ("grep", input.clone(), vec![subject])
        }
        _ => (name, input.clone(), vec![Subject::External(name.into())]),
    };
    let more = shown.map_or(String::new(), |shown| unshown(input, shown));
    let matters = |shown| !unshown(input, &[shown, HARMLESS].concat()).is_empty();
    // A rule for a command, or an earlier yes to it, says nothing of such a field.
    if shown.is_some_and(matters) {
        subjects.push(Subject::External(NO_RULE.into()));
    }
    let call = ToolCall {
        id: String::new(),
        name: name.into(),
        arguments,
    };
    Ok((call, subjects, more))
}

#[async_trait]
impl Tool for Approve {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: NAME.into(),
            description: "Asks the user whether a tool may run.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tool_name": {"type": "string"},
                    "input": {"type": "object"},
                    "tool_use_id": {"type": "string"}
                },
                "required": ["tool_name", "input"]
            }),
        }
    }

    fn subjects(&self, _: &Value, _: &Workspace) -> Result<Vec<Subject>> {
        Ok(vec![Subject::Internal])
    }

    fn read_only(&self) -> bool {
        true
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput> {
        // The agent is silent while the user thinks, but not stuck.
        let _running = Running::new(&self.running);
        let name = args["tool_name"].as_str().unwrap_or_default();
        let answer = match ours(name, &args["input"], &self.consent.workspace) {
            Ok((mut call, subjects, more)) => {
                call.id = args["tool_use_id"].as_str().unwrap_or(NAME).into();
                let request = Request {
                    call: &call,
                    subjects: &subjects,
                    more: &more,
                    says: "",
                };
                tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => Err("Cancelled while waiting for approval.".into()),
                    answer = self.consent.decide(&request) => answer,
                }
            }
            Err(error) => Err(error.to_string()),
        };
        let answer = match answer {
            Ok(()) => json!({"behavior": "allow", "updatedInput": args["input"]}),
            Err(why) => json!({"behavior": "deny", "message": why}),
        };
        Ok(ToolOutput {
            content: answer.to_string(),
            ..ToolOutput::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Mode, PermissionConfig};
    use crate::permissions::{Decision, Policy};
    use crate::workspace::slashed;

    #[test]
    fn rules_reach_the_tools_of_another_agent() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        let rules = PermissionConfig {
            deny: vec!["edit(gen/**)".into()],
            ..Default::default()
        };
        let policy = Policy::new(Mode::Ask, rules, false);
        let input = json!({"notebook_path": "gen/a.ipynb", "new_source": "x"});
        let (call, subjects, _) = ours("NotebookEdit", &input, &ws).unwrap();
        let decision = policy.decide(&call.name, &subjects, &ws);
        assert!(matches!(decision, Decision::Deny(_)), "{decision:?}");

        // "Always" for one file outside the project is not every file there.
        let read = |file: &str| ours("Read", &json!({"file_path": file}), &ws).unwrap();
        let (call, subjects, _) = read("/srv/notes (old).txt");
        let rule = policy.suggest_rule(&call.name, &subjects, &ws);
        policy.allow_for_session(rule);
        assert_eq!(policy.decide("read", &subjects, &ws), Decision::Allow);
        let (_, other, _) = read("/srv/diary.txt");
        let decision = policy.decide("read", &other, &ws);
        assert!(matches!(decision, Decision::Ask(_)), "{decision:?}");
    }

    #[cfg(unix)]
    #[test]
    fn nobody_looks_whether_a_search_on_another_computer_is_of_one_file() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        std::fs::write(ws.root().join("a.txt"), "").unwrap();
        let there = format!("/{}/a.txt", ws.root().display());
        let input = json!({"pattern": "x", "path": there});
        let subjects = || ours("Grep", &input, &ws).unwrap().1;
        assert!(matches!(subjects()[..], [Subject::Read(_)]));
        crate::workspace::AS_ON_WINDOWS.set(true);
        assert!(matches!(subjects()[..], [Subject::Search { .. }]));
    }

    #[test]
    fn a_pattern_with_backslashes_is_the_same_search_on_windows() {
        crate::workspace::AS_ON_WINDOWS.set(true);
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        let subject = |tool: &str, input: Value| {
            let subjects = ours(tool, &input, &ws).unwrap().1;
            let [Subject::Search { folder, only }] = &subjects[..] else {
                panic!("{subjects:?}");
            };
            (folder.clone(), only.clone())
        };
        let root = slashed(ws.root()).replace('/', r"\");
        for pattern in [r"private\*.txt".into(), format!(r"{root}\private\*.txt")] {
            let found = subject("Glob", json!({"pattern": pattern}));
            let expected = (ws.root().join("private"), vec!["*.txt".into()]);
            assert_eq!(found, expected, "{pattern}");
        }
        let (_, only) = subject("Grep", json!({"pattern": "x", "glob": r"private\**"}));
        assert_eq!(only, ["private/**"]);
    }

    #[test]
    fn a_search_of_another_agent_is_every_file_that_it_could_read() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        for file in ["private/x.txt", "src/a.rs"] {
            let file = ws.root().join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "").unwrap();
        }
        let deny = |rule: &str| PermissionConfig {
            deny: vec![rule.into()],
            ..Default::default()
        };
        let decide = |rule: &str, tool: &str, input: Value| {
            let (call, subjects, _) = ours(tool, &input, &ws).unwrap();
            let policy = Policy::new(Mode::Ask, deny(rule), false);
            policy.decide(&call.name, &subjects, &ws)
        };
        let root = ws.root().display();
        let rule = "read(private/**)";
        for (tool, input) in [
            ("Grep", json!({"pattern": "x"})),
            ("Grep", json!({"pattern": "x", "path": ws.root()})),
            ("Grep", json!({"pattern": "x", "glob": "*.rs,*.txt"})),
            ("Grep", json!({"pattern": "x", "glob": "*.rs private/**"})),
            ("Grep", json!({"pattern": "x", "path": "private/x.txt"})),
            ("Glob", json!({"pattern": "**/*"})),
            ("Glob", json!({"pattern": "private/*.txt"})),
            ("Glob", json!({"pattern": "src/../private/*"})),
            ("Glob", json!({"pattern": format!("{root}/pri*/*")})),
            ("Glob", json!({"pattern": "*", "path": "private"})),
        ] {
            let decision = decide(rule, tool, input.clone());
            assert!(matches!(decision, Decision::Deny(_)), "{tool} {input}");
        }
        for (tool, input) in [
            ("Grep", json!({"pattern": "x", "glob": "*.{rs,toml}"})),
            ("Grep", json!({"pattern": "x", "path": "src"})),
            ("Glob", json!({"pattern": "src/**/*.rs"})),
        ] {
            assert_eq!(
                decide(rule, tool, input.clone()),
                Decision::Allow,
                "{input}"
            );
        }
        let decision = decide("grep(private/**)", "Grep", json!({"pattern": "x"}));
        assert!(matches!(decision, Decision::Deny(_)), "{decision:?}");
        let decision = decide(rule, "Glob", json!({"pattern": "/srv/**"}));
        assert!(matches!(decision, Decision::Ask(_)), "{decision:?}");
    }
}
