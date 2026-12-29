//! Several agents inside one chat: named by the user with `@`, or started by the agent that leads it.

use std::collections::HashSet;
use std::path::PathBuf;
use std::pin::pin;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

use super::delegate::{skill_texts, still_trusted};
use super::purse::Purse;
use super::worker::ModelWorker;
use super::{Engine, Stop, TurnOutcome, describe, history, prompt, synthetic};
use crate::backends::{
    self,
    agent::{self, Approve},
    split,
};
use crate::config::{Config, Mode};
use crate::mcp::{local, server};
use crate::permissions::take_back::Change;
use crate::permissions::{Approval, Consent, Decision, Policy, Wish};
use crate::process::Family;
use crate::protocol::*;
use crate::swarm::{self, Audience, Job, TeamReport};
use crate::tools::{Registry, Subject, Tool, ToolCtx, ToolOutput};
use crate::verify::{Beside, Evidence, Status, verdict};
use crate::workspace::Workspace;
use crate::{Error, Result};

pub(super) const NAME: &str = "agent";
const MAX_JOBS: usize = 8;
const CLOSE_LIMIT: Duration = Duration::from_secs(10);
const STRANGER: &str =
    "a program that this agent did not start tried to ask in its name, and was refused";

/// Whether a word names something that can take a task.
pub(super) fn knows(name: &str, config: &Config) -> bool {
    match name.split_once('/') {
        Some((provider, model)) if !provider.contains(':') => {
            // In a rule these would stand for more than this one.
            let plain = |c: char| !c.is_whitespace() && !c.is_control() && !"*\\()".contains(c);
            !model.is_empty()
                && model.chars().all(plain)
                && backends::model::knows(provider, config)
        }
        _ => backends::agent(name).is_some(),
    }
}

/// `consent` is that of whoever gives out the work: the agents of a team ask in the same chat.
async fn run(
    jobs: Vec<Job>,
    audience: Audience,
    config: &Config,
    purse: &Purse,
    consent: &Consent,
    cancel: CancellationToken,
) -> Result<TeamReport> {
    let workspace = &consent.workspace;
    still_trusted(workspace)?;
    let mut agents = agents(consent);
    for job in &jobs {
        let new = agents.iter().all(|a| a.id() != job.agent);
        if new && backends::agent(&job.agent).is_none() {
            let worker = ModelWorker::new(&job.agent, config, purse.clone(), consent.clone());
            agents.push(Arc::new(worker));
        }
    }
    let live = consent.live.clone();
    swarm::team(jobs, audience, workspace, config, agents, live, cancel).await
}

/// The agents of this machine, for work whose questions go to whoever gave this consent.
pub fn agents(consent: &Consent) -> Vec<Arc<dyn AgentBackend>> {
    let agents = backends::agents().into_iter();
    agents.map(|agent| attended(agent, consent)).collect()
}

/// The same agent, with somebody to ask while it works in a team, if it can.
pub(super) fn attended(agent: Arc<dyn AgentBackend>, consent: &Consent) -> Arc<dyn AgentBackend> {
    let consent = consent.clone();
    Arc::new(Attended { agent, consent })
}

struct Attended {
    agent: Arc<dyn AgentBackend>,
    consent: Consent,
}

#[async_trait]
impl AgentBackend for Attended {
    fn id(&self) -> &str {
        self.agent.id()
    }

    fn family(&self) -> &str {
        self.agent.family()
    }

    fn available(&self) -> bool {
        self.agent.available()
    }

    fn prompt_limit(&self) -> usize {
        self.agent.prompt_limit()
    }

    async fn asks(&self) -> Asks {
        self.agent.asks().await
    }

    async fn run(
        &self,
        mut task: Delegation,
        live: LiveSink,
        cancel: CancellationToken,
    ) -> Result<DelegationResult> {
        let consent = self.consent.for_helper(&task.workdir, &live)?;
        let asks = self.agent.asks().await;
        let writes = task.access == DelegateAccess::WorkspaceWrite;
        let _bound = (asks == Asks::No || task.access != DelegateAccess::Ask)
            .then(|| self.consent.policy.bind(writes));
        match asks {
            Asks::No => return self.agent.run(task, live, cancel).await,
            Asks::Itself => {
                task.consent = Some(with_access(consent, task.access));
                return self.agent.run(task, live, cancel).await;
            }
            Asks::Tool => {}
        }
        let server = Server::open(consent, task.access, true, None).inspect_err(|e| {
            live.notice(format!("{} cannot ask you: {e}", self.id()));
        });
        // Without it the agent works all the same, and what needs a question is refused.
        let server = server.ok();
        task.tools = server.as_ref().map(|server| server.offered.clone());
        let result = self.agent.run(task, live, cancel).await;
        if let Some(server) = server {
            server.close().await;
        }
        result
    }
}

