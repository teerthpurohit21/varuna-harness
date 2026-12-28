//! Several agents inside one chat: named by the user with `@`, or started by the agent that leads it.

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

use super::consent::Consent;
use super::delegate::{skill_texts, still_trusted};
use super::purse::Purse;
use super::worker::ModelWorker;
use super::{Engine, Stop, TurnOutcome, describe, prompt, synthetic};
use crate::backends::{self, split};
use crate::config::{Config, Mode};
use crate::mcp::{local, server};
use crate::permissions::{Approval, Approver, Decision, Policy};
use crate::protocol::*;
use crate::swarm::{self, Job, TeamReport};
use crate::tools::{Registry, Subject, Tool, ToolCtx, ToolOutput};
use crate::verify::{Status, verdict};
use crate::workspace::Workspace;
use crate::{Error, Result};

pub(super) const NAME: &str = "agent";
const MAX_JOBS: usize = 8;
const CLOSE_LIMIT: Duration = Duration::from_secs(10);

/// Whether a word names something that can take a task.
pub(super) fn knows(name: &str, config: &Config) -> bool {
    match name.split_once('/') {
        Some((provider, model)) if !provider.contains(':') => {
            !model.is_empty() && backends::model::knows(provider, config)
        }
        _ => backends::agent(name).is_some(),
    }
}

