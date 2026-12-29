//! Codex's questions in our words, and our answers in its words. The rules and the user decide, in
//! `permissions::consent`; this only translates. A question that cannot be shown whole is a no.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use super::news::{Change, Kind, card};
use super::{apart, files};
use crate::Result;
use crate::backends::agent::parse::text;
use crate::permissions::{Consent, NO_RULE, Request, script_of};
use crate::protocol::ToolCall;
use crate::tools::Subject;
use crate::workspace::{Workspace, holds_home};

/// The name under which it asks for more than its sandbox allows.
const MORE_RIGHTS: &str = "codex_permissions";
/// Where nobody can look through all of it first.
const SECRETS_TOO: &str = ", files with secrets too";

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
    /// The reason that codex's model gives, which is its word and no fact.
    pub says: String,
    /// What it wants for the rest of the turn, in words, and the places among it.
    wants: String,
    places: Vec<Wanted>,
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

/// What nobody is asked about, because a yes could not be kept to what it says.
pub(super) struct Barred {
    pub what: String,
    /// For the user and for codex's model, so it names no file.
    pub why: &'static str,
}

/// What was decided.
pub(super) enum Reply {
    Yes {
        /// What codex gets back.
        answer: Value,
        /// What it is a yes to, in short.
        what: String,
        /// Where it may write from now on.
        opened: Vec<PathBuf>,
        /// To be looked at once more with `hold`, because the user takes a while.
        places: Vec<Wanted>,
    },
    Barred(Barred),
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
    /// Whether a yes would open what is asked for and nothing else. `writable` is where codex may write already.
    pub(super) fn holds(&self, writable: &[PathBuf], workspace: &Workspace) -> Result<(), Barred> {
        let Self::May(act) = self else {
            return Ok(());
        };
        hold(&act.places, writable, workspace).map_err(|why| act.barred(why))
    }