/// For the questions of an agent that was given this access.
pub(super) fn with_access(mut consent: Consent, access: DelegateAccess) -> Consent {
    consent.policy = match access {
        DelegateAccess::ReadOnly => consent.policy.in_mode(Mode::Plan),
        // It asks each time, so it goes by the mode of that moment.
        DelegateAccess::Ask => consent.policy,
        DelegateAccess::WorkspaceWrite => {
            consent.policy.rules.allow.extend(agent::builds());
            consent.policy.in_mode(Mode::AcceptEdits)
        }
    };
    consent
}

/// What the ledger needs from a finished team, as the tool's data.
fn data(report: &TeamReport) -> Value {
    let runs: Vec<Value> = report
        .swarm
        .tasks
        .iter()
        .flat_map(|t| t.attempts.iter().chain(&t.reviews))
        .map(|run| json!({"agent": run.agent, "status": run.status, "usage": run.usage}))
        .collect();
    json!({"runs": runs, "changed": report.landed, "swarm": report.swarm.id})
}

/// What an agent does once it has started.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Work {
    Reading,
    /// On a copy, and its changes come into the user's files at the end.
    InCopies,
    /// On the user's own files. `asks` when it can stop before a change and wait for the answer.
    Here {
        asks: bool,
    },
}

pub const UNASKED_IN_COPY: &str = "cannot ask, so it runs commands without asking";
const UNASKED_HERE: &str =
    "cannot ask, so it changes your files and runs commands here without asking";

impl Work {
    /// What an agent that cannot ask does then without a question.
    fn unasked(self) -> Option<&'static str> {
        match self {
            Self::Reading => None,
            Self::InCopies => Some(UNASKED_IN_COPY),
            Self::Here { .. } => Some(UNASKED_HERE),
        }
    }
}

/// Who wants to start them.
#[derive(Clone, Copy)]
enum By<'a> {
    /// The user named them, or the agent that leads the turn starts them.
    Name,
    /// A model with our own tools, with this call.
    Call(&'a ToolCall),
}

/// Whom a no was about, and its reason.
struct No {
    who: String,
    why: String,
}

/// Whether agents may start, and what they may do then. Shared by a chat turn and the tool that starts
/// others.
#[derive(Clone)]
pub struct Gate {
    pub(super) consent: Consent,
    /// Whom the user always lets start in this chat, also where a rule says to ask.
    allowed: Arc<Mutex<HashSet<String>>>,
    /// Which agents were named as working without a question, and what they do then.
    told: Arc<Mutex<HashSet<String>>>,
}

impl Gate {
    /// For the agent that leads a turn. What lets it start says nothing about its changes: one that can
    /// ask always gets what the mode on the screen says.
    pub async fn lead_access(
        &self,
        name: &str,
        asks: bool,
        cancel: &CancellationToken,
    ) -> Result<DelegateAccess> {
        let (names, work) = ([name.to_owned()], Work::Here { asks });
        if !asks || self.only_reading() {
            return self.access(&names, work, cancel).await;
        }
        self.may_start(&names, work, cancel).await?;
        Ok(match self.consent.policy.mode() {
            Mode::AcceptEdits => DelegateAccess::WorkspaceWrite,
            Mode::Ask => DelegateAccess::Ask,
            Mode::Plan => DelegateAccess::ReadOnly,
        })
    }

    /// For agents that would work without a question for each change. That question comes once, before
    /// they start, and for all of them together.
    pub(super) async fn access(
        &self,
        names: &[String],
        work: Work,
        cancel: &CancellationToken,
    ) -> Result<DelegateAccess> {
        let live = &self.consent.live;
        if self.only_reading() {
            self.may_start(names, Work::Reading, cancel).await?;
            if self.consent.policy.plan_pending {
                live.notice("No plan is approved yet, so agents can only read.");
            }
            return Ok(DelegateAccess::ReadOnly);
        }
        let wanted = each(names, work);
        Ok(match self.ask(&wanted, By::Name, cancel).await? {
            Some(No { who, .. }) => {
                let and_why = match (self.consent.approver.attended(), self.consent.policy.mode()) {
                    (true, _) => " this time.",
                    (false, Mode::Ask) => {
                        ", because nobody can be asked here. `--mode accept-edits` lets them change files."
                    }
                    (false, _) => {
                        ", because one of your rules says to ask first and nobody can be asked here."
                    }
                };
                live.notice(format!("{who} will only read{and_why}"));
                DelegateAccess::ReadOnly
            }
            None => DelegateAccess::WorkspaceWrite,
        })
    }

    /// Where a no leaves them nothing to do, so then they do not start.
    pub(super) async fn may_start(
        &self,
        names: &[String],
        work: Work,
        cancel: &CancellationToken,
    ) -> Result<()> {
        match self.ask(&each(names, work), By::Name, cancel).await? {
            Some(No { who, why }) => {
                Err(Error::Permission(format!("{who} was not started. {why}")))
            }
            None => Ok(()),
        }
    }