async fn run(
    jobs: Vec<Job>,
    workspace: &Workspace,
    config: &Config,
    purse: &Purse,
    live: LiveSink,
    cancel: CancellationToken,
) -> Result<TeamReport> {
    still_trusted(workspace)?;
    let mut agents = backends::agents();
    for job in &jobs {
        let new = agents.iter().all(|a| a.id() != job.agent);
        if new && backends::agent(&job.agent).is_none() {
            let worker = ModelWorker::new(&job.agent, config, workspace, purse.clone());
            agents.push(Arc::new(worker));
        }
    }
    swarm::team(jobs, workspace, config, agents, live, cancel).await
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

/// Whether agents may change files. Shared by a chat turn and the tool its lead agent gets.
#[derive(Clone)]
pub(super) struct Gate {
    mode: Mode,
    /// The project wants an approved plan first. An agent may still look, or it could never make one.
    plan_pending: bool,
    /// The rules alone: allow, deny, or nothing said.
    rules: Policy,
    allowed: Arc<Mutex<HashSet<(String, bool)>>>,
    approver: Arc<dyn Approver>,
    live: LiveSink,
    workspace: Workspace,
}

impl Gate {
    /// For the agent that leads a turn. One that can ask before each change is not asked about here
    /// unless a rule says so, or saying hello would need a permission.
    pub async fn lead_access(
        &self,
        name: &str,
        asks: bool,
        cancel: &CancellationToken,
    ) -> Result<(DelegateAccess, Option<Value>)> {
        let names = [name.to_owned()];
        let unsure = !self.unsure(&names, true)?.is_empty();
        if asks && unsure && self.mode == Mode::Ask && !self.plan_pending {
            let permission = self.may_read(&names, cancel).await?;
            return Ok((DelegateAccess::Ask, permission));
        }
        self.access(&names, cancel).await
    }

    /// The agents that need a question first. A denied one is an error. In itself only writing needs
    /// one, and only in ask mode; a rule that says to ask always counts.
    fn unsure<'a>(&self, names: &'a [String], writes: bool) -> Result<Vec<&'a str>> {
        let mut rules = self.rules.clone();
        if !writes || self.mode != Mode::Ask {
            rules.allow_for_session(NAME.into());
        }
        let mut unsure: Vec<&str> = Vec::new();
        for name in names {
            let (id, _) = split(name);
            let subject = Subject::External(format!("{NAME}({id})"));
            match rules.decide(NAME, &[subject], &self.workspace) {
                Decision::Deny(why) => return Err(Error::Permission(why)),
                Decision::Ask(_) if !unsure.contains(&id) && !self.is_allowed(id, writes) => {
                    unsure.push(id);
                }
                _ => {}
            }
        }
        Ok(unsure)
    }

    /// The other agents cannot stop and ask, so the question comes once, before they start, and for
    /// all of them together. The second value is the question and its answer, for the record.
    pub async fn access(
        &self,
        names: &[String],
        cancel: &CancellationToken,
    ) -> Result<(DelegateAccess, Option<Value>)> {
        if self.plan_pending || self.mode == Mode::Plan {
            let permission = self.may_read(names, cancel).await?;
            if self.plan_pending {
                self.live
                    .notice("No plan is approved yet, so agents can only read.");
            }
            return Ok((DelegateAccess::ReadOnly, permission));
        }
        let unsure = self.unsure(names, true)?;
        if unsure.is_empty() {
            return Ok((DelegateAccess::WorkspaceWrite, None));
        }
        let what = "edit files and run build commands here";
        let (approval, record) = self.ask(names, &unsure, what, true, cancel).await?;
        let access = if let Approval::Deny(_) = approval {
            let who = unsure.join(" and ");
            self.live.notice(format!("{who} will only read this time."));
            DelegateAccess::ReadOnly
        } else {
            DelegateAccess::WorkspaceWrite
        };
        Ok((access, Some(record)))
    }

    /// For agents that will only read. A no leaves them nothing to do, so then they do not start.
    pub async fn may_read(
        &self,
        names: &[String],
        cancel: &CancellationToken,
    ) -> Result<Option<Value>> {
        let unsure = self.unsure(names, false)?;
        if unsure.is_empty() {
            return Ok(None);
        }
        let what = "read this project";
        match self.ask(names, &unsure, what, false, cancel).await? {
            (Approval::Deny(why), _) => Err(Error::Permission(format!(
                "{} was not started. {why}",
                unsure.join(" and ")
            ))),
            (_, record) => Ok(Some(record)),
        }
    }

    async fn ask(
        &self,
        names: &[String],
        unsure: &[&str],
        what: &str,
        writes: bool,
        cancel: &CancellationToken,
    ) -> Result<(Approval, Value)> {
        let rules: Vec<String> = unsure.iter().map(|id| format!("{NAME}({id})")).collect();
        let rule = rules.join(" ");
        let call = ToolCall {
            id: rule.clone(),
            name: NAME.into(),
            arguments: json!({"agents": names}),
        };
        let verb = if unsure.len() == 1 { "wants" } else { "want" };
        let reason = format!("{} {verb} to {what}", unsure.join(" and "));
        let approval = tokio::select! {
            () = cancel.cancelled() => return Err(Error::Cancelled),
            approval = self.approver.approve(&call, &reason, &rule) => approval,
        };
        let record =
            json!({"call_id": rule, "decision": format!("{approval:?}"), "reason": reason});
        if let Approval::Session(_) = approval {
            let mut allowed = self.allowed.lock().unwrap_or_else(PoisonError::into_inner);
            allowed.extend(unsure.iter().map(|id| ((*id).to_owned(), writes)));
        }
        Ok((approval, record))
    }

    /// Who may write may also read.
    fn is_allowed(&self, id: &str, writes: bool) -> bool {
        let allowed = self.allowed.lock().unwrap_or_else(PoisonError::into_inner);
        allowed.contains(&(id.to_owned(), true)) || allowed.contains(&(id.to_owned(), writes))
    }
}

/// What happened in a lead agent's tools, to be written to the session by the engine that owns it.
pub(super) enum Note {
    Team {
        call: ToolCall,
        result: Box<ToolResult>,
        permissions: Vec<Value>,
    },
    Permission {
        record: Value,
        /// A rule the user allowed for the rest of the chat.
        allowed: Option<String>,
    },
}

/// One more call is being worked on, until this is dropped.
pub(super) struct Running<'a>(&'a AtomicUsize);

