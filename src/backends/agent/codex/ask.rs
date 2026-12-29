//! Codex's questions in our words, and our answers in its words. The rules and the user decide, in
//! `permissions::consent`; this only translates. A question that cannot be shown whole is a no.

use std::path::PathBuf;

use serde_json::{Map, Value, json};

use super::news::{Change, Kind, card};
use crate::Result;
use crate::backends::agent::parse::text;
use crate::permissions::{Consent, NO_RULE, Request, script_of};
use crate::protocol::ToolCall;
use crate::tools::Subject;
use crate::workspace::Workspace;

/// The name under which it asks for more than its sandbox allows.
const MORE_RIGHTS: &str = "codex_permissions";

/// What codex waits for.
pub(super) enum Question {
    /// It wants to do something.
    May(Box<Act>),
    /// It, or a tool of the user's, wants to know something.
    Know(Vec<Field>, Form),
    /// Nothing that can be put before the user. With what they should hear about it.
    Unclear(Option<String>),
}

/// Something codex wants to do, as a call of ours.
pub(super) struct Act {
    pub call: ToolCall,
    pub subjects: Vec<Subject>,
    /// What the call does not show.
    pub more: String,
    /// What codex hears when it may.
    yes: Value,
}

/// One question with the answers that it takes. With none, any text.
pub(super) struct Field {
    name: String,
    pub text: String,
    pub options: Vec<String>,
    kind: String,
}

/// How the answers go back.
#[derive(Clone, Copy)]
pub(super) enum Form {
    Codex,
    Mcp,
}

/// What was decided.
pub(super) enum Reply {
    Yes {
        /// What codex gets back.
        answer: Value,
        /// Where it may write from now on.
        opened: Vec<PathBuf>,
    },
    No {
        /// What it wanted, in short. `None` when it only wanted to know something.
        what: Option<String>,
        why: String,
    },
}

const COMMAND: &str = "item/commandExecution/requestApproval";
const FILES: &str = "item/fileChange/requestApproval";
const PERMISSIONS: &str = "item/permissions/requestApproval";
const MCP: &str = "mcpServer/elicitation/request";
const USER_INPUT: &str = "item/tool/requestUserInput";

/// The answer that lets nothing happen. The turn goes on after it. `None` for a request that we do not
/// know, which gets an error in place of an answer.
pub(super) fn no(method: &str) -> Option<Value> {
    Some(match method {
        COMMAND | FILES => json!({"decision": "decline"}),
        PERMISSIONS => json!({"permissions": {}, "scope": "turn"}),
        MCP => json!({"action": "decline", "content": null, "_meta": null}),
        USER_INPUT => json!({"answers": {}}),
        _ => return None,
    })
}

/// `changes` are the files of the change that a question is about, as they were announced before it.
pub(super) fn read(
    method: &str,
    params: &Value,
    changes: Option<&[Change]>,
    workspace: &Workspace,
) -> Result<Question> {
    Ok(match method {
        COMMAND => command(params, workspace),
        FILES => match changes {
            Some(changes) if !changes.is_empty() => files(params, changes, workspace)?,
            _ => Question::Unclear(Some(
                "wanted to change files without saying which, so it was refused".into(),
            )),
        },
        PERMISSIONS => permissions(params, workspace),
        MCP => mcp(params),
        USER_INPUT => user_input(params),
        _ => Question::Unclear(Some(format!(
            "asked for something this Varuna does not know ({method}), so it was refused"
        ))),
    })
}