    /// For the agents in a call of a model that has our own tools.
    pub async fn call(&self, call: &ToolCall, cancel: &CancellationToken) -> Result<()> {
        // Before the question, which would be for nothing.
        swarm::can_copy(&self.consent.workspace).await?;
        let tasks = call.arguments["tasks"].as_array();
        let wanted = tasks.into_iter().flatten().map(|task| {
            let work = match task["read_only"].as_bool() {
                Some(true) => Work::Reading,
                _ => Work::InCopies,
            };
            (
                task["agent"].as_str().unwrap_or_default().trim().into(),
                work,
            )
        });
        let wanted: Vec<(String, Work)> = wanted.collect();
        let refused = match self.ask(&wanted, By::Call(call), cancel).await {
            Ok(None) => return Ok(()),
            Ok(Some(No { why, .. })) => return Err(Error::Permission(why)),
            Err(refused) => refused,
        };
        if let Error::Permission(why) = &refused {
            self.consent.record(call, "deny", why);
        }
        Err(refused)
    }

    /// Its mode holds at once, also in the middle of a turn.
    pub fn policy(&self) -> &Policy {
        &self.consent.policy
    }

    fn only_reading(&self) -> bool {
        self.consent.policy.only_reads()
    }

    /// Those that need a question first, each once. A denied one is an error.
    fn unsure(&self, wanted: &[(String, Work)], by: By) -> Result<Vec<(String, Work)>> {
        let mut unsure: Vec<(String, Work)> = Vec::new();
        for (name, work) in wanted {
            let id = split(name).0;
            let subject = Subject::External(format!("{NAME}({id})"));
            let rules = self.rules_for(*work, by);
            match rules.decide(NAME, &[subject], &self.consent.workspace) {
                Decision::Deny(why) => return Err(Error::Permission(why)),
                Decision::Ask(_) if !self.lock().contains(id) => {
                    match unsure.iter_mut().find(|(known, _)| known == id) {
                        Some((_, known)) if *known == Work::Reading => *known = *work,
                        Some(_) => {}
                        None => unsure.push((id.to_owned(), *work)),
                    }
                }
                _ => {}
            }
        }
        Ok(unsure)
    }

    fn rules_for(&self, work: Work, by: By) -> Policy {
        let policy = &self.consent.policy;
        if let By::Call(_) = by {
            return policy.clone();
        }
        let asks_later = matches!(work, Work::Reading | Work::Here { asks: true });
        let mut rules = match asks_later || policy.mode() != Mode::Ask {
            // Then only a rule that says to ask is a reason for a question.
            true => policy.with(NAME.into()),
            false => policy.clone(),
        };
        rules = rules.in_mode(Mode::AcceptEdits);
        // An agent may still look, or it could never make the plan.
        rules.plan_pending = false;
        rules
    }

    /// `None` when nobody said no.
    async fn ask(
        &self,
        wanted: &[(String, Work)],
        by: By<'_>,
        cancel: &CancellationToken,
    ) -> Result<Option<No>> {
        let no = self.question(wanted, by, cancel).await?;
        if no.is_none() {
            for (name, work) in wanted {
                let id = split(name).0;
                let silent = work.unasked().is_some() && asks_of(id, cancel).await? == Asks::No;
                if silent && let Some(what) = self.tell(id, *work) {
                    self.consent.live.notice(what);
                }
            }
        }
        Ok(no)
    }

    /// The line about an agent that cannot ask, once: nobody has to read it before every message.
    fn tell(&self, id: &str, work: Work) -> Option<String> {
        let what = format!("{id} {}.", work.unasked()?);
        let mut told = self.told.lock().unwrap_or_else(PoisonError::into_inner);
        told.insert(what.clone()).then_some(what)
    }

