//! agy's calls as calls of ours. It asks about every one of them, and the rules know what is harmless.

use std::path::Path;

use serde_json::{Value, json};

use super::settings::Folder;
use crate::backends::agent::parse::text;
use crate::backends::agent::question::{self, Act, Form, Question, unshown};
use crate::permissions::{Consent, Decision, NO_RULE};
use crate::tools::Subject;
use crate::{Error, Result};

pub(super) const PERMISSION: &str = "session/request_permission";
pub(super) const FORM: &str = "elicitation/create";
/// Where agy searches, so that a rule can name it.
const SEARCH: &str = "https://www.google.com/search";
/// The name for text to a program that runs already.
const INPUT: &str = "agy_input";
/// Tools that change nothing outside of agy, with their fields. A helper's own calls are asked about too.
const HARMLESS: [(&str, &[&str]); 6] = [
    ("update_steps", &["steps"]),
    ("ask_question", &["questions"]),
    ("send_message", &["Recipient", "Message"]),
    (
        "schedule",
        &[
            "Prompt",
            "CronExpression",
            "DurationSeconds",
            "ExactTiming",
            "IsDaemon",
            "MaxIterations",
            "TimerCondition",
        ],
    ),
    (
        "define_subagent",
        &[
            "Name",
            "Description",
            "SystemPrompt",
            "EnableMCPTools",
            "EnableSubagentTools",
            "EnableWriteTools",
        ],
    ),
    ("manage_subagents", &["Action", "ConversationIds"]),
];

/// Who asks, and who answers.
pub(super) struct Scene<'a> {
    pub consent: &'a Consent,
    pub folder: &'a Folder,
    /// agy's id for the conversation.
    pub conversation: String,
}

/// A call of agy's in our words.
struct Shown {
    name: String,
    arguments: Value,
    subjects: Vec<Subject>,
    /// What these do not show.
    more: String,
    /// The fields of agy's call that they do. `None` when that is all of them.
    fields: Option<&'static [&'static str]>,
    /// What the model says that it is for, which is its word and no fact.
    says: String,
}

/// What agy waits for. `Err` says why it cannot be put before the user.
pub(super) fn read(params: &Value, scene: &Scene) -> Result<Question> {
    let options = params["options"].as_array().into_iter().flatten();
    let once = options.into_iter().find(|one| one["kind"] == "allow_once");
    let Some(once) = once else {
        return Err(Error::tool("agy left no way to allow this only once."));
    };
    let mut act = act(&params["toolCall"], chosen(once), scene)?;
    act.add_unknown(&unshown(params, &["sessionId", "toolCall", "options"]));
    Ok(Question::May(Box::new(act)))
}

/// The answer that lets nothing happen. `None` for a request that we do not know, which gets an error in
/// place of an answer.
pub(super) fn no(method: &str, params: &Value) -> Option<Value> {
    if method != PERMISSION {
        return (method == FORM).then(|| json!({"action": "decline"}));
    }
    let options = params["options"].as_array().into_iter().flatten();
    let no = options.into_iter().find(|one| one["kind"] == "reject_once");
    no.map(chosen).or_else(|| taken_back(method))
}

/// The answer to a question that nobody will look at any more, because the user stopped the turn.
pub(super) fn taken_back(method: &str) -> Option<Value> {
    match method {
        PERMISSION => Some(json!({"outcome": {"outcome": "cancelled"}})),
        FORM => Some(json!({"action": "cancel"})),
        _ => None,
    }
}

fn chosen(option: &Value) -> Value {
    json!({"outcome": {"outcome": "selected", "optionId": option["optionId"]}})
}