impl Question {
    /// Dropping this takes the question back.
    pub(super) async fn put(self, consent: &Consent) -> Reply {
        let unanswered = || Reply::No {
            what: None,
            why: String::new(),
        };
        match self {
            Self::Unclear(_) => unanswered(),
            Self::May(act) => {
                let request = Request {
                    call: &act.call,
                    subjects: &act.subjects,
                    more: &act.more,
                };
                match consent.decide(&request).await {
                    Ok(()) => Reply::Yes {
                        opened: act.opens(),
                        answer: act.yes,
                    },
                    Err(why) => Reply::No {
                        what: Some(act.in_short()),
                        why,
                    },
                }
            }
            Self::Know(fields, form) => {
                let mut answers = Map::new();
                for field in fields {
                    let said = consent.question(&field.text, &field.options).await;
                    let Some(value) = said.and_then(|said| field.value(&said, form)) else {
                        return unanswered();
                    };
                    answers.insert(field.name, value);
                }
                let answer = match form {
                    Form::Codex => json!({"answers": answers}),
                    Form::Mcp => json!({"action": "accept", "content": answers, "_meta": null}),
                };
                Reply::Yes {
                    answer,
                    opened: Vec::new(),
                }
            }
        }
    }
}

impl Act {
    /// What is unknown here is in the question, and no rule and no earlier yes says anything about it.
    fn add_unknown(&mut self, fields: &str) {
        if !fields.is_empty() {
            self.more += fields;
            self.subjects.push(Subject::External(NO_RULE.into()));
        }
    }

    fn opens(&self) -> Vec<PathBuf> {
        let written = self.subjects.iter().filter_map(|subject| match subject {
            Subject::Write(path) => Some(path.clone()),
            _ => None,
        });
        written.collect()
    }

    fn in_short(&self) -> String {
        let mut told = ["command", "path", "url"]
            .map(|key| text(&self.call.arguments, key))
            .into_iter();
        let what = told.find(|what| !what.is_empty());
        what.unwrap_or(&self.call.name).to_owned()
    }
}

impl Field {
    /// The answer as the one who asked takes it. `None` when it does not fit.
    fn value(&self, said: &str, form: Form) -> Option<Value> {
        let said = said.trim();
        if let Form::Codex = form {
            return Some(json!({"answers": [said]}));
        }
        match self.kind.as_str() {
            "boolean" => match said {
                "yes" => Some(json!(true)),
                "no" => Some(json!(false)),
                _ => None,
            },
            "integer" => said.parse::<i64>().ok().map(Value::from),
            "number" => said.parse::<f64>().ok().map(Value::from),
            _ if self.options.is_empty() => Some(json!(said)),
            _ => self
                .options
                .iter()
                .any(|one| one == said)
                .then(|| json!(said)),
        }
    }
}

fn act(id: &str, name: &str, arguments: Value, subjects: Vec<Subject>, yes: Value) -> Act {
    let call = ToolCall {
        id: id.into(),
        name: name.into(),
        arguments,
    };
    Act {
        call,
        subjects,
        more: String::new(),
        yes,
    }
}

/// Fields that a question does not show otherwise. A newer codex may add one that matters.
fn unshown(params: &Value, known: &[&str]) -> String {
    let fields = params.as_object().into_iter().flatten();
    let says_nothing =
        |key: &str, value: &Value| value.is_null() || key == "environmentId" && value == "local";
    fields
        .filter(|(key, value)| !says_nothing(key, value) && !known.contains(&key.as_str()))
        .map(|(key, value)| format!(", with {key}: {value}"))
        .collect()
}

/// Codex's model gives a reason, which is its word and no fact.
fn reason(params: &Value) -> String {
    match text(params, "reason") {
        "" => String::new(),
        why => format!(". It says: {why}"),
    }
}