    async fn question(
        &self,
        wanted: &[(String, Work)],
        by: By<'_>,
        cancel: &CancellationToken,
    ) -> Result<Option<No>> {
        if self.unsure(wanted, by)?.is_empty() {
            return Ok(None);
        }
        let _turn = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(Error::Cancelled),
            turn = self.consent.turn.lock() => turn,
        };
        // The answer to somebody else's question may cover this one too.
        let unsure = self.unsure(wanted, by)?;
        if unsure.is_empty() {
            return Ok(None);
        }
        let ids: Vec<&str> = unsure.iter().map(|(id, _)| id.as_str()).collect();
        let rules: Vec<String> = ids.iter().map(|id| format!("{NAME}({id})")).collect();
        let rule = match self.consent.approver.attended() {
            true => rules.join(" "),
            // It stands in a list for the settings, and only when it would help there.
            false => {
                let helps = |rule: &String| {
                    let subject = [Subject::External(rule.clone())];
                    let rules = self.rules_for(Work::InCopies, by);
                    let workspace = &self.consent.workspace;
                    rules.useful_setting(NAME, &subject, workspace).is_some()
                };
                match rules.iter().all(helps) {
                    true => rules.join("\", \""),
                    false => String::new(),
                }
            }
        };
        let call = match by {
            By::Call(call) => call.clone(),
            By::Name => ToolCall {
                id: rule.clone(),
                name: NAME.into(),
                arguments: json!({"agents": ids}),
            },
        };
        let mut ways = Vec::new();
        for (id, work) in &unsure {
            let asks = asks_of(id, cancel).await?;
            if asks == Asks::No {
                // The question says it.
                self.tell(id, *work);
            }
            ways.push((id.as_str(), *work, asks));
        }
        let reason = says(&ways, self.consent.policy.mode());
        let for_later = |rule: &String| {
            let subject = Subject::External(rule.clone());
            self.consent.is_for_later(rule, &call, &[subject])
        };
        let wish = Wish {
            who: self.consent.who.clone(),
            call: call.clone(),
            reason: reason.clone(),
            more: String::new(),
            says: String::new(),
            rule: rule.clone(),
            lasts: self.consent.lasts(rules.iter().all(for_later)),
            replaces: None,
        };
        let approval = tokio::select! {
            () = cancel.cancelled() => return Err(Error::Cancelled),
            approval = self.consent.approver.approve(wish) => approval,
        };
        match approval {
            Approval::Once => self.consent.record(&call, "approved_once", &reason),
            Approval::Session(_) | Approval::Always(_) => {
                self.consent.record(&call, "approved_session", &rule);
                self.lock().extend(ids.iter().map(|id| (*id).to_owned()));
                for rule in rules {
                    self.consent.policy.allow_for_session(rule.clone());
                    if let Approval::Always(_) = approval {
                        let subject = Subject::External(rule.clone());
                        self.consent.keep(&rule, &call, &[subject]);
                    }
                }
            }
            Approval::Deny(why) => {
                self.consent.record(&call, "denied_by_user", &why);
                let who = ids.join(" and ");
                return Ok(Some(No { who, why }));
            }
        }
        Ok(None)
    }

    fn lock(&self) -> MutexGuard<'_, HashSet<String>> {
        self.allowed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The agents it does not ask about again, as rules.
    pub fn rules(&self) -> Vec<String> {
        let mut rules: Vec<_> = self
            .lock()
            .iter()
            .map(|id| format!("{NAME}({id})"))
            .collect();
        rules.sort();
        rules
    }

    /// `rule` as a question of this gate has named it.
    pub fn forget(&self, rule: &str) {
        let covers = |id: &String| rule == format!("{NAME}({id})") || rule == NAME;
        self.lock().retain(|id| !covers(id));
    }
}

async fn asks_of(id: &str, cancel: &CancellationToken) -> Result<Asks> {
    tokio::select! {
        () = cancel.cancelled() => Err(Error::Cancelled),
        asks = backends::asks(id) => Ok(asks),
    }
}

fn each(names: &[String], work: Work) -> Vec<(String, Work)> {
    names.iter().map(|name| (name.clone(), work)).collect()
}

/// What a yes lets them do. What they do without another question has to be in it.
pub(super) fn says(starting: &[(&str, Work, Asks)], mode: Mode) -> String {
    let who = |is: &dyn Fn(Work, Asks) -> bool| -> Vec<&str> {
        let those = starting.iter().filter(|(_, work, asks)| is(*work, *asks));
        those.map(|(id, ..)| *id).collect()
    };
    let all = who(&|_, _| true);
    let mut text = vec![match all.len() {
        1 => format!("{} wants to start", all[0]),
        _ => format!("{} want to start", listed(&all)),
    }];
    let mut say = |those: Vec<&str>, one: &str, more: &str| {
        let (whole, alone) = (those.len() == all.len(), those.len() == 1);
        let what = if alone { one } else { more };
        match (whole, alone) {
            _ if those.is_empty() => {}
            (true, true) => text.push(format!("It {what}")),
            (true, false) => text.push(format!("They {what}")),
            (false, _) => text.push(format!("{} {what}", listed(&those))),
        }
    };
    say(
        who(&|work, _| work == Work::InCopies),
        "changes files in its own copy of the project, and the result comes into your files",
        "change files, each in its own copy of the project, and the result comes into your files",
    );
    say(
        who(&|work, asks| work == Work::InCopies && asks == Asks::Tool),
        "still asks before every command that is not an ordinary build or test",
        "still ask before every command that is not an ordinary build or test",
    );
    say(
        who(&|work, asks| work == Work::InCopies && asks == Asks::Itself),
        "runs commands in a sandbox where they change only its copy, and asks before one that needs more",
        "run commands in a sandbox where they change only their copies, and ask before one that needs more",
    );
    say(
        who(&|work, asks| work == Work::InCopies && asks == Asks::No),
        UNASKED_IN_COPY,
        "cannot ask, so they run commands without asking",
    );
    say(
        who(&|work, _| work == Work::Here { asks: false }),
        UNASKED_HERE,
        "cannot ask, so they change your files and run commands here without asking",
    );
    // Only the one that leads a turn works here and asks, so there is never more than one.
    let here = |asks| match (mode, asks) {
        (Mode::AcceptEdits, Asks::Itself) => {
            "changes your files without asking, runs commands in a sandbox where they change only this project, and asks before one that needs more"
        }
        (Mode::AcceptEdits, _) => {
            "changes your files without asking, and still asks before every command that is not an ordinary build or test"
        }
        _ => "asks before each change",
    };
    for way in [Asks::Tool, Asks::Itself] {
        let those = who(&|work, asks| work == Work::Here { asks: true } && asks == way);
        say(those, here(way), here(way));
    }
    say(
        who(&|work, _| work == Work::Reading),
        "only reads",
        "only read",
    );
    text.join(". ")
}