/// What agy wants to know from the user. It has a second field for an answer that is not among those of the
/// first.
pub(super) fn form(params: &Value) -> Option<Question> {
    if text(params, "mode") != "form" {
        return None;
    }
    let mut fields = question::fields(&params["requestedSchema"], "")?;
    let others: Vec<String> = fields.iter().map(|field| field.name.clone()).collect();
    for field in &mut fields {
        let other = format!("{}_other", field.name);
        field.other = others.contains(&other).then_some(other);
    }
    let taken: Vec<String> = fields.iter().filter_map(|f| f.other.clone()).collect();
    fields.retain(|field| !taken.contains(&field.name));
    Some(Question::Know(fields, Form::Mcp))
}

/// Whether it is for our own server, which reports and asks by itself.
pub(super) fn is_ours(call: &Value, folder: &Folder) -> bool {
    text(call, "name") == "call_mcp_tool" && text(&call["rawInput"], "ServerName") == folder.name()
}

/// `yes` is what agy hears when it may.
pub(super) fn act(call: &Value, yes: Value, scene: &Scene) -> Result<Act> {
    let input = &call["rawInput"];
    if !call["args"].is_null() && call["args"] != *input {
        return Err(Error::tool("agy says two different things about it."));
    }
    let shown = scene.shown(text(call, "name"), input)?;
    let id = text(call, "toolCallId");
    let mut act = Act::new(id, &shown.name, shown.arguments, shown.subjects, yes);
    act.more = shown.more;
    if let Some(fields) = shown.fields {
        act.add_unknown(&unshown(input, fields));
    }
    let known = [
        "sessionUpdate",
        "toolCallId",
        "name",
        "args",
        "rawInput",
        "status",
        // The same again, for a screen.
        "kind",
        "title",
        "locations",
        "content",
        "rawOutput",
    ];
    act.add_unknown(&unshown(call, &known));
    act.more += &shown.says;
    Ok(act)
}

fn shown(
    name: &str,
    arguments: Value,
    subjects: Vec<Subject>,
    fields: &'static [&'static str],
) -> Shown {
    Shown {
        name: name.into(),
        arguments,
        subjects,
        more: String::new(),
        fields: Some(fields),
        says: String::new(),
    }
}

fn required<'a>(input: &'a Value, key: &str) -> Result<&'a str> {
    let missing = || Error::tool(format!("agy did not say its {key}."));
    input[key].as_str().ok_or_else(missing)
}

