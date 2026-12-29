//! Three-valued permission. The model proposes; this decides.

use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use globset::{GlobBuilder, GlobMatcher};

use crate::config::{Mode, PermissionConfig};
use crate::protocol::ToolCall;
use crate::tools::Subject;
use crate::workspace::{STATE_DIR, Workspace, elsewhere};

pub use consent::{Consent, Request};
pub use replaced::Replaced;
pub use saved::{Holds, Saved};
pub(crate) use secrets::{is_secret, secret_patterns};
pub(crate) use shell::script_of;
use shell::{Segment, program, unwrap};
pub(crate) use state::{Place, State};
pub(crate) use trust::executable_config;
pub(crate) use usual::{SCRIPTS, covers_usual};

mod away;
pub mod checkpoint;
mod consent;
mod git_config;
mod git_files;
pub mod held;
mod named;
mod reads;
mod replaced;
mod saved;
mod secrets;
mod shell;
mod state;
mod store;
pub mod take_back;
pub mod trust;
mod usual;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Reason shown to the model and the user.
    Deny(String),
    Ask(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Approval {
    Once,
    /// Also allow this exact rule from now on, until the chat ends.
    Session(String),
    /// In later chats of this project too, wherever `Wish::lasts` says that this is possible.
    Always(String),
    Deny(String),
}

/// How long an "always" can hold.
#[derive(Debug, Clone)]
pub enum Lasts {
    ThisChat,
    /// In later chats of this project too.
    ForGood,
    /// The same, as soon as the user trusts this project.
    OnceTrusted(Saved),
}

/// A call that needs a yes.
#[derive(Debug, Clone)]
pub struct Wish {
    /// Named when several work at once. `None` for the one that leads the turn.
    pub who: Option<String>,
    pub call: ToolCall,
    /// `run x`, or a whole sentence.
    pub reason: String,
    /// What else it would do, as the end of that sentence.
    pub more: String,
    /// Why, in the words of whoever asks. They are no fact, so they stand after everything that is one.
    pub says: String,
    /// What "always" would allow. Empty when this is asked every time, and then there is no "always".
    pub rule: String,
    pub lasts: Lasts,
    /// What a call that writes a whole file would write over.
    pub replaces: Option<Replaced>,
}

impl Wish {
    /// All of it in one line of words, for whoever only reads it.
    pub fn told(&self) -> String {
        let says = match self.says.as_str() {
            "" => String::new(),
            says => format!(". It says: {says}"),
        };
        format!("{}{}{says}", self.reason, self.more)
    }

    /// What an "always" means as long as nobody was asked to trust the project.
    pub fn always(&self) -> Approval {
        let rule = self.rule.clone();
        match self.lasts {
            Lasts::OnceTrusted(_) => Approval::Session(rule),
            Lasts::ThisChat | Lasts::ForGood => Approval::Always(rule),
        }
    }
}

#[cfg(test)]
impl Wish {
    /// Of the one that leads the turn, for good.
    pub fn new(call: &ToolCall, reason: &str, rule: &str) -> Self {
        Self {
            who: None,
            call: call.clone(),
            reason: reason.into(),
            more: String::new(),
            says: String::new(),
            rule: rule.into(),
            lasts: Lasts::ForGood,
            replaces: None,
        }
    }
}

/// Asks a human, inline, and resumes the same call.
#[async_trait]
pub trait Approver: Send + Sync {
    async fn approve(&self, wish: Wish) -> Approval;

    /// A question from a model, and who that is, as in `Wish`. `None` when nobody can answer.
    async fn question(
        &self,
        _who: Option<&str>,
        _text: &str,
        _options: &[String],
    ) -> Option<String> {
        None
    }

    /// Whether it can ask about "always" as something for good in this project. Otherwise the user only
    /// says yes for one session, and nothing may outlive that.
    fn lasts(&self) -> bool {
        false
    }

    /// Somebody sees what happens and can stop it.
    fn attended(&self) -> bool {
        true
    }
}

/// A user of a test who was asked about "always" as something for good.
#[cfg(test)]
pub struct ForGood<A>(pub A);

#[cfg(test)]
#[async_trait]
impl<A: Approver> Approver for ForGood<A> {
    async fn approve(&self, wish: Wish) -> Approval {
        match self.0.approve(wish).await {
            Approval::Session(rule) => Approval::Always(rule),
            other => other,
        }
    }

    async fn question(&self, who: Option<&str>, text: &str, options: &[String]) -> Option<String> {
        self.0.question(who, text, options).await
    }

    fn lasts(&self) -> bool {
        true
    }
}

/// For non-interactive runs: an unanswerable question means deny.
pub struct DenyAll;

#[async_trait]
impl Approver for DenyAll {
    async fn approve(&self, wish: Wish) -> Approval {
        let way_out = match wish.rule.as_str() {
            "" => String::new(),
            rule => format!("; allow it with permissions.allow = [\"{rule}\"]"),
        };
        let what = wish.reason + &wish.more;
        Approval::Deny(format!("{what}. This run cannot ask{way_out}"))
    }

    fn attended(&self) -> bool {
        false
    }
}

/// A `Subject::External` for what another agent asks and we do not know. No rule allows it, not even one
/// for all that a tool does, so it is asked every time.
pub const NO_RULE: &str = "more than a rule can allow";

#[derive(Debug, Clone)]
pub struct Policy {
    /// Copies of a policy share it: what the user changes while work runs holds from the next step on.
    mode: Arc<Mutex<Mode>>,
    /// Shared as well.
    told: Arc<Told>,
    pub rules: PermissionConfig,
    /// `require_plan` is on and no plan is approved yet.
    pub plan_pending: bool,
    /// Copies of a policy share it, so a yes to one agent counts at once for the others.
    allowed: Arc<Mutex<Allowed>>,
}

/// What the user answered "always" to.
#[derive(Debug, Clone, Default)]
struct Allowed {
    /// In this chat, about something that was on the screen.
    session: Vec<String>,
    /// In an earlier one. The project may have changed since, so these never answer what is asked for its
    /// danger: config that starts programs, secrets, or a command that cannot be checked.
    saved: Vec<String>,
}

/// How many agents are at work that were told at their start what they may do.
#[derive(Debug, Default)]
struct Told {
    all: AtomicUsize,
    /// Those that may change files.
    writers: AtomicUsize,
}

/// See `Policy::bind`.
pub struct Bound {
    told: Arc<Told>,
    writes: bool,
}

impl Drop for Bound {
    fn drop(&mut self) {
        self.told.all.fetch_sub(1, Ordering::Relaxed);
        if self.writes {
            self.told.writers.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Policy {
    pub fn new(mode: Mode, rules: PermissionConfig, plan_pending: bool) -> Self {
        Self {
            mode: Arc::new(Mutex::new(mode)),
            told: Arc::default(),
            rules,
            plan_pending,
            allowed: Arc::default(),
        }
    }

    pub fn mode(&self) -> Mode {
        *self.mode.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set_mode(&self, mode: Mode) {
        *self.mode.lock().unwrap_or_else(PoisonError::into_inner) = mode;
    }

    /// For an agent that was given a mode of its own. What the user changes later does not reach it.
    pub fn in_mode(self, mode: Mode) -> Self {
        Self {
            mode: Arc::new(Mutex::new(mode)),
            ..self
        }
    }

    /// An agent begins that stays with what it was told at its start, until this is dropped.
    pub fn bind(&self, writes: bool) -> Bound {
        self.told.all.fetch_add(1, Ordering::Relaxed);
        if writes {
            self.told.writers.fetch_add(1, Ordering::Relaxed);
        }
        Bound {
            told: Arc::clone(&self.told),
            writes,
        }
    }

    /// A new mode does not reach everybody who works now.
    pub fn is_bound(&self) -> bool {
        self.told.all.load(Ordering::Relaxed) > 0
    }

    /// Only reading is allowed now, but somebody still works who was allowed more before.
    pub fn leaves_a_writer(&self) -> bool {
        self.only_reads() && self.told.writers.load(Ordering::Relaxed) > 0
    }

    /// Nothing may be changed now, except the plan itself.
    pub fn only_reads(&self) -> bool {
        self.plan_pending || self.mode() == Mode::Plan
    }

    fn allowed(&self) -> MutexGuard<'_, Allowed> {
        self.allowed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Precedence: built-in deny > deny rule > plan gate > plan mode > ask rule > allow rule or saved
    /// answer > mode default.
    /// A compound shell command is allowed only if every part is.
    pub fn decide(&self, tool: &str, subjects: &[Subject], workspace: &Workspace) -> Decision {
        // Nothing declared means unknown effects.
        let unknown = [Subject::External(tool.to_string())];
        let subjects = if subjects.is_empty() {
            &unknown[..]
        } else {
            subjects
        };
        let base = folder(subjects).unwrap_or(workspace.root());
        let mut ask = None;
        for subject in subjects {
            match self.decide_one(tool, subject, base, workspace) {
                Decision::Allow => {}
                Decision::Ask(reason) => ask = ask.or(Some(reason)),
                deny @ Decision::Deny(_) => return deny,
            }
        }
        ask.map_or(Decision::Allow, Decision::Ask)
    }

    fn decide_one(&self, tool: &str, subject: &Subject, base: &Path, ws: &Workspace) -> Decision {
        if let Some(why) = builtin_deny(subject, base, ws) {
            return Decision::Deny(format!(
                "{why}. This is refused in every mode; do not retry it."
            ));
        }
        let what = describe(tool, subject, ws);
        let hit = |rules: &[String]| {
            rules
                .iter()
                .find(|r| restricts(r, tool, subject, base, ws))
                .cloned()
        };
        let given = self.allowed().clone();
        let seen: Vec<&String> = self.rules.allow.iter().chain(&given.session).collect();
        let allow = [seen.clone(), given.saved.iter().collect()].concat();
        // On another computer nobody looks before the user has allowed it.
        let is_agreed = || {
            let is_open = self.mode != Mode::Plan && !self.plan_pending;
            is_open
                && hit(&self.rules.deny).is_none()
                && hit(&self.rules.ask).is_none()
                && match subject {
                    Subject::Exec(command) => {
                        exec_allowed(&allow, tool, command, base, ws, |_| false)
                    }
                    _ => allow.iter().any(|r| grants(r, tool, subject, ws)),
                }
        };
        let away = match subject {
            Subject::Exec(command) => away::opened(command, base, ws.root()),
            Subject::Search { folder, .. } => {
                let there = elsewhere(folder, ws.root());
                there.map(|there| there.display().to_string())
            }
            _ => None,
        };
        let away = away.filter(|_| !is_agreed());
        let found = match subject {
            _ if away.is_some() => Found::default(),
            Subject::Exec(command) => {
                let is_read = |name: &str| name == "read";
                self.found(is_read, ws, |see| reads::find(command, base, see))
            }
            Subject::Search { folder, only } => {
                let is_read = |name: &str| name == "read" || wildcard(name, tool);
                self.found(is_read, ws, |see| reads::below(folder, only, ws, see))
            }
            _ => Found::default(),
        };
        if let Some(rule) = hit(&self.rules.deny) {
            return Decision::Deny(format!("{what} is denied by the rule `{rule}`"));
        }
        if let Some((rule, file)) = found.denied {
            return Decision::Deny(format!(
                "{what} would also read {file}, which the rule `{rule}` denies. Leave that out, or search a smaller folder"
            ));
        }
        // Its answer is what is in the files, and nobody can leave one of them out.
        if let (Subject::Search { .. }, Some(file)) = (subject, &found.secret) {
            return Decision::Deny(format!(
                "{what} would also read {file}, and that holds secrets. Leave that out, or search a smaller folder"
            ));
        }
        let changes = match subject {
            Subject::Read(_) | Subject::Search { .. } | Subject::Network(_) | Subject::Internal => {
                false
            }
            Subject::Write(_) | Subject::External(_) => true,
            Subject::Exec(command) => away.is_some() || !reads::is_read_only(command, base, ws),
        };
        if changes {
            // The plan itself has to be writable before it can be approved.
            let plan_file =
                matches!(subject, Subject::Write(p) if ws.relative(p) == Path::new("plan.md"));
            if self.plan_pending && !plan_file {
                return Decision::Deny(format!(
                    "{what} is refused until a plan is approved. Present one. The user approves it in the chat, with /plan, and `varuna run --resume` goes on from there"
                ));
            }
            if self.mode() == Mode::Plan {
                return Decision::Deny(format!(
                    "{what} is refused, because only reading is allowed now. Describe the change instead"
                ));
            }
        }
        if let Some(rule) = hit(&self.rules.ask) {
            return Decision::Ask(format!("{what}, which matches the ask rule `{rule}`"));
        }
        if let Some((rule, file)) = found.asked {
            return Decision::Ask(format!(
                "{what}, which also reads {file}, and that matches the ask rule `{rule}`"
            ));
        }
        if let (Subject::Exec(_), Some(there)) = (subject, &away) {
            return Decision::Ask(format!(
                "{what}, which also opens {there}, and that is on another computer"
            ));
        }
        // Such config can start programs and grant permissions, so changing it is never silent.
        let config = |file: &str| format!("{what}, and {file} can start programs or allow more");
        if let Subject::Write(path) = subject
            && trust::starts_programs(path, ws)
        {
            return Decision::Ask(config("this file"));
        }
        if let (Subject::Search { .. }, Some(why)) = (subject, found.unsure) {
            return Decision::Ask(format!("{what}, {why}"));
        }
        // A rule from before knows nothing of what is set in this folder.
        if let Subject::Exec(command) = subject {
            let answers: Vec<&String> = given.session.iter().collect();
            let answers = exec_patterns(&answers, tool);
            let whole = |p: &Option<&str>| p.is_none_or(|p| names_exactly(p, command));
            let known = |part: &Segment| {
                let text = part.words.join(" ");
                answers.iter().flatten().any(|p| wildcard(p, &text))
            };
            if !answers.iter().any(whole)
                && let Some(why) = git_config::starts(command, base, known)
            {
                return Decision::Ask(format!("{what}, {why}"));
            }
        }
        if let Subject::Exec(command) = subject
            && !exec_patterns(&seen, tool)
                .iter()
                .flatten()
                .any(|p| names_exactly(p, command))
        {
            if let Some(file) = written_config(command, base, ws) {
                return Decision::Ask(config(&file));
            }
            if let Some(rule) = unchecked(&self.rules.deny, tool, command, base) {
                return Decision::Ask(format!(
                    "{what}, which cannot be checked against the deny rule `{rule}`"
                ));
            }
            match reads::recorded(command, base) {
                Ok(None) => {}
                Ok(Some(file)) => {
                    let file = ws.relative(&file).display().to_string();
                    return Decision::Ask(format!(
                        "{what}, which would record {file}, and that holds secrets. A line for it in .gitignore leaves it out"
                    ));
                }
                Err(_) => {
                    return Decision::Ask(format!(
                        "{what}, and it does not show beforehand whether that records a file with secrets"
                    ));
                }
            }
            if let Some(file) = found.secret {
                return Decision::Ask(format!(
                    "{what}, which also reads {file}, and that holds secrets. The `grep` tool leaves such files out"
                ));
            }
            if let Some(why) = found.unsure {
                return Decision::Ask(format!("{what}, {why}"));
            }
        }
        let allowed = match subject {
            Subject::Exec(command) => {
                // Only git prints files from outside that its words do not name.
                let git = |part: &Segment| part.words.first().is_some_and(|word| word == "git");
                let harmless = |part: &Segment| {
                    (found.outside.is_none() || !git(part))
                        && reads::segment_read_only(part, base, ws)
                };
                exec_allowed(&allow, tool, command, base, ws, harmless)
            }
            Subject::External(what) if what == NO_RULE => false,
            _ => allow.iter().any(|r| grants(r, tool, subject, ws)),
        };
        let by_default = match subject {
            Subject::Read(path) | Subject::Search { folder: path, .. }
                if !allowed && !ws.has(path) =>
            {
                return Decision::Ask(format!("{what}, which is outside the project"));
            }
            Subject::Read(_) | Subject::Search { .. } | Subject::Internal => true,
            Subject::Write(_) => self.mode() == Mode::AcceptEdits,
            Subject::Exec(_) => !changes,
            Subject::Network(_) | Subject::External(_) => false,
        };
        // A link in a folder is not followed, so a search stays in it.
        let is_search = matches!(subject, Subject::Search { .. });
        match found.outside.filter(|_| !is_search) {
            _ if allowed => Decision::Allow,
            Some(file) if by_default => Decision::Ask(format!(
                "{what}, which also reads {file}, and that is outside the project"
            )),
            None if by_default => Decision::Allow,
            _ => Decision::Ask(what),
        }
    }

    /// What is wrong with the files that `find` shows it, up to the first one that a rule denies. For
    /// what is read without being named. `is_read` picks the rules by their tool.
    fn found(
        &self,
        is_read: impl Fn(&str) -> bool,
        ws: &Workspace,
        find: impl FnOnce(&mut dyn FnMut(PathBuf) -> bool) -> Result<(), &'static str>,
    ) -> Found {
        let rules = |list: &[String]| read_rules(list, &is_read);
        let (deny, ask) = (rules(&self.rules.deny), rules(&self.rules.ask));
        let mut found = Found::default();
        let complete = find(&mut |path| {
            let shown = || ws.relative(&path).display().to_string();
            let hit = |rules: &[(String, PathRule)]| {
                let rule = rules.iter().find(|(_, covers)| covers(&path, ws));
                rule.map(|(rule, _)| (rule.clone(), shown()))
            };
            if found.denied.is_none() {
                found.denied = hit(&deny);
            }
            if found.asked.is_none() {
                found.asked = hit(&ask);
            }
            if found.secret.is_none() && is_secret(&ws.relative(&path)) {
                found.secret = Some(shown());
            }
            if found.outside.is_none() && !path.starts_with(ws.root()) && !ws.has(&path) {
                found.outside = Some(shown());
            }
            found.denied.is_none()
        });
        found.unsure = complete.err();
        found
    }

    pub fn allow_for_session(&self, rule: String) {
        self.allowed().session.push(rule);
    }

    /// The rules that later chats of this project start with.
    pub fn set_saved(&self, rules: Vec<String>) {
        self.allowed().saved = rules;
    }

    /// What the user allowed until this chat ends.
    pub fn session_rules(&self) -> Vec<String> {
        self.allowed().session.clone()
    }

    pub fn forget(&self, rule: &str) {
        let mut allowed = self.allowed();
        let Allowed { session, saved } = &mut *allowed;
        for rules in [session, saved] {
            rules.retain(|known| known != rule);
        }
    }

    /// Whatever the user allows for one of the two counts for both.
    pub fn share(&mut self, with: &Policy) {
        self.allowed = Arc::clone(&with.allowed);
    }

    /// This policy with one more rule, to see what that would change. It shares nothing.
    pub fn with(&self, rule: String) -> Policy {
        let mut allowed = self.allowed().clone();
        allowed.session.push(rule);
        self.apart(allowed)
    }

    /// As it will be once this rule is saved and the chat is over.
    fn in_a_later_chat(&self, rule: &str) -> Policy {
        let mut saved = self.allowed().saved.clone();
        saved.push(rule.into());
        self.apart(Allowed {
            session: Vec::new(),
            saved,
        })
    }

    fn apart(&self, allowed: Allowed) -> Policy {
        Policy {
            allowed: Arc::new(Mutex::new(allowed)),
            ..self.clone()
        }
    }

    /// `suggest_rule`, unless this call is asked about all the same: an `ask` rule, for one, stands
    /// above every `allow`.
    pub fn useful_rule(
        &self,
        tool: &str,
        subjects: &[Subject],
        workspace: &Workspace,
    ) -> Option<String> {
        let rule = self.suggest_rule(tool, subjects, workspace);
        let then = self.with(rule.clone()).decide(tool, subjects, workspace);
        (then == Decision::Allow).then_some(rule)
    }

    /// The same for a rule in the user's own settings. That answers less: it is older than what this
    /// folder holds.
    pub fn useful_setting(
        &self,
        tool: &str,
        subjects: &[Subject],
        workspace: &Workspace,
    ) -> Option<String> {
        let rule = self.suggest_rule(tool, subjects, workspace);
        let mut then = self.clone();
        then.rules.allow.push(rule.clone());
        (then.decide(tool, subjects, workspace) == Decision::Allow).then_some(rule)
    }

    /// The narrowest rule that would allow this call next time, e.g. `bash(cargo test*)`.
    pub fn suggest_rule(&self, tool: &str, subjects: &[Subject], workspace: &Workspace) -> String {
        let subject = subjects
            .iter()
            .find(|s| matches!(s, Subject::Exec(_)))
            .or(subjects.first());
        let path_rule = |name: &str, path: &Path| {
            format!(
                "{name}({})",
                globset::escape(&workspace.relative(path).display().to_string())
            )
        };
        match subject {
            Some(Subject::Exec(command)) => {
                let base = folder(subjects).unwrap_or(workspace.root());
                format!("{tool}({})", exec_pattern(command, base, workspace))
            }
            Some(Subject::Read(path) | Subject::Search { folder: path, .. }) => {
                path_rule("read", path)
            }
            Some(Subject::Write(path)) => path_rule("edit", path),
            Some(Subject::Network(url)) => {
                format!("{tool}({})", host_of(url).unwrap_or_else(|| url.clone()))
            }
            // `agent(claude)`. Of several, one alone would not be enough.
            Some(Subject::External(name))
                if split_rule(name).1.is_some()
                    && !subjects[1..]
                        .iter()
                        .any(|s| matches!(s, Subject::External(_))) =>
            {
                name.clone()
            }
            _ => tool.to_string(),
        }
    }
}

/// The `cwd` of a shell call, which arrives as a Read subject beside the command.
fn folder(subjects: &[Subject]) -> Option<&Path> {
    subjects.iter().find_map(|subject| match subject {
        Subject::Read(path) => Some(path.as_path()),
        _ => None,
    })
}

/// The first files of each kind that a command finds by itself.
#[derive(Default)]
struct Found {
    /// The rule and the file.
    denied: Option<(String, String)>,
    asked: Option<(String, String)>,
    secret: Option<String>,
    outside: Option<String>,
    /// Why not all of it could be looked at.
    unsure: Option<&'static str>,
}

/// An error when a deny rule keeps this agent from being used at all, such as `agent(codex)`.
pub fn check_agent(name: &str, deny: &[String]) -> crate::Result<()> {
    let id = name.split('/').next().unwrap_or(name);
    let subject = format!("agent({id})");
    let covers = |rule: &&String| {
        let (tool, which) = split_rule(rule);
        (wildcard(tool, "agent") || wildcard(tool, &subject))
            && which.is_none_or(|which| wildcard(which, id))
    };
    match deny.iter().find(covers) {
        Some(rule) => Err(crate::Error::Permission(format!(
            "the agent {id} is denied by the rule `{rule}`"
        ))),
        None => Ok(()),
    }
}

fn describe(tool: &str, subject: &Subject, ws: &Workspace) -> String {
    match subject {
        Subject::Read(path) => format!("{tool}: read {}", ws.relative(path).display()),
        Subject::Search { folder, .. } => {
            let shown = ws.relative(folder);
            let shown = match shown.as_os_str().is_empty() {
                true => "this project".into(),
                false => shown.display().to_string(),
            };
            format!("{tool}: search {shown}")
        }
        Subject::Write(path) => {
            let verb = if tool == "edit" { "edit" } else { "write" };
            format!("{tool}: {verb} {}", ws.relative(path).display())
        }
        Subject::Exec(command) => format!("{tool}: run `{command}`"),
        Subject::Network(url) => format!("{tool}: fetch {url}"),
        Subject::Internal => tool.to_string(),
        Subject::External(name) => match split_rule(name) {
            // What is in the brackets is what it wants, in words.
            (_, Some(what)) => format!("{tool}: {what}"),
            _ => format!("{tool}: use {name}"),
        },
    }
}

/// The files that were changed although no agent may write them, each with the reason. For work that
/// a wrapped agent did without asking.
pub fn refused(
    rules: &PermissionConfig,
    changed: &[PathBuf],
    workspace: &Workspace,
) -> Vec<(PathBuf, String)> {
    let policy = Policy::new(Mode::AcceptEdits, rules.clone(), false);
    let reason =
        |path: &PathBuf| match policy.decide("edit", &[Subject::Write(path.clone())], workspace) {
            Decision::Deny(why) => Some((path.clone(), why)),
            _ => None,
        };
    changed.iter().filter_map(reason).collect()
}

/// Git and Varuna state, which only their own tools may change.
fn is_protected(path: &Path) -> bool {
    path.components().any(|c| {
        let part = c.as_os_str().to_string_lossy();
        // Windows finds `.git` under `.git.` too.
        let part = if cfg!(windows) {
            part.trim_end_matches(['.', ' '])
        } else {
            &part
        };
        part.eq_ignore_ascii_case(".git") || part.eq_ignore_ascii_case(STATE_DIR)
    })
}

/// A shell word as a path: `--file=x`, `-fx`, `@x` and `rev:x` name `x`.
fn word_paths(word: &str) -> impl Iterator<Item = &str> {
    let glued = word.strip_prefix('-').and_then(|flag| {
        let mut rest = flag.chars();
        rest.next().filter(|letter| *letter != '-')?;
        Some(rest.as_str())
    });
    // `C:/x` stays whole. It is also taken apart, in case it was `rev:/x`.
    let whole = word
        .split('=')
        .filter(|p| cfg!(windows) && p.as_bytes().get(1) == Some(&b':'));
    word.split(['=', ':'])
        .chain(whole)
        .chain(glued)
        .map(|p| p.trim_start_matches('@'))
        .filter(|p| !p.is_empty())
}

fn builtin_deny(subject: &Subject, base: &Path, ws: &Workspace) -> Option<String> {
    match subject {
        Subject::Read(path) | Subject::Write(path) | Subject::Search { folder: path, .. }
            if is_secret(&ws.relative(path)) =>
        {
            Some(format!("{} holds secrets", ws.relative(path).display()))
        }
        Subject::Write(path) if is_protected(&ws.relative(path)) => Some(format!(
            "{} is Git or Varuna state",
            ws.relative(path).display()
        )),
        Subject::Exec(command) => exec_deny(command, base, ws),
        _ => None,
    }
}

/// Root, home, a top-level system directory, or the workspace itself or above it.
fn is_wide_target(target: &str, base: &Path, ws: &Workspace) -> bool {
    let mut t = target;
    while let Some(shorter) = ["/*", "/.", "/"].iter().find_map(|end| t.strip_suffix(end)) {
        t = shorter;
    }
    if ["", "~", "$HOME", "${HOME}", "$PWD", "${PWD}", ".", ".."].contains(&t) {
        return true;
    }
    let named = shell::native(t);
    let mut parts = Path::new(named.as_ref()).components().peekable();
    let absolute = matches!(
        parts.peek(),
        Some(Component::Prefix(_) | Component::RootDir)
    );
    if absolute && parts.filter(|c| matches!(c, Component::Normal(_))).count() <= 1 {
        return true;
    }
    if dirs::home_dir().is_some_and(|home| home == Path::new(named.as_ref())) {
        return true;
    }
    ws.real(shell::place(base, t))
        .is_some_and(|p| ws.root().starts_with(p))
}

/// A `find` that deletes what it finds in a place as wide as that. In the workspace itself it may,
/// when it looks for something: `find . -name '*.pyc' -delete`.
fn find_deletes_widely(args: &[String], base: &Path, ws: &Workspace) -> bool {
    let removes = |word: &String| ["rm", "shred", "unlink"].contains(&program(word).as_str());
    let deletes = args
        .iter()
        .enumerate()
        .any(|(i, word)| match word.as_str() {
            "-delete" => true,
            "-exec" | "-execdir" | "-ok" | "-okdir" => {
                unwrap(&args[i + 1..]).first().is_some_and(removes)
            }
            _ => false,
        });
    let looks_for = |word: &String| {
        [
            "-name", "-iname", "-path", "-ipath", "-regex", "-iregex", "-size", "-empty", "-user",
        ]
        .contains(&word.as_str())
            || [
                "-newer", "-mtime", "-mmin", "-ctime", "-cmin", "-atime", "-amin",
            ]
            .iter()
            .any(|flag| word.starts_with(flag))
    };
    let picks = args.iter().any(looks_for);
    let own = |place: &str| ws.real(shell::place(base, place)).as_deref() == Some(ws.root());
    let named = args
        .iter()
        .skip_while(|a| ["-H", "-L", "-P"].contains(&a.as_str()))
        .take_while(|a| !a.starts_with(['-', '(', '!']));
    let mut places: Vec<&str> = named.map(String::as_str).collect();
    if places.is_empty() {
        places.push(".");
    }
    let mut wide = places
        .into_iter()
        .filter(|place| is_wide_target(place, base, ws));
    deletes && wide.any(|place| !(picks && own(place)))
}

fn exec_deny(command: &str, base: &Path, ws: &Workspace) -> Option<String> {
    if command.replace(char::is_whitespace, "").contains(":(){") {
        return Some("A fork bomb".into());
    }
    let mut segments = Vec::new();
    shell::all_segments(command, 0, &mut segments);
    // Where an earlier `cd` in the same command left us.
    let (mut in_wide, mut in_state) = (false, is_protected(&ws.relative(base)));
    for (segment, places) in shell::places(&segments, base) {
        let words = unwrap(&segment.words);
        let program = words.first().map(|w| program(w)).unwrap_or_default();
        let program = program.as_str();
        let args = words.get(1..).unwrap_or_default();
        let targets = || args.iter().filter(|a| !a.starts_with('-'));
        let short = |letter: char| {
            args.iter()
                .any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains(letter))
        };
        let recursive = short('r') || short('R') || args.iter().any(|a| a == "--recursive");

        let secret = |place: &PathBuf| secret_word(program, segment, place, ws);
        if let Some(secret) = places.iter().find_map(secret) {
            return Some(format!("`{secret}` holds secrets"));
        }
        for target in &segment.writes {
            if is_protected(Path::new(target)) || (in_state && target != "/dev/null") {
                return Some("Writing into Git or Varuna state".into());
            }
            if target.starts_with("/dev/sd") || target.starts_with("/dev/nvme") {
                return Some("Writing to a disk device".into());
            }
        }
        let find_acts = program == "find"
            && args
                .iter()
                .any(|a| ["-delete", "-exec", "-execdir"].contains(&a.as_str()));
        let mutates = find_acts
            || (program == "sed"
                && args
                    .iter()
                    .any(|a| a.starts_with("-i") || a.starts_with("--in-place")))
            || [
                "rm", "mv", "cp", "tee", "touch", "mkdir", "rmdir", "chmod", "chown", "ln",
                "truncate", "dd", "rsync", "install", "shred", "unlink",
            ]
            .contains(&program);
        if mutates
            && (in_state
                || args.iter().any(|a| {
                    word_paths(a).any(|p| is_protected(Path::new(p))) && !a.starts_with("--exclude")
                }))
        {
            return Some("Changing Git or Varuna state".into());
        }
        match program {
            "cd" => {
                let target = args.first().map_or("~", String::as_str);
                in_wide |= target == "/" || target.starts_with('~') || target.starts_with("$HOME");
                in_state |= is_protected(Path::new(target));
            }
            "rm" | "chmod" | "chown" if recursive => {
                if targets().any(|t| is_wide_target(t, base, ws) || (in_wide && t.contains('*'))) {
                    return Some(format!(
                        "Recursive `{program}` of a root, home or workspace directory"
                    ));
                }
            }
            "find" if find_acts => {
                if targets()
                    .next()
                    .is_some_and(|t| t == "/" || t == "~" || t == "$HOME")
                {
                    return Some("`find` that deletes or runs commands over root or home".into());
                }
                if find_deletes_widely(args, base, ws) {
                    return Some(
                        "`find` that deletes in a root, home or workspace directory".into(),
                    );
                }
            }
            "git" => {
                if let Some(why) = git_deny(args) {
                    return Some(why);
                }
            }
            "dd" if args
                .iter()
                .any(|a| a.starts_with("of=/dev/") && a != "of=/dev/null") =>
            {
                return Some("`dd` onto a device".into());
            }
            "shred" | "wipefs" | "fdisk" | "shutdown" | "reboot" | "halt" | "poweroff" => {
                return Some(format!("`{program}` is irreversible"));
            }
            p if p.starts_with("mkfs") => return Some("Formatting a filesystem".into()),
            _ => {}
        }
    }
    None
}

fn secret_word(program: &str, segment: &Segment, base: &Path, ws: &Workspace) -> Option<String> {
    let secret = |path: &str| {
        is_secret(Path::new(path))
            // A symlink with an innocent name.
            || ws.real(shell::place(base, path)).is_some_and(|p| is_secret(&p))
    };
    let args = unwrap(&segment.words).get(1..).unwrap_or_default();
    let words = match program {
        // These print their arguments; they open nothing.
        "echo" | "printf" => Vec::new(),
        "grep" | "egrep" | "fgrep" | "rg" => reads::searched(program, args),
        _ => args.iter().map(String::as_str).collect(),
    };
    words
        .into_iter()
        .chain(segment.reads.iter().map(String::as_str))
        .chain(segment.writes.iter().map(String::as_str))
        .flat_map(word_paths)
        .find(|p| secret(p))
        .map(String::from)
}

/// Words after `git`, past its global options.
fn git_command(args: &[String]) -> &[String] {
    let mut rest = args;
    while rest.first().is_some_and(|first| first.starts_with('-')) {
        rest = after_option(rest);
    }
    rest
}

/// Without the first word, a global option of git, and its value.
fn after_option(args: &[String]) -> &[String] {
    let with_value = ["-C", "-c", "--git-dir", "--work-tree", "--namespace"];
    let takes_value = args
        .first()
        .is_some_and(|a| with_value.contains(&a.as_str()));
    args.get(if takes_value { 2 } else { 1 }..)
        .unwrap_or_default()
}

fn git_deny(args: &[String]) -> Option<String> {
    let rest = git_command(args);
    let sub = rest.first()?.as_str();
    let args = &rest[1..];
    let destroys = |a: &String| {
        // git takes shortened flags too.
        ["--force", "--mirror", "--delete", "--prune"]
            .iter()
            .any(|f| a.starts_with(f) || (a.len() > 2 && f.starts_with(a.as_str())))
            || (a.starts_with('-') && !a.starts_with("--") && a.contains(['f', 'd']))
            || a.starts_with(['+', ':'])
    };
    match sub {
        "push" if args.iter().any(destroys) => Some("A forced or deleting `git push`".into()),
        "filter-branch" => Some("Rewriting history".into()),
        "reflog" if args.first().is_some_and(|a| a == "expire" || a == "delete") => {
            Some("Destroying the reflog".into())
        }
        _ => None,
    }
}

pub(crate) fn split_rule(rule: &str) -> (&str, Option<&str>) {
    match rule.split_once('(') {
        Some((name, rest)) => (name.trim(), Some(rest.strip_suffix(')').unwrap_or(rest))),
        None => (rule.trim(), None),
    }
}

/// `*` matches anything, `\*` is a literal star.
pub(crate) fn wildcard(pattern: &str, text: &str) -> bool {
    let regex = pattern
        .split("\\*")
        .map(|literal| {
            literal
                .split('*')
                .map(regex::escape)
                .collect::<Vec<_>>()
                .join(".*")
        })
        .collect::<Vec<_>>()
        .join("\\*");
    regex::Regex::new(&format!("(?s)^{regex}$")).is_ok_and(|r| r.is_match(text))
}

/// macOS and Windows find the same file under any case.
const FOLD_CASE: bool = cfg!(any(target_os = "macos", windows));

/// `app/[id]` as a path instead of a character class. `*` and `**` keep their meaning.
pub(crate) fn literal_brackets(pattern: &str) -> String {
    let mut out = String::new();
    for c in pattern.chars() {
        match c {
            '[' | ']' => out.extend(['[', c, ']']),
            c => out.push(c),
        }
    }
    out
}

fn fold(text: &str, fold: bool) -> String {
    if fold {
        text.to_lowercase()
    } else {
        text.into()
    }
}

/// A restriction also matches as plain text, and when the pattern is broken. An allow rule does
/// neither: a pattern read two ways would grant more than one of them says.
fn glob(pattern: &str, restrict: bool, fold_case: bool) -> impl Fn(&str) -> bool + use<> {
    let pattern = fold(pattern, fold_case);
    let build = |pattern: &str| {
        let glob = GlobBuilder::new(pattern).literal_separator(true).build();
        glob.map(|glob| glob.compile_matcher())
    };
    let mut globs = vec![build(&pattern)];
    if restrict {
        globs.push(build(&literal_brackets(&pattern)));
    }
    move |shown| {
        let shown = fold(shown, fold_case);
        let hit = |glob: &Result<GlobMatcher, _>| match glob {
            Ok(glob) => glob.is_match(&shown),
            Err(_) => restrict,
        };
        globs.iter().any(hit) || (restrict && pattern == shown)
    }
}

/// The path pattern of a rule, ready to be held against many files.
type PathRule = Box<dyn Fn(&Path, &Workspace) -> bool + Send>;

fn path_rule(pattern: &str, restrict: bool) -> PathRule {
    let pattern = shell::native(pattern.strip_prefix("./").unwrap_or(pattern));
    let absolute = Path::new(pattern.as_ref()).is_absolute();
    let hit = glob(&pattern, restrict, FOLD_CASE);
    Box::new(move |path, ws| {
        if absolute {
            return hit(&path.to_string_lossy());
        }
        let shown = ws.relative(path);
        // A copy that an agent works in is in there, and holds the same files.
        let copied = restrict && shown.starts_with(STATE_DIR);
        let mut names = std::iter::successors(Some(shown.components()), |name| {
            let mut rest = name.clone();
            rest.next().filter(|_| copied).map(|_| rest)
        });
        names.any(|name| hit(&name.as_path().to_string_lossy()))
    })
}

fn path_matches(pattern: &str, path: &Path, ws: &Workspace, restrict: bool) -> bool {
    path_rule(pattern, restrict)(path, ws)
}

/// The rules of a list whose tool part passes `names` and that say which files.
fn read_rules(rules: &[String], names: impl Fn(&str) -> bool) -> Vec<(String, PathRule)> {
    let files = |rule: &String| {
        let (name, pattern) = split_rule(rule);
        let pattern = pattern.filter(|_| names(name))?;
        Some((rule.clone(), path_rule(pattern, true)))
    };
    rules.iter().filter_map(files).collect()
}

/// Whether a file below `start` is kept from a tool that reads all it finds there. A rule about
/// `start` itself has had its say before the tool ran.
pub(crate) fn kept_from(
    tool: &str,
    rules: &[String],
    start: &Path,
    ws: &Workspace,
) -> impl Fn(&Path) -> bool + use<> {
    let decided = |rule: &String| split_rule(rule).1.is_some_and(|p| covers(p, start, ws));
    let open: Vec<String> = rules.iter().filter(|r| !decided(r)).cloned().collect();
    let rules = read_rules(&open, |name| name == "read" || wildcard(name, tool));
    let ws = ws.clone();
    move |path| rules.iter().any(|(_, covers)| covers(path, &ws))
}

/// Whether a deny or ask pattern covers this path or, for a directory, what is inside it.
fn covers(pattern: &str, path: &Path, ws: &Workspace) -> bool {
    // On another computer it may be one, and nobody looks.
    let is_folder = || elsewhere(path, ws.root()).is_some() || path.is_dir();
    path_matches(pattern, path, ws, true)
        || (is_folder() && path_matches(pattern, &path.join("*"), ws, true))
}

/// The same for a path from a shell command: as written, and where its symlinks lead.
fn covers_word(pattern: &str, path: &Path, ws: &Workspace) -> bool {
    covers(pattern, &plain(path), ws) || covers(pattern, &ws.place(path), ws)
}

/// Without `.` and `..`, as far as that goes without looking at links.
fn plain(path: &Path) -> PathBuf {
    let mut plain = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => drop(plain.pop()),
            part => plain.push(part),
        }
    }
    plain
}

/// Whether the pattern names something below `path`, which goes when `path` does.
/// shortcut: `**/x` names no place, so `rm -r dir` passes it; walk the directory if that matters.
fn reaches_below(pattern: &str, path: &Path, ws: &Workspace) -> bool {
    let pattern = shell::native(pattern.strip_prefix("./").unwrap_or(pattern));
    let pattern = fold(&pattern, FOLD_CASE);
    let place: PathBuf = Path::new(&pattern)
        .components()
        .take_while(|c| !c.as_os_str().to_string_lossy().contains(['*', '?', '{']))
        .collect();
    let path = ws.place(path);
    let path = fold(&ws.relative(&path).to_string_lossy(), FOLD_CASE);
    !path.is_empty() && place != Path::new(&path) && place.starts_with(path)
}

/// Whether a shell command writes what an `edit` rule covers. No pattern covers every file.
fn writes(pattern: Option<&str>, segments: &[Segment], base: &Path, ws: &Workspace) -> bool {
    shell::places(segments, base)
        .iter()
        .any(|(segment, places)| {
            let written = shell::written(segment);
            written.paths.iter().any(|path| {
                pattern.is_none_or(|pattern| {
                    places
                        .iter()
                        .map(|place| shell::place(place, &path.to_string_lossy()))
                        .any(|path| {
                            covers_word(pattern, &path, ws)
                                || (written.whole && reaches_below(pattern, &path, ws))
                        })
                })
            })
        })
}

/// The config that a shell command would change, if it can start programs.
fn written_config(command: &str, base: &Path, ws: &Workspace) -> Option<String> {
    let mut segments = Vec::new();
    shell::all_segments(command, 0, &mut segments);
    let places = shell::places(&segments, base);
    places.iter().find_map(|(segment, places)| {
        let written = shell::written(segment).paths;
        let mut paths = written.iter().flat_map(|path| {
            let word = path.to_string_lossy();
            places
                .iter()
                .map(move |place| shell::place(place, &word))
                .collect::<Vec<_>>()
        });
        let config = paths.find(|path| trust::starts_programs(path, ws));
        config.map(|path| ws.relative(&path).display().to_string())
    })
}

/// Whether the rule's tool part covers this call. `read` covers every read, `edit`/`write` every write.
fn names(name: &str, tool: &str, subject: &Subject) -> bool {
    wildcard(name, tool)
        || match subject {
            Subject::Read(_) | Subject::Search { .. } => name == "read",
            Subject::Write(_) => name == "edit" || name == "write",
            Subject::External(external) => wildcard(name, external),
            _ => false,
        }
}

/// `evil.com.` is `evil.com` to DNS, so it is to the rules.
pub(crate) fn without_final_dot(mut url: reqwest::Url) -> reqwest::Url {
    let host = url.host_str().and_then(|host| host.strip_suffix('.'));
    if let Some(host) = host.map(String::from) {
        // Fails only for addresses without a host.
        let _ = url.set_host(Some(&host));
    }
    url
}

fn plain_url(url: &str) -> Option<reqwest::Url> {
    reqwest::Url::parse(url).ok().map(without_final_dot)
}

fn host_of(url: &str) -> Option<String> {
    plain_url(url)?.host_str().map(String::from)
}

/// Deny and ask rules: match generously and fail closed.
fn restricts(rule: &str, tool: &str, subject: &Subject, base: &Path, ws: &Workspace) -> bool {
    let (name, pattern) = split_rule(rule);
    if let Subject::Exec(command) = subject {
        let mut segments = Vec::new();
        shell::all_segments(command, 0, &mut segments);
        // A `read(...)` rule also covers naming the file in a command, and `edit(...)` writing it.
        match (name, pattern) {
            ("read", Some(pattern)) => {
                return shell::places(&segments, base).iter().any(|(s, places)| {
                    let mut words = s.words.iter().chain(&s.reads).flat_map(|w| word_paths(w));
                    words.any(|word| {
                        let mut paths = places.iter().map(|place| shell::place(place, word));
                        paths.any(|path| covers_word(pattern, &path, ws))
                    })
                });
            }
            ("edit" | "write", pattern) => return writes(pattern, &segments, base, ws),
            _ => {}
        }
        return names(name, tool, subject)
            && pattern.is_none_or(|p| {
                wildcard(p, command.trim())
                    || segments.iter().any(|s| {
                        let words = unwrap(&s.words);
                        let mut plain = words.to_vec();
                        if let Some(first) = plain.first_mut() {
                            *first = program(first);
                        }
                        [&s.words, words, &plain]
                            .iter()
                            .any(|words| wildcard(p, &words.join(" ")))
                    })
            });
    }
    if !names(name, tool, subject) {
        return false;
    }
    let Some(pattern) = pattern else { return true };
    match subject {
        Subject::Read(path) | Subject::Write(path) | Subject::Search { folder: path, .. } => {
            covers(pattern, path, ws)
        }
        _ => grants(rule, tool, subject, ws),
    }
}

/// Allow rules for everything but shell commands.
fn grants(rule: &str, tool: &str, subject: &Subject, ws: &Workspace) -> bool {
    let (name, pattern) = split_rule(rule);
    if !names(name, tool, subject) {
        return false;
    }
    let Some(pattern) = pattern else { return true };
    match subject {
        Subject::Read(path) | Subject::Write(path) => path_matches(pattern, path, ws, false),
        // What was allowed is this folder with all that is in it.
        Subject::Search { folder, .. } => path_matches(pattern, folder, ws, false),
        Subject::Network(url) if pattern.contains('/') => {
            wildcard(pattern, url) || plain_url(url).is_some_and(|u| wildcard(pattern, u.as_str()))
        }
        Subject::Network(url) => {
            host_of(url).is_some_and(|host| wildcard(&pattern.to_lowercase(), &host))
        }
        // `agent(claude)` is both the rule and what the call asks for.
        Subject::External(external) => split_rule(external)
            .1
            .is_some_and(|what| wildcard(pattern, what)),
        _ => false,
    }
}

/// The rule that denies something here, when the command does not show whether it does that.
fn unchecked<'a>(deny: &'a [String], tool: &str, command: &str, base: &Path) -> Option<&'a String> {
    let mut segments = Vec::new();
    let clear = shell::all_segments(command, 0, &mut segments)
        && !shell::places(&segments, base)
            .iter()
            .any(|(segment, _)| shell::written(segment).unseen);
    deny.iter().find(|rule| {
        let (name, _) = split_rule(rule);
        !clear && (["read", "edit", "write"].contains(&name) || wildcard(name, tool))
    })
}