/// `claude, codex and agy`.
fn listed(names: &[&str]) -> String {
    match names {
        [first @ .., last] if !first.is_empty() => format!("{} and {last}", first.join(", ")),
        _ => names.concat(),
    }
}

/// What a lead agent's tools did, to be written to the session by the engine that owns it.
pub(super) struct Note {
    call: ToolCall,
    result: Box<ToolResult>,
}

/// What the tool needs when a vendor agent calls it, past the engine's own pipeline.
struct Lead {
    gate: Gate,
    /// Helpers get no more than their lead has.
    ceiling: DelegateAccess,
    running: Arc<AtomicUsize>,
    notes: UnboundedSender<Note>,
}

/// Lets a model or a leading agent hand out tasks, all at the same time.
pub(super) struct TeamTool {
    config: Config,
    purse: Purse,
    consent: Consent,
    lead: Option<Lead>,
}

impl TeamTool {
    pub fn new(config: Config, purse: Purse, consent: Consent) -> Self {
        Self {
            config,
            purse,
            consent,
            lead: None,
        }
    }

    fn jobs(&self, args: &Value) -> Result<Vec<Job>> {
        let text = |item: &Value, key: &str| {
            let value = item.get(key).and_then(Value::as_str).unwrap_or_default();
            value.trim().to_owned()
        };
        let items = args.get("tasks").and_then(Value::as_array);
        let items = items.map_or(&[][..], Vec::as_slice);
        if items.is_empty() || items.len() > MAX_JOBS {
            return Err(Error::tool(format!(
                "`tasks` must be a list of 1 to {MAX_JOBS} tasks, each with `agent` and `task`."
            )));
        }
        let mut jobs = Vec::new();
        for item in items {
            let (agent, task) = (text(item, "agent"), text(item, "task"));
            if task.is_empty() {
                return Err(Error::tool("Every task needs a `task`: what to do."));
            }
            if !knows(&agent, &self.config) {
                return Err(Error::tool(format!(
                    "There is no agent '{agent}'. Use {}, one of them with a model such as claude:haiku, or provider/model.",
                    installed().join(", ")
                )));
            }
            let rules = skill_texts(prompt::skills_for(&task)).join("\n\n");
            jobs.push(Job {
                agent,
                task,
                read_only: item.get("read_only").and_then(Value::as_bool) == Some(true),
                after: 0,
                context: (!rules.is_empty()).then_some(rules),
                enclosed: Vec::new(),
            });
        }
        Ok(jobs)
    }

    async fn lead_run(&self, lead: &Lead, args: Value, ctx: &ToolCtx) -> Result<ToolOutput> {
        let mut jobs = self.jobs(&args)?;
        let mut access = lead.ceiling;
        let (mut readers, mut writers) = (Vec::new(), Vec::new());
        for job in &jobs {
            let reads = job.read_only || access == DelegateAccess::ReadOnly;
            let names = if reads { &mut readers } else { &mut writers };
            names.push(job.agent.clone());
        }
        let gate = &lead.gate;
        swarm::can_copy(&gate.consent.workspace).await?;
        gate.may_start(&readers, Work::Reading, &ctx.cancel).await?;
        if !writers.is_empty() {
            access = gate.access(&writers, Work::InCopies, &ctx.cancel).await?;
        }
        for job in &mut jobs {
            job.read_only |= access == DelegateAccess::ReadOnly;
        }
        let call = ToolCall {
            id: format!("team_{}", uuid::Uuid::new_v4().simple()),
            name: NAME.into(),
            arguments: json!({"tasks": jobs}),
        };
        let output = self.start(jobs, &ctx.cancel).await;
        let result = match &output {
            Ok(output) => ToolResult {
                data: output.data.clone(),
                ..synthetic(&call.id, outcome(output.is_error), output.content.clone())
            },
            Err(error) => synthetic(&call.id, Outcome::Error, error.to_string()),
        };
        // The engine is gone only when the turn is over, and then nobody waits for this.
        let _ = lead.notes.send(Note {
            call,
            result: Box::new(result),
        });
        output
    }