impl Scene<'_> {
    /// What the rules say about it before anybody is asked.
    pub(super) fn decide(&self, act: &Act) -> Decision {
        let Consent {
            policy, workspace, ..
        } = self.consent;
        policy.decide(&act.call.name, &act.subjects, workspace)
    }

    fn shown(&self, name: &str, input: &Value) -> Result<Shown> {
        Ok(match name {
            "read_file" => self.read_file(input)?,
            "write_file" => self.write_file(input)?,
            "edit_file" => self.edit_file(input)?,
            "run_command" => {
                let line = required(input, "CommandLine")?;
                let subjects = vec![Subject::Exec(line.into())];
                let fields = &[
                    "CommandLine",
                    "toolSummary",
                    "IsDaemon",
                    "WaitMsBeforeAsync",
                    "NotificationTimeoutSeconds",
                ];
                let mut shown = shown("bash", json!({ "command": line }), subjects, fields);
                if input["IsDaemon"] == true {
                    shown.more = ", and go on while it runs".into();
                }
                if let Some(why) = input["toolSummary"].as_str().filter(|why| !why.is_empty()) {
                    shown.says = format!(". It says: {why}");
                }
                shown
            }
            "search_web" => {
                let mut arguments = json!({"query": required(input, "query")?});
                if !input["domain"].is_null() {
                    arguments["domain"] = input["domain"].clone();
                }
                let subjects = vec![Subject::Network(SEARCH.into())];
                shown("web_search", arguments, subjects, &["query", "domain"])
            }
            "call_mcp_tool" => {
                let tool = required(input, "ToolName")?;
                let fields = &["ServerName", "ToolName", "Arguments"];
                self.of_server(input, tool, input["Arguments"].clone(), fields)?
            }
            "list_resources" | "read_resource" => {
                self.of_server(input, name, input.clone(), &["ServerName", "Uri"])?
            }
            "manage_task" if input["Action"] == "send_input" => {
                // What the program does with it, nobody can tell from the text, and a shell would do anything.
                let subjects = [INPUT, NO_RULE].map(|what| Subject::External(what.into()));
                let arguments = json!({"input": input["Input"], "task": input["TaskId"]});
                let fields = &["Action", "Input", "TaskId"];
                shown(INPUT, arguments, subjects.to_vec(), fields)
            }
            _ => harmless(name, input).unwrap_or_else(|| self.unknown(name, input)),
        })
    }

    fn read_file(&self, input: &Value) -> Result<Shown> {
        let path = required(input, "Path")?;
        let file = self.consent.workspace.place(path);
        let arguments = json!({"path": self.named(&file)});
        // Its own handbook is no secret either.
        let subject = match self.folder.is_handbook(path) {
            true => Subject::Internal,
            false => self.unless_a_note(path, "read", Subject::Read(file)),
        };
        let fields = &[
            "Path",
            "StartLine",
            "EndLine",
            "ByteOffset",
            "AudioOptions",
            "DocumentOptions",
            "ImageOptions",
            "SpreadsheetOptions",
            "VideoOptions",
        ];
        Ok(shown("read", arguments, vec![subject], fields))
    }

    fn write_file(&self, input: &Value) -> Result<Shown> {
        let (path, subject) = self.changed(input)?;
        let content = required(input, "Content")?;
        let fields = &["Path", "Content", "Append", "Overwrite", "ArtifactMetadata"];
        Ok(if input["Append"] == true {
            let arguments = json!({"path": path, "old": "", "new": content});
            let mut shown = shown("edit", arguments, vec![subject], fields);
            shown.more = ", at its end".into();
            shown
        } else {
            let arguments = json!({"path": path, "content": content});
            shown("write", arguments, vec![subject], fields)
        })
    }

    fn edit_file(&self, input: &Value) -> Result<Shown> {
        let (path, subject) = self.changed(input)?;
        let several = input["Edits"].as_array().map(Vec::as_slice);
        if several.is_some() && !(input["Target"].is_null() && input["Replacement"].is_null()) {
            return Err(Error::tool("agy says two different things about it."));
        }
        let (mut old, mut new, mut more) = (Vec::new(), Vec::new(), String::new());
        for edit in several.unwrap_or(std::slice::from_ref(input)) {
            old.push(required(edit, "Target")?);
            new.push(required(edit, "Replacement")?);
            if several.is_some() {
                more += &unshown(edit, &["Target", "Replacement"]);
            }
        }
        let between = "\n...\n";
        let arguments = json!({
            "path": path,
            "old": old.join(between),
            "new": new.join(between),
            // Whatever the number of places, it changes all of them.
            "replace_all": true,
        });
        let mut subjects = vec![subject];
        if !more.is_empty() {
            subjects.push(Subject::External(NO_RULE.into()));
        }
        let fields = &["Path", "Target", "Replacement", "Edits", "ArtifactMetadata"];
        let mut shown = shown("edit", arguments, subjects, fields);
        shown.more = more;
        Ok(shown)
    }

    fn of_server(
        &self,
        input: &Value,
        tool: &str,
        arguments: Value,
        fields: &'static [&'static str],
    ) -> Result<Shown> {
        let server = required(input, "ServerName")?;
        let name = format!("mcp__{server}__{tool}");
        let subject = match *server == self.folder.name() {
            true => Subject::Internal,
            false => Subject::External(name.clone()),
        };
        Ok(shown(&name, arguments, vec![subject], fields))
    }

    /// Of a newer agy, or one with an effect that nobody can see from here. No rule allows it, and those
    /// that deny a file or an address see what it names.
    fn unknown(&self, name: &str, input: &Value) -> Shown {
        let mut subjects = vec![
            Subject::External(name.into()),
            Subject::External(NO_RULE.into()),
        ];
        let mut called = name;
        for (key, value) in input.as_object().into_iter().flatten() {
            let (key, Some(value)) = (key.to_lowercase(), value.as_str()) else {
                continue;
            };
            if ["url", "uri"].contains(&key.as_str()) {
                called = "fetch";
                subjects.push(Subject::Network(value.into()));
            } else if ["path", "file", "directory", "cwd"]
                .iter()
                .any(|end| key.ends_with(end))
            {
                let place = self.consent.workspace.place(value);
                subjects.extend([Subject::Read(place.clone()), Subject::Write(place)]);
            }
        }
        Shown {
            fields: None,
            ..shown(called, input.clone(), subjects, &[])
        }
    }

    /// The file that is to change, as it is named here and for the rules.
    fn changed(&self, input: &Value) -> Result<(String, Subject)> {
        let path = required(input, "Path")?;
        let place = self.consent.workspace.place(path);
        let subject = self.unless_a_note(path, "write", Subject::Write(place.clone()));
        let file = match subject {
            Subject::Internal => place,
            _ => self.consent.workspace.resolve(path)?,
        };
        Ok((self.named(&file), subject))
    }

    fn named(&self, file: &Path) -> String {
        self.consent.workspace.relative(file).display().to_string()
    }

    /// What agy keeps for itself is no part of the project, and only a rule of the user's or plan mode is
    /// against it.
    fn unless_a_note(&self, path: &str, name: &str, subject: Subject) -> Subject {
        let Consent {
            policy, workspace, ..
        } = self.consent;
        let subjects = [subject];
        let is_free = self.folder.is_note(&self.conversation, path)
            && !matches!(policy.decide(name, &subjects, workspace), Decision::Deny(_));
        let [subject] = subjects;
        if is_free { Subject::Internal } else { subject }
    }
}

