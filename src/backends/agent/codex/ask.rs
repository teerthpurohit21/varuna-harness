//! Codex's questions in our words, and our answers in its words.

use serde_json::{Value, json};

use super::news::{Change, Kind, card};
use crate::Result;
use crate::backends::agent::parse::text;
use crate::backends::agent::question::{self, Act, Field, Form, Question};
use crate::permissions::{NO_RULE, script_of};
use crate::tools::Subject;
use crate::workspace::Workspace;

/// The name under which it asks for more than its sandbox allows.
const MORE_RIGHTS: &str = "codex_permissions";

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

/// What a question does not show otherwise.
fn unshown(params: &Value, known: &[&str]) -> String {
    let mut known = known.to_vec();
    if params["environmentId"] == "local" {
        known.push("environmentId");
    }
    question::unshown(params, &known)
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
        Act::new(id, "fetch", arguments, subjects, accept)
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
        Act::new(id, name, json!({"input": line}), subjects, accept)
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
        Act::new(id, "bash", arguments, subjects, accept)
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
    let mut act = Act::new(id, MORE_RIGHTS, asked.clone(), subjects, yes);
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
    let mut act = Act::new(&id, name, arguments, subjects, yes);
    act.more = more;
    act.add_unknown(&unshown(params, &known));
    act.more += &reason(params);
    Ok(Question::May(Box::new(act)))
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
    for line in text.split_inclusive('\n') {
        match line.split_at_checked(1) {
            Some(("-", line)) => old += line,
            Some(("+", line)) => new += line,
            Some((" ", line)) => {
                old += line;
                new += line;
            }
            // Where the next place begins, or that a file has no line end.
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
        let mut act = Act::new(&name, &name, about["tool_params"].clone(), subjects, yes);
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
    let head = format!("{server}: {} ", text(params, "message"));
    match question::fields(&params["requestedSchema"], &head) {
        Some(fields) => Question::Know(fields, Form::Mcp),
        None => Question::Unclear(Some(format!(
            "{server} asked for something that Varuna cannot show, so it was refused"
        ))),
    }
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
            values: Vec::new(),
            kind: String::new(),
            other: None,
        });
    }
    match fields.is_empty() {
        true => Question::Unclear(None),
        false => Question::Know(fields, Form::Codex),
    }
}