    async fn start(&self, jobs: Vec<Job>, cancel: &CancellationToken) -> Result<ToolOutput> {
        let report = run(
            jobs,
            Audience::Lead,
            &self.config,
            &self.purse,
            &self.consent,
            cancel.clone(),
        )
        .await?;
        Ok(ToolOutput {
            content: report.text(),
            data: data(&report),
            is_error: !report.complete(),
            ..ToolOutput::default()
        })
    }
}

fn outcome(is_error: bool) -> Outcome {
    if is_error {
        Outcome::Error
    } else {
        Outcome::Success
    }
}

fn installed() -> Vec<String> {
    let agents = backends::agents();
    let agents = agents.iter().filter(|a| a.available());
    agents.map(|a| a.id().to_owned()).collect()
}

#[async_trait]
impl Tool for TeamTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: NAME.into(),
            description: format!(
                "Give tasks to other coding agents and models. All tasks of one call run at the same time, so put \
                independent ones in one call; it returns when all are done. Use it when the user asks for other agents or \
                models, or when the work has large independent parts. An agent cannot see this conversation: put every fact \
                it needs in `task`. Each works in its own copy of the files as they are now, and what it changes is put into \
                the real files at the end, so give tasks that touch different files. Installed here: {}.",
                installed().join(", ")
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tasks": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": MAX_JOBS,
                        "items": {
                            "type": "object",
                            "properties": {
                                "agent": {
                                    "type": "string",
                                    "description": "claude, codex or agy; one with a model, such as claude:haiku; or provider/model. Name a model only when the user did, or to use a cheaper one for simple work."
                                },
                                "task": {"type": "string", "description": "What to do, complete on its own."},
                                "read_only": {"type": "boolean", "description": "True for research, reviews and second opinions."}
                            },
                            "required": ["agent", "task"]
                        }
                    }
                },
                "required": ["tasks"]
            }),
        }
    }

    fn subjects(&self, args: &Value, _workspace: &Workspace) -> Result<Vec<Subject>> {
        let mut names: Vec<String> = Vec::new();
        for job in self.jobs(args)? {
            let name = format!("{NAME}({})", split(&job.agent).0);
            if !names.contains(&name) {
                names.push(name);
            }
        }
        Ok(names.into_iter().map(Subject::External).collect())
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput> {
        let Some(lead) = &self.lead else {
            return self.start(self.jobs(&args)?, &ctx.cancel).await;
        };
        let _running = Running::new(&lead.running);
        self.lead_run(lead, args, ctx).await
    }
}

/// Our tools for one agent, on a connection that only its own processes can use.
struct Server {
    offered: OfferedTools,
    stop: CancellationToken,
    task: JoinHandle<()>,
}

impl Server {
    /// `approves` for an agent that asks before it goes on.
    fn open(
        consent: Consent,
        access: DelegateAccess,
        approves: bool,
        team: Option<TeamTool>,
    ) -> Result<Self> {
        let consent = with_access(consent, access);
        let stop = CancellationToken::new();
        let ctx = server::context(
            consent.workspace.clone(),
            consent.live.clone(),
            stop.clone(),
        );
        let lead = team.as_ref().and_then(|team| team.lead.as_ref());
        let running = lead.map_or_else(Arc::default, |lead| Arc::clone(&lead.running));
        let mut registry = Registry::default();
        if let Some(team) = team {
            registry.register(Arc::new(team));
        }
        if approves {
            let running = Arc::clone(&running);
            registry.register(Arc::new(Approve { consent, running }));
        }
        let mut listener = local::Listener::open()?;
        let address = listener.address().display().to_string();
        let ends = stop.clone();
        let family = Family::default();
        let agent = family.clone();
        let task = tokio::spawn(async move {
            let mut open = JoinSet::new();
            loop {
                tokio::select! {
                    () = ends.cancelled() => break,
                    Ok((stream, peer)) = listener.accept() => {
                        let (from, to) = tokio::io::split(stream);
                        // The tools decide and ask themselves, because the answer depends on what is in the call.
                        let gate: server::Gate = Arc::new(|_, _| None);
                        let (registry, ctx) = (registry.clone(), ctx.clone());
                        let (agent, ends) = (agent.clone(), ends.clone());
                        open.spawn(async move {
                            // Another agent can find the address in the list of processes.
                            let is_own = async {
                                match peer {
                                    Some(pid) => agent.has(pid).await,
                                    None => false,
                                }
                            };
                            match ends.run_until_cancelled(is_own).await {
                                Some(true) => server::serve(BufReader::new(from), to, registry, ctx, gate).await?,
                                Some(false) => ctx.live.notice(STRANGER),
                                None => {}
                            }
                            Ok::<_, Error>(())
                        });
                    }
                }
            }
            while open.join_next().await.is_some() {}
        });
        Ok(Self {
            offered: OfferedTools {
                command: std::env::current_exe()?,
                args: vec!["mcp".into(), "connect".into(), address],
                approves,
                running,
                family,
            },
            stop,
            task,
        })
    }