fn harmless(name: &str, input: &Value) -> Option<Shown> {
    let internal = || vec![Subject::Internal];
    if let Some((_, fields)) = HARMLESS.iter().find(|(known, _)| *known == name) {
        return Some(match name {
            "update_steps" => shown("todo", todos(&input["steps"]), internal(), fields),
            "ask_question" => shown("ask", asked(&input["questions"]), internal(), fields),
            _ => shown(name, input.clone(), internal(), fields),
        });
    }
    let (is_harmless, fields): (bool, &'static [&'static str]) = match name {
        "manage_task" => (
            ["list", "status", "kill"].contains(&text(input, "Action")),
            &["Action", "TaskId", "Input"],
        ),
        // In a copy of the project it would work where nobody looks.
        "invoke_subagent" => (
            input["Workspace"].is_null() || input["Workspace"] == "inherit",
            &["TypeName", "Role", "Prompt", "Model", "Workspace"],
        ),
        "swarm" => (
            ["status", "models", "model", "kill", "title"].contains(&text(input, "action")),
            &["action", "all", "model", "name", "title"],
        ),
        _ => return None,
    };
    is_harmless.then(|| shown(name, input.clone(), internal(), fields))
}

/// agy's list of steps as ours.
fn todos(steps: &Value) -> Value {
    let todos = steps.as_array().into_iter().flatten().map(|step| {
        let status = match text(step, "status") {
            // One that is not done any more needs no more work either.
            "done" | "skipped" | "failed" => "done",
            "in_progress" => "in_progress",
            _ => "pending",
        };
        json!({"text": step["title"], "status": status})
    });
    json!({"todos": todos.collect::<Vec<_>>()})
}

fn asked(questions: &Value) -> Value {
    let questions = questions.as_array().into_iter().flatten();
    let questions: Vec<&str> = questions.map(|one| text(one, "question")).collect();
    json!({"question": questions.join("\n")})
}