    /// Dropping this takes the question back.
    pub(super) async fn put(self, consent: &Consent) -> Reply {
        let unanswered = || Reply::No {
            what: None,
            why: String::new(),
        };
        match self {
            Self::Unclear(_) => unanswered(),
            Self::May(mut act) => {
                if let Err(why) = act.close_secrets(consent).await {
                    return Reply::Barred(act.barred(why));
                }
                let request = Request {
                    call: &act.call,
                    subjects: &act.subjects,
                    more: &act.more,
                    says: &act.says,
                };
                match consent.decide(&request).await {
                    Ok(()) => Reply::Yes {
                        what: act.in_short(),
                        opened: act.opens(),
                        places: act.places,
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
                    what: String::new(),
                    opened: Vec::new(),
                    places: Vec::new(),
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

    /// A yes opens a folder for all that codex starts, and then its files with secrets would be open as well.
    /// `Err` where that cannot be helped, or where a yes would do harm.
    async fn close_secrets(&mut self, consent: &Consent) -> Result<(), &'static str> {
        if self.wants.is_empty() {
            return Ok(());
        }
        let mut closed = Vec::new();
        for Wanted { writes, path, .. } in &self.places {
            if *writes && !files::can_be_written(path) {
                return Err(files::BREAKS_ALL);
            }
            // The project is closed from the start, and for everything the question says it.
            if path.is_dir() && !is_everything(path) && !consent.workspace.has(path) {
                closed.extend(files::closed_in(path, consent).await?);
            }
        }
        if !closed.is_empty() {
            self.more += ", without its files that hold secrets";
            close(&mut self.yes["permissions"]["fileSystem"], closed);
        }
        self.more += ", until it has answered";
        Ok(())
    }

    fn opens(&self) -> Vec<PathBuf> {
        let written = self.subjects.iter().filter_map(|subject| match subject {
            Subject::Write(path) => Some(path.clone()),
            _ => None,
        });
        written.collect()
    }

    fn barred(&self, why: &'static str) -> Barred {
        Barred {
            what: self.in_short(),
            why,
        }
    }

    fn in_short(&self) -> String {
        let told = ["command", "path", "url"].map(|key| text(&self.call.arguments, key));
        let what = [self.wants.as_str()].into_iter().chain(told);
        let what = what.into_iter().find(|what| !what.is_empty());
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
        says: String::new(),
        wants: String::new(),
        places: Vec::new(),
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
    let more = beyond(&params["additionalPermissions"], workspace);
    act.subjects.extend(more.subjects);
    if !more.words.is_empty() {
        act.more = format!(", and to {}", more.words);
        // Our answer to a command has no room for what stays closed.
        let is_open = |one: &Wanted| one.path.is_dir() && !workspace.has(&one.path);
        if more.places.iter().any(is_open) && !act.more.contains(SECRETS_TOO) {
            act.more += SECRETS_TOO;
        }
    }
    act.places = more.places;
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
    act.says = text(params, "reason").into();
    Question::May(Box::new(act))
}

/// What codex wants beyond its sandbox, for one command or for the rest of the turn.
struct Beyond {
    /// All of it. Empty when it is nothing.
    words: String,
    subjects: Vec<Subject>,
    places: Vec<Wanted>,
    /// It only wants to read in places that have a name, all of them outside of the project.
    is_reading: bool,
}

/// A path that codex wants to read or write in.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Wanted {
    pub writes: bool,
    pub path: PathBuf,
    /// The same as codex wrote it, which can be by a link.
    asked: String,
}

/// A place in codex's words.
enum Place {
    At(String),
    /// One that has no path here.
    Named(&'static str),
    /// Whatever fits the pattern, now or later.
    Like(String),
}

/// The words are a subject of their own, because no mode and no rule about files means this too. An "always"
/// is then for exactly the same once more.
fn beyond(asked: &Value, workspace: &Workspace) -> Beyond {
    let (network, files) = (&asked["network"], &asked["fileSystem"]);
    let (mut wants, mut places) = (Vec::new(), Vec::new());
    // Nobody can say now what that would cover.
    let mut is_open_ended = false;
    if network["enabled"] == true {
        wants.push("use the network".to_owned());
    }
    let listed = ["read", "write"].into_iter().flat_map(|access| {
        let paths = files[access].as_array().into_iter().flatten();
        paths.map(move |path| entry(access, "path", path))
    });
    let entries = files["entries"].as_array().into_iter().flatten().cloned();
    for entry in listed.chain(entries) {
        let writes = match text(&entry, "access") {
            // It only takes something away.
            "deny" | "none" => continue,
            "read" => Some(false),
            "write" => Some(true),
            _ => None,
        };
        let verb = if writes == Some(true) {
            "change"
        } else {
            "read"
        };
        let writes = writes.filter(|_| unshown(&entry, &["access", "path"]).is_empty());
        match (writes, place(&entry["path"])) {
            (Some(writes), Some(Place::At(asked))) => places.push(Wanted {
                writes,
                path: workspace.place(&asked),
                asked,
            }),
            (Some(_), Some(Place::Named(what))) => wants.push(format!("{verb} {what}")),
            (Some(_), Some(Place::Like(pattern))) => {
                wants.push(format!(
                    "{verb} everything that matches {pattern}{SECRETS_TOO}"
                ));
                is_open_ended = true;
            }
            _ => {
                wants.push(format!("have {entry}"));
                is_open_ended = true;
            }
        }
    }
    let more = [
        unshown(network, &["enabled"]),
        unshown(files, &["read", "write", "entries", "globScanMaxDepth"]),
        unshown(asked, &["network", "fileSystem"]),
    ]
    .concat();
    let mut is_reading = wants.is_empty() && more.is_empty();

    places.sort_unstable();
    places.dedup();
    let mut subjects = Vec::new();
    for Wanted { writes, path, .. } in &places {
        let is_everything = is_everything(path);
        is_reading &= !writes && !is_everything && !workspace.has(path);
        // Too much for one yes to answer for good.
        is_open_ended |= holds_home(path);
        let shown = workspace.relative(path).display().to_string();
        let shown = match shown.as_str() {
            "" => "the whole project",
            shown => shown,
        };
        match (is_everything, writes) {
            (true, true) => {
                wants.insert(0, format!("write anywhere on this computer{SECRETS_TOO}"));
            }
            (true, false) => {
                wants.insert(0, format!("read everything on this computer{SECRETS_TOO}"));
            }
            (false, true) => wants.push(format!("change anything in {shown}")),
            (false, false) => wants.push(format!("read {shown}")),
        }
        subjects.push(match writes {
            true => Subject::Write(path.clone()),
            false => Subject::Read(path.clone()),
        });
    }
    let words = wants.join(", ") + &more;
    let words = words.trim_start_matches(", ").to_owned();
    if !words.is_empty() {
        // A star in it would be a wildcard once this is a rule.
        let exactly = words.replace('*', "\\*");
        subjects.insert(0, Subject::External(format!("{MORE_RIGHTS}({exactly})")));
    }
    if is_open_ended {
        subjects.push(Subject::External(NO_RULE.into()));
    }
    Beyond {
        words,
        subjects,
        places,
        is_reading,
    }
}

/// Codex looks up where a path leads anew for each command. So a yes holds only for a path that nobody can turn
/// into a link meanwhile: not one that is a link already, and none to write in that lies in a folder where codex
/// can write, or around one. Reading is different, because there codex notices and runs nothing more.
pub(super) fn hold(
    places: &[Wanted],
    writable: &[PathBuf],
    workspace: &Workspace,
) -> Result<(), &'static str> {
    for (at, place) in places.iter().enumerate() {
        let path = &place.path;
        let as_asked: PathBuf = workspace.root().join(&place.asked).components().collect();
        if as_asked != *path || workspace.place(&place.asked) != *path {
            return Err(files::IS_LINK);
        }
        if !place.writes || is_everything(path) {
            continue;
        }
        let before = places[..at].iter().filter(|other| other.writes);
        for open in writable.iter().chain(before.map(|other| &other.path)) {
            let is_kept = apart::is_kept(path, open) || apart::is_kept(open, path);
            if path == open || is_kept {
                continue;
            }
            if path.starts_with(open) {
                return Err(files::IS_IN_OPEN);
            }
            if open.starts_with(path) {
                return Err(files::HAS_OPEN);
            }
        }
    }
    Ok(())
}

fn is_everything(path: &Path) -> bool {
    path.parent().is_none()
}

/// In the list of what codex may and may not.
fn entry(access: &str, kind: &str, what: &Value) -> Value {
    let name = if kind == "path" { "path" } else { "pattern" };
    json!({"access": access, "path": {"type": kind, name: what}})
}

/// `None` for one that we do not know, or not all of it.
fn place(path: &Value) -> Option<Place> {
    let has_only = |value: &Value, known: &[&str]| unshown(value, known).is_empty();
    match text(path, "type") {
        "path" if has_only(path, &["type", "path"]) => {
            Some(Place::At(path["path"].as_str()?.into()))
        }
        "glob_pattern" if has_only(path, &["type", "pattern"]) => {
            Some(Place::Like(path["pattern"].as_str()?.into()))
        }
        "special" if has_only(path, &["type", "value"]) => {
            let value = &path["value"];
            // Seen as a word alone, too.
            match value.as_str().unwrap_or(text(value, "kind")) {
                "project_roots" if has_only(value, &["kind", "subpath"]) => {
                    let below = match &value["subpath"] {
                        Value::Null => ".",
                        below => below.as_str()?,
                    };
                    Some(Place::At(below.into()))
                }
                _ if !has_only(value, &["kind"]) => None,
                "root" => Some(Place::At("/".into())),
                "slash_tmp" => Some(Place::At("/tmp".into())),
                "tmpdir" => Some(Place::Named("the folder for temporary files")),
                "minimal" => Some(Place::Named("the system's own programs")),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Adds what stays closed to what codex gets. It takes one list for both.
fn close(files: &mut Value, closed: Vec<String>) {
    let mut entries = match files["entries"].take() {
        Value::Array(entries) => entries,
        _ => Vec::new(),
    };
    for access in ["read", "write"] {
        let listed = files[access].take();
        let listed = listed.as_array().into_iter().flatten();
        entries.extend(listed.map(|path| entry(access, "path", path)));
    }
    let closed = closed.into_iter().map(Value::from);
    entries.extend(closed.map(|pattern| entry("deny", "glob_pattern", &pattern)));
    files["entries"] = entries.into();
}

fn permissions(params: &Value, workspace: &Workspace) -> Question {
    let asked = &params["permissions"];
    let Beyond {
        words,
        mut subjects,
        places,
        is_reading,
    } = beyond(asked, workspace);
    if subjects.is_empty() {
        return Question::Unclear(None);
    }
    if is_reading {
        // That is what the rules about files are for, and they know that a plan may read.
        subjects.remove(0);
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
    // The rules name only the first of several.
    if let [Subject::Read(_), _, ..] = act.subjects[..] {
        act.more = format!(", in all to {words}");
    }
    act.wants = words;
    act.places = places;
    act.add_unknown(&unshown(params, &known));
    act.says = text(params, "reason").into();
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
    act.says = text(params, "reason").into();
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