fn command(params: &Value, workspace: &Workspace) -> Question {
    let line = text(params, "command");
    let id = text(params, "itemId");
    let accept = json!({"decision": "accept"});
    let mut act = if let Some(host) = params["networkApprovalContext"]["host"].as_str() {
        let url = format!(
            "{}://{host}",
            text(&params["networkApprovalContext"], "protocol")
        );
        let subjects = vec![Subject::Network(url.clone())];
        let arguments = json!({"url": url, "command": line});
        act(id, "fetch", arguments, subjects, accept)
    } else if line.is_empty() {
        return Question::Unclear(Some(
            "wanted to run a command without saying which, so it was refused".into(),
        ));
    } else if !["", "command"].contains(&text(params, "kind")) {
        // Text for a program that runs already. What that does with it, nobody can tell from the text, and
        // a shell among them would do anything.
        let name = "codex_input";
        let subjects = [name, NO_RULE].map(|what| Subject::External(what.into()));
        let subjects = subjects.to_vec();
        act(id, name, json!({"input": line}), subjects, accept)
    } else {
        let script = script_of(line).unwrap_or_else(|| line.to_owned());
        let mut arguments = json!({ "command": script });
        let mut subjects = Vec::new();
        let folder = workspace.place(params["cwd"].as_str().unwrap_or("."));
        // The rules take the first folder for the one it runs in, so it comes before the others.
        if folder != workspace.root() || !params["additionalPermissions"].is_null() {
            subjects.push(Subject::Read(folder.clone()));
        }
        if folder != workspace.root() {
            arguments["cwd"] = json!(workspace.relative(&folder));
        }
        subjects.push(Subject::Exec(script));
        act(id, "bash", arguments, subjects, accept)
    };
    let (more, subjects) = beyond(&params["additionalPermissions"], workspace);
    act.subjects.extend(subjects);
    if !more.is_empty() {
        act.more = format!(", and to {more}");
    }
    let known = [
        "kind",
        "threadId",
        "turnId",
        "itemId",
        "startedAtMs",
        "approvalId",
        "command",
        "cwd",
        "reason",
        "networkApprovalContext",
        "additionalPermissions",
        // Other words for the same command, and what else we could answer.
        "commandActions",
        "proposedExecpolicyAmendment",
        "proposedNetworkPolicyAmendments",
        "availableDecisions",
    ];
    act.add_unknown(&unshown(params, &known));
    act.more += &reason(params);
    Question::May(Box::new(act))
}

/// What a command, or the rest of the turn, may do beyond the sandbox: in words and for the rules. The words
/// are a subject of their own, because no mode and no rule about files means this too. An "always" is then
/// for exactly the same once more.
fn beyond(asked: &Value, workspace: &Workspace) -> (String, Vec<Subject>) {
    let (mut wants, mut touched) = (Vec::new(), Vec::new());
    let network = &asked["network"];
    if network["enabled"] == true {
        wants.push("use the network".to_owned());
    }
    let files = &asked["fileSystem"];
    let mut paths: Vec<(&str, &str)> = Vec::new();
    for access in ["read", "write"] {
        let listed = files[access].as_array().into_iter().flatten();
        paths.extend(listed.filter_map(|path| Some((access, path.as_str()?))));
    }
    for entry in files["entries"].as_array().into_iter().flatten() {
        let access = text(entry, "access");
        match (entry["path"]["path"].as_str(), access) {
            (Some(path), "read" | "write") => paths.push((access, path)),
            // It only takes something away.
            (_, "deny" | "none") => {}
            _ => wants.push(format!("have {entry}")),
        }
    }
    paths.sort_unstable();
    paths.dedup();
    for (access, path) in paths {
        let place = workspace.place(path);
        let shown = workspace.relative(&place).display().to_string();
        let shown = match shown.as_str() {
            "" => "the whole project",
            shown => shown,
        };
        let (verb, subject) = match access {
            "write" => ("change anything in", Subject::Write(place)),
            _ => ("read", Subject::Read(place)),
        };
        wants.push(format!("{verb} {shown}"));
        touched.push(subject);
    }
    let words = wants.join(", ")
        + &unshown(network, &["enabled"])
        + &unshown(files, &["read", "write", "entries", "globScanMaxDepth"])
        + &unshown(asked, &["network", "fileSystem"]);
    let words = words.trim_start_matches(", ").to_owned();
    if !words.is_empty() {
        // A star in it would be a wildcard once this is a rule.
        let exactly = words.replace('*', "\\*");
        touched.insert(0, Subject::External(format!("{MORE_RIGHTS}({exactly})")));
    }
    (words, touched)
}