fn exec_patterns<'a>(rules: &[&'a String], tool: &str) -> Vec<Option<&'a str>> {
    rules
        .iter()
        .map(|r| split_rule(r))
        .filter(|(name, _)| wildcard(name, tool))
        .map(|(_, pattern)| pattern)
        .collect()
}

/// A rule without `*` that is this very command: somebody has seen it.
fn names_exactly(pattern: &str, command: &str) -> bool {
    !pattern.replace("\\*", "").contains('*') && wildcard(pattern, command.trim())
}

/// Whether the rules allow each part of the command that is not `harmless`.
fn exec_allowed(
    rules: &[&String],
    tool: &str,
    command: &str,
    base: &Path,
    ws: &Workspace,
    harmless: impl Fn(&Segment) -> bool,
) -> bool {
    let patterns = exec_patterns(rules, tool);
    let exact = |p: &str| names_exactly(p, command);
    if patterns.iter().any(|p| p.is_none_or(exact)) {
        return true;
    }
    let parsed = shell::parse(command);
    !parsed.opaque
        && !parsed.segments.is_empty()
        && shell::places(&parsed.segments, base)
            .iter()
            .all(|(s, places)| {
                let mut patterns = patterns.iter().flatten();
                patterns.any(|p| usual::covers(p, s, places, ws)) || harmless(s)
            })
}

/// The start of the command when what follows is usual, or a script of the project; otherwise exactly
/// the command.
fn exec_pattern(command: &str, base: &Path, ws: &Workspace) -> String {
    let parsed = shell::parse(command);
    let places = [base.to_path_buf()];
    if let [segment] = parsed.segments.as_slice()
        && !parsed.opaque
    {
        if let Some(start) = usual::start_of(segment, &places, ws) {
            return format!("{start}*");
        }
        let words: Vec<&str> = segment.words.iter().map(String::as_str).collect();
        // The star comes after a space: `npm run build*` would allow `npm run build:publish`.
        if let ["npm" | "pnpm" | "yarn" | "bun", "run", script, _, ..] = words[..]
            && script
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_:".contains(c))
            // Seen by others and hard to take back, so a dry run must not allow the real thing.
            && !["push", "publish", "deploy", "release"].iter().any(|w| script.contains(w))
            && usual::is_usual_script(segment, &places, ws)
        {
            return format!("{} run {script} *", words[0]);
        }
    }
    command.trim().replace('*', "\\*")
}

#[cfg(test)]
mod tests;