    /// Waits for calls that are still being stopped, so no helper outlives its lead.
    async fn close(mut self) {
        self.stop.cancel();
        if tokio::time::timeout(CLOSE_LIMIT, &mut self.task)
            .await
            .is_err()
        {
            self.task.abort();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

/// What the agent that leads a turn is offered.
pub(super) struct LeadServer {
    pub offered: OfferedTools,
    pub notes: UnboundedReceiver<Note>,
    server: Server,
}

impl LeadServer {
    pub async fn close(mut self) -> Vec<Note> {
        self.server.close().await;
        let mut left = Vec::new();
        while let Ok(note) = self.notes.try_recv() {
            left.push(note);
        }
        left
    }
}

impl Engine {
    pub fn gate(&self) -> Gate {
        Gate {
            consent: self.consent(),
            allowed: Arc::clone(&self.agents_allowed),
            told: Arc::clone(&self.agents_told),
        }
    }

    /// The same chat was open before, and what the user allowed until it ends still holds.
    pub fn go_on_from(&self, before: &Gate) {
        for rule in before.consent.policy.session_rules() {
            self.policy.allow_for_session(rule);
        }
        self.gate().lock().extend(before.lock().iter().cloned());
    }

    pub(super) fn team_tool(&self) -> TeamTool {
        TeamTool::new(self.config.clone(), self.purse.clone(), self.consent())
    }

    /// `asks` when the agent can stop before a change and wait for the answer.
    pub(super) fn serve_lead(&self, access: DelegateAccess, asks: bool) -> Result<LeadServer> {
        let (sender, notes) = unbounded_channel();
        let team = TeamTool {
            lead: Some(Lead {
                gate: self.gate(),
                ceiling: access,
                running: Arc::default(),
                notes: sender,
            }),
            ..self.team_tool()
        };
        let server = Server::open(self.consent(), access, asks, Some(team))?;
        Ok(LeadServer {
            offered: server.offered.clone(),
            notes,
            server,
        })
    }

    /// Write what happened in a lead agent's tools to the ledger.
    pub(super) fn note(&mut self, note: Note) -> Result<()> {
        self.record_decided()?;
        self.session.emit_call(&note.call)?;
        self.session.record_result(&note.result)?;
        self.record_team(&note.result.data)
    }

    /// What a team changed and what it used.
    pub(super) fn record_team(&mut self, data: &Value) -> Result<()> {
        let changed = data["changed"].as_array().into_iter().flatten();
        let changed = changed.filter_map(|file| Some(self.workspace.root().join(file.as_str()?)));
        self.wrote.extend(changed.collect::<Vec<_>>());
        // What models used is known request by request, also when their run failed.
        self.record_owed()?;
        for run in data["runs"].as_array().into_iter().flatten() {
            let agent = run["agent"].as_str().unwrap_or(NAME);
            if !agent.contains('/') {
                // An agent that did not say what it used is still recorded.
                let usage = serde_json::from_value(run["usage"].clone()).unwrap_or_default();
                self.bill_agent(agent, usage, Duration::ZERO)?;
            }
        }
        Ok(())
    }

    /// A message that names its agents: each does its part, all at once.
    pub(super) async fn team_turn(
        &mut self,
        input: &str,
        mut jobs: Vec<Job>,
        cancel: &CancellationToken,
    ) -> Result<TurnOutcome> {
        swarm::can_copy(&self.workspace).await?;
        if !self.trusted {
            return Err(Error::Trust(
                "agents load this project's own hooks and MCP servers. Run `varuna trust` here first if you trust it".into(),
            ));
        }
        let chat = self.chat_since(None);
        for job in &mut jobs {
            let parts = job.context.take().into_iter().chain(chat.clone());
            let skills = prompt::skills_for(&job.task);
            self.show_skills(&job.agent, &skills);
            let parts: Vec<String> = parts.chain(skill_texts(skills)).collect();
            job.context = (!parts.is_empty()).then(|| parts.join("\n\n"));
        }
        self.push_user(input, "user")?;
        let names: Vec<String> = jobs.iter().map(|j| j.agent.clone()).collect();
        let called = swarm::names(names.iter().map(String::as_str));
        self.route(Role::Edit, &called.join(" + "), "named_by_user")?;
        let access = self.gate().access(&names, Work::InCopies, cancel).await;
        self.record_decided()?;
        let access = access?;
        if access == DelegateAccess::ReadOnly {
            jobs.iter_mut().for_each(|job| job.read_only = true);
        } else {
            self.ensure_checkpoint(input).await?;
        }
        let call = ToolCall {
            id: format!("team_{}", uuid::Uuid::new_v4().simple()),
            name: NAME.into(),
            arguments: json!({"tasks": jobs}),
        };
        self.session.emit_call(&call)?;
        let consent = self.consent();
        let report = {
            let (config, purse) = (&self.config, &self.purse);
            let mut run = pin!(run(
                jobs,
                Audience::User,
                config,
                purse,
                &consent,
                cancel.clone()
            ));
            loop {
                tokio::select! {
                    report = &mut run => break report,
                    // Written down right away, so a crash does not lose what the user allowed.
                    Some(decided) = self.decided.recv() => {
                        self.session.append("permission", decided)?;
                    }
                    Some(done) = self.reports.next() => self.reports.write(&done, &mut self.session)?,
                }
            }
        };
        self.record_decided()?;
        let report = match report {
            Ok(report) => report,
            Err(error) => {
                self.landed(None, Beside::default(), &[]).await?;
                let result = synthetic(&call.id, Outcome::Error, error.to_string());
                self.session.record_result(&result)?;
                return Err(error);
            }
        };
        let (change, beside) = (report.change.clone(), report.beside.clone());
        let changed = self.landed(change, beside, &report.landed).await?;
        let (text, data, complete) = (report.text(), data(&report), report.complete());
        self.session.record_result(&ToolResult {
            data: data.clone(),
            ..synthetic(&call.id, outcome(!complete), text.clone())
        })?;
        self.record_team(&data)?;
        // The chat goes on from here, whoever answers next.
        self.push_answer(&text, report.kept.as_deref().unwrap_or_default())?;
        if let Some(text) = report.kept {
            self.live.send(LiveEvent::Text { text });
        }
        if cancel.is_cancelled() {
            return Ok(TurnOutcome {
                stop: Stop::Cancelled,
                text,
                changed,
                checks: Status::Inconclusive,
                unclear: false,
                uncovered: Vec::new(),
            });
        }
        let mut stop = if complete {
            Stop::Done
        } else {
            Stop::AgentFailed
        };
        if changed.is_empty() {
            return Ok(TurnOutcome {
                stop,
                text,
                changed,
                checks: Status::Skipped,
                unclear: false,
                uncovered: Vec::new(),
            });
        }
        // To see whether a file moves during the checks.
        self.changed_this_turn().await;
        let evidence = self.check_all(&changed, cancel).await?;
        let checks = verdict(&evidence);
        let failed =
            |e: &Evidence| e.rejects() || e.status == Status::FailedBefore || e.is_unclear();
        if evidence.iter().any(failed) {
            // So that "fix it" is enough as the next message.
            self.push_user(&describe(&evidence), "verify")?;
        }
        if checks == Status::Failed {
            stop = Stop::VerifyFailed;
        }
        let done = self.finish(stop, text, checks).await?;
        if let Some(after) = report.change.and_then(|change| change.after) {
            self.note_checks(after).await?;
        }
        Ok(TurnOutcome { changed, ..done })
    }

    /// What the checks said about the team's work, which is in the session already. They change nothing
    /// themselves, and what somebody did to the files meanwhile is not the team's.
    async fn note_checks(&mut self, after: String) -> Result<()> {
        let noted = self.before.ended(&after).await;
        self.session.append("checkpoint", json!({"id": after}))?;
        let nothing = Change {
            before: after.clone(),
            after: Some(after),
        };
        self.record_change(&nothing, Some(&noted), None)
    }

    /// Only what came from the team belongs to the message. What the user did to the files while it
    /// worked is theirs, so undo leaves it. Returns the files of the project that the team changed.
    async fn landed(
        &mut self,
        change: Option<Change>,
        beside: Beside,
        files: &[PathBuf],
    ) -> Result<Vec<PathBuf>> {
        let after = match change.as_ref().and_then(|change| change.after.as_ref()) {
            Some(after) => Some(self.before.ended(after).await),
            None => None,
        };
        // From here on without a break: files that the team has changed must not look like somebody
        // else's in a session that ends in the middle of this.
        let start = self.undo_from.take();
        if let Some(start) = start {
            let nothing = change.is_some() || files.is_empty();
            let noted = nothing.then(|| self.before.untouched());
            let change = Change {
                before: start.clone(),
                after: nothing.then_some(start),
            };
            self.record_change(&change, noted.as_ref(), None)?;
        }
        if let Some(change) = change {
            let history = history::of(self.session.events());
            let begun = json!({"id": change.before, "noted": beside.noted()});
            self.session.append("checkpoint", begun)?;
            self.record_change(&change, after.as_ref(), None)?;
            let before = Some(&*change.before);
            self.before.start_with(before, beside, history).await;
            self.checkpoint = Some(change.before);
        }
        let inside = files.iter().filter(|file| file.is_relative());
        Ok(inside
            .map(|file| self.workspace.root().join(file))
            .collect())
    }
}