fn permissions(params: &Value, workspace: &Workspace) -> Question {
    let asked = &params["permissions"];
    let (_, subjects) = beyond(asked, workspace);
    if subjects.is_empty() {
        return Question::Unclear(None);
    }
    let yes = json!({"permissions": asked, "scope": "turn"});
    let id = text(params, "itemId");
    let mut act = act(id, MORE_RIGHTS, asked.clone(), subjects, yes);
    let known = [
        "threadId",
        "turnId",
        "itemId",
        "startedAtMs",
        "cwd",
        "permissions",
        "reason",
    ];
    act.more = " until it has answered".into();
    act.add_unknown(&unshown(params, &known));
    act.more += &reason(params);
    Question::May(Box::new(act))
}

/// All files of a change in one question, because codex takes one answer for all of them.
fn files(params: &Value, changes: &[Change], workspace: &Workspace) -> Result<Question> {
    let mut subjects = Vec::new();
    let mut shown = Vec::new();
    let mut more = String::new();
    for change in changes {
        let file = workspace.resolve(&change.path)?;
        let path = workspace.relative(&file).display().to_string();
        subjects.push(Subject::Write(file));
        let what = match &change.kind {
            Kind::Add => " (new)".into(),
            Kind::Delete => " (deleted)".into(),
            Kind::Update { moved_to: None } => String::new(),
            Kind::Update { moved_to: Some(to) } => {
                let to = workspace.resolve(to)?;
                let words = format!(" (moved to {})", workspace.relative(&to).display());
                subjects.push(Subject::Write(to));
                words
            }
            Kind::Unknown => return Ok(Question::Unclear(None)),
        };
        shown.push((path, what, sides(change)));
    }
    let Some((first, what, sides)) = shown.first() else {
        return Ok(Question::Unclear(None));
    };
    let (name, arguments) = match (changes, shown.len()) {
        (
            [
                Change {
                    kind: Kind::Add, ..
                },
            ],
            _,
        ) => ("write", json!({"path": first, "content": sides.1})),
        (_, 1) => {
            more += what;
            let (old, new) = sides;
            ("edit", json!({"path": first, "old": old, "new": new}))
        }
        _ => {
            let (mut old, mut new) = (String::new(), String::new());
            for (path, what, sides) in &shown {
                let head = format!("{path}{what}:\n");
                old += &(head.clone() + &sides.0);
                new += &(head + &sides.1);
            }
            let others: Vec<&str> = shown[1..].iter().map(|one| one.0.as_str()).collect();
            more = format!("{what}, and {}", others.join(", "));
            ("edit", json!({"path": first, "old": old, "new": new}))
        }
    };
    if let Some(root) = params["grantRoot"].as_str() {
        subjects.push(Subject::Write(workspace.resolve(root)?));
        more += &format!(", and from then on everything in {root}");
    }
    let known = [
        "threadId",
        "turnId",
        "itemId",
        "startedAtMs",
        "reason",
        "grantRoot",
    ];
    let id = card(text(params, "itemId"), 0);
    let yes = json!({"decision": "accept"});
    let mut act = act(&id, name, arguments, subjects, yes);
    act.more = more;
    act.add_unknown(&unshown(params, &known));
    act.more += &reason(params);
    Ok(Question::May(Box::new(act)))
}

/// Where a place of a diff begins in the old file, when this line is the head of one.
fn hunk_start(line: &str) -> Option<usize> {
    let range = line.strip_prefix("@@ -")?;
    range.split([',', ' ']).next()?.parse().ok()
}

/// The changed places of a file before and after.
fn sides(change: &Change) -> (String, String) {
    let text = &change.diff;
    match change.kind {
        Kind::Add => return (String::new(), text.clone()),
        Kind::Delete => return (text.clone(), String::new()),
        Kind::Update { .. } | Kind::Unknown => {}
    }
    let (mut old, mut new) = (String::new(), String::new());
    let several = text.lines().filter_map(hunk_start).count() > 1;
    for line in text.split_inclusive('\n') {
        if let Some(number) = hunk_start(line) {
            if several {
                let place = format!("line {number}:\n");
                old += &place;
                new += &place;
            }
            continue;
        }
        match line.split_at_checked(1) {
            Some(("-", line)) => old += line,
            Some(("+", line)) => new += line,
            Some((" ", line)) => {
                old += line;
                new += line;
            }
            // That a file has no line end, or what a newer codex writes.
            _ => {
                old += line;
                new += line;
            }
        }
    }
    (old, new)
}