impl<'a> Running<'a> {
    pub fn new(count: &'a AtomicUsize) -> Self {
        count.fetch_add(1, Relaxed);
        Self(count)
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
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
    lead: Option<Lead>,
}

impl TeamTool {
    pub fn new(config: Config, purse: Purse) -> Self {
        Self {
            config,
            purse,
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
                context: (!rules.is_empty()).then_some(rules),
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
        let mut permissions = Vec::new();
        permissions.extend(lead.gate.may_read(&readers, &ctx.cancel).await?);
        if !writers.is_empty() {
            let (granted, permission) = lead.gate.access(&writers, &ctx.cancel).await?;
            access = granted;
            permissions.extend(permission);
        }
        for job in &mut jobs {
            job.read_only |= access == DelegateAccess::ReadOnly;
        }
        let call = ToolCall {
            id: format!("team_{}", uuid::Uuid::new_v4().simple()),
            name: NAME.into(),
            arguments: json!({"tasks": jobs}),
        };
        let output = self.start(jobs, ctx).await;
        let result = match &output {
            Ok(output) => ToolResult {
                data: output.data.clone(),
                ..synthetic(&call.id, outcome(output.is_error), output.content.clone())
            },
            Err(error) => synthetic(&call.id, Outcome::Error, error.to_string()),
        };
        // The engine is gone only when the turn is over, and then nobody waits for this.
        let _ = lead.notes.send(Note::Team {
            call,
            result: Box::new(result),
            permissions,
        });
        output
    }

    async fn start(&self, jobs: Vec<Job>, ctx: &ToolCtx) -> Result<ToolOutput> {
        let report = run(
            jobs,
            &ctx.workspace,
            &self.config,
            &self.purse,
            ctx.live.clone(),
            ctx.cancel.clone(),
        )
        .await?;
        Ok(ToolOutput {
            content: report.text(),
            data: data(&report),
            is_error: !report.complete(),
            diff: None,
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
            return self.start(self.jobs(&args)?, ctx).await;
        };
        let _running = Running::new(&lead.running);
        self.lead_run(lead, args, ctx).await
    }
}

/// Offers the team tool to the agent that leads a turn, on a connection only this user can use.
pub(super) struct LeadServer {
    pub offered: OfferedTools,
    pub notes: UnboundedReceiver<Note>,
    stop: CancellationToken,
    task: JoinHandle<()>,
}

impl LeadServer {
    /// Waits for calls that are still being stopped, so no helper outlives its lead.
    pub async fn close(mut self) -> Vec<Note> {
        self.stop.cancel();
        if tokio::time::timeout(CLOSE_LIMIT, &mut self.task)
            .await
            .is_err()
        {
            self.task.abort();
        }
        let mut left = Vec::new();
        while let Ok(note) = self.notes.try_recv() {
            left.push(note);
        }
        left
    }
}

impl Drop for LeadServer {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Engine {
    pub(super) fn gate(&self) -> Gate {
        Gate {
            mode: self.policy.mode,
            plan_pending: self.policy.plan_pending,
            rules: Policy::new(Mode::AcceptEdits, self.policy.rules.clone(), false),
            allowed: Arc::clone(&self.agents_allowed),
            approver: Arc::clone(&self.approver),
            live: self.live.clone(),
            workspace: self.workspace.clone(),
        }
    }

    pub(super) fn serve_lead(&self, access: DelegateAccess) -> Result<LeadServer> {
        let mut listener = local::Listener::open()?;
        let address = listener.address().display().to_string();
        let running = Arc::new(AtomicUsize::new(0));
        let (sender, notes) = unbounded_channel();
        let mut registry = Registry::default();
        if access == DelegateAccess::Ask {
            registry.register(Arc::new(Consent {
                policy: Mutex::new(self.policy.clone()),
                approver: Arc::clone(&self.approver),
                running: Arc::clone(&running),
                notes: sender.clone(),
            }));
        }
        registry.register(Arc::new(TeamTool {
            config: self.config.clone(),
            purse: self.purse.clone(),
            lead: Some(Lead {
                gate: self.gate(),
                ceiling: access,
                running: Arc::clone(&running),
                notes: sender,
            }),
        }));
        let stop = CancellationToken::new();
        let ctx = server::context(self.workspace.clone(), self.live.clone(), stop.clone());
        let ends = stop.clone();
        let task = tokio::spawn(async move {
            let mut open = JoinSet::new();
            loop {
                tokio::select! {
                    () = ends.cancelled() => break,
                    Ok(stream) = listener.accept() => {
                        let (from, to) = tokio::io::split(stream);
                        // `lead_run` decides and asks, because the answer depends on the tasks.
                        let gate: server::Gate = Arc::new(|_, _| None);
                        open.spawn(server::serve(BufReader::new(from), to, registry.clone(), ctx.clone(), gate));
                    }
                }
            }
            while open.join_next().await.is_some() {}
        });
        Ok(LeadServer {
            offered: OfferedTools {
                command: std::env::current_exe()?,
                args: vec!["mcp".into(), "connect".into(), address],
                running,
            },
            notes,
            stop,
            task,
        })
    }

    /// Write what happened in a lead agent's tools to the ledger.
    pub(super) fn note(&mut self, note: Note) -> Result<()> {
        match note {
            Note::Team {
                call,
                result,
                permissions,
            } => {
                for permission in permissions {
                    self.session.append("permission", permission)?;
                }
                self.session.emit_call(&call)?;
                self.session.record_result(&result)?;
                self.bill_runs(&result.data)
            }
            Note::Permission { record, allowed } => {
                if let Some(rule) = allowed {
                    self.policy.allow_for_session(rule);
                }
                self.session.append("permission", record)?;
                Ok(())
            }
        }
    }

    pub(super) fn bill_runs(&mut self, data: &Value) -> Result<()> {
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
        self.route(Role::Edit, &names.join(" + "), "named_by_user")?;
        let (access, permission) = self.gate().access(&names, cancel).await?;
        if let Some(permission) = permission {
            self.session.append("permission", permission)?;
        }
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
        let report = run(
            jobs,
            &self.workspace,
            &self.config,
            &self.purse,
            self.live.clone(),
            cancel.clone(),
        )
        .await;
        let report = match report {
            Ok(report) => report,
            Err(error) => {
                let result = synthetic(&call.id, Outcome::Error, error.to_string());
                self.session.record_result(&result)?;
                return Err(error);
            }
        };
        let (text, data) = (report.text(), data(&report));
        self.session.record_result(&ToolResult {
            data: data.clone(),
            ..synthetic(&call.id, outcome(!report.complete()), text.clone())
        })?;
        self.bill_runs(&data)?;
        // The chat goes on from here, whoever answers next.
        self.push_answer(&text)?;
        self.live.send(LiveEvent::Text {
            text: report.answers(),
        });
        if cancel.is_cancelled() {
            return Ok(TurnOutcome {
                stop: Stop::Cancelled,
                text,
                changed: self.changed_this_turn().await,
                checks: Status::Inconclusive,
            });
        }
        let mut stop = if report.complete() {
            Stop::Done
        } else {
            Stop::AgentFailed
        };
        let changed = self.changed_this_turn().await;
        if changed.is_empty() && !self.unsnapshotted {
            return Ok(TurnOutcome {
                stop,
                text,
                changed,
                checks: Status::Skipped,
            });
        }
        let evidence = self.check_all(&changed, cancel).await?;
        let checks = verdict(&evidence);
        if checks == Status::Failed {
            // So that "fix it" is enough as the next message.
            self.push_user(&describe(&evidence), "verify")?;
            stop = Stop::VerifyFailed;
        }
        self.finish(stop, text, checks).await
    }
}