fn mcp(params: &Value) -> Question {
    let server = text(params, "serverName");
    let about = &params["_meta"];
    if text(params, "mode") == "url" {
        return Question::Unclear(Some(format!(
            "refused for you: {server} wants you to open {}. Open it yourself if you know what it is",
            text(params, "url")
        )));
    }
    if about["codex_approval_kind"] == "mcp_tool_call" {
        let tool = text(about, "tool_name");
        if tool.is_empty() {
            return Question::Unclear(None);
        }
        let name = format!("mcp__{server}__{tool}");
        let yes = json!({"action": "accept", "content": {}, "_meta": null});
        let subjects = vec![Subject::External(name.clone())];
        let mut act = act(&name, &name, about["tool_params"].clone(), subjects, yes);
        let known = [
            "codex_approval_kind",
            "persist",
            "tool_name",
            "tool_title",
            "tool_description",
            "tool_params",
            "tool_params_display",
        ];
        act.add_unknown(&unshown(about, &known));
        let known = [
            "threadId",
            "turnId",
            "serverName",
            "mode",
            "_meta",
            // The same as the call, in the words of the server.
            "message",
            "requestedSchema",
        ];
        act.add_unknown(&unshown(params, &known));
        return Question::May(Box::new(act));
    }
    let asked = text(params, "message");
    let mut fields = Vec::new();
    for (name, about) in params["requestedSchema"]["properties"]
        .as_object()
        .into_iter()
        .flatten()
    {
        let kind = text(about, "type");
        let options = match kind {
            "boolean" => vec!["yes".into(), "no".into()],
            "string" | "integer" | "number" => one_of(about),
            _ => return unknown_form(server),
        };
        let title = [text(about, "title"), text(about, "description")];
        let title = title
            .into_iter()
            .find(|words| !words.is_empty())
            .unwrap_or(name);
        fields.push(Field {
            name: name.clone(),
            text: format!("{server}: {asked} {title}"),
            options,
            kind: kind.into(),
        });
    }
    match fields.is_empty() {
        true => unknown_form(server),
        false => Question::Know(fields, Form::Mcp),
    }
}

fn unknown_form(server: &str) -> Question {
    Question::Unclear(Some(format!(
        "{server} asked for something that Varuna cannot show, so it was refused"
    )))
}

fn one_of(about: &Value) -> Vec<String> {
    let listed = about["enum"].as_array().into_iter().flatten();
    let titled = about["oneOf"].as_array().into_iter().flatten();
    let all = listed.chain(titled.map(|one| &one["const"]));
    all.filter_map(|one| one.as_str().map(String::from))
        .collect()
}

fn user_input(params: &Value) -> Question {
    let mut fields = Vec::new();
    for asked in params["questions"].as_array().into_iter().flatten() {
        if asked["isSecret"] == true {
            return Question::Unclear(Some(
                "asked for a secret. Never type one into a chat, so it was refused".into(),
            ));
        }
        let options = asked["options"].as_array().into_iter().flatten();
        let options: Vec<(&str, &str)> = options
            .map(|one| (text(one, "label"), text(one, "description")))
            .collect();
        let explained = options.iter().filter(|(_, about)| !about.is_empty());
        let explained = explained.map(|(label, about)| format!("\n{label}: {about}"));
        fields.push(Field {
            name: text(asked, "id").into(),
            text: text(asked, "question").to_owned() + &explained.collect::<String>(),
            options: options.iter().map(|(label, _)| (*label).into()).collect(),
            kind: String::new(),
        });
    }
    match fields.is_empty() {
        true => Question::Unclear(None),
        false => Question::Know(fields, Form::Codex),
    }
}
