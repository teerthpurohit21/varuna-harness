//! The step loop. One engine; the REPL, `run`, eval and editor clients only render its events.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_util::sync::CancellationToken;

use crate::agents::yama;
use crate::config::{Config, Mode};
use crate::extend::hooks::Hooks;
use crate::extend::skills::SkillSet;
use crate::files::Files;
use crate::pending::Pending;
use crate::permissions::take_back::Change;
use crate::permissions::{Approver, Consent, Policy, Saved, checkpoint};
use crate::protocol::*;
use crate::redaction::redact_text;
use crate::session::{Event, Session, SessionStore};
use crate::swarm::Job;
use crate::tools::background::Commands;
use crate::tools::{Format, Registry, SharedState, Todo};
use crate::vcs::forge::untrusted;
use crate::verify::{Before, Evidence, Ladder, Noted, Rung, Status, verdict};
use crate::workspace::Workspace;
use crate::{Error, Result, extend, mcp, tools};

mod ahead;
mod allowed;
mod aside;
mod attached;
mod behind;
pub mod context;
mod delegate;
mod facts;
mod graph_tool;
mod held;
mod history;
mod instructions;
mod lead;
mod media;
mod mention;
mod model;
mod old;
mod own;
mod past;
mod patience;
mod pipeline;
pub mod prompt;
mod purse;
mod reports;
pub mod review;
pub mod router;
mod shorten;
pub mod shown;
mod size;
mod spoken;
mod steer;
mod summary;
mod team;
pub mod undo;
mod worker;

pub use aside::Aside;
pub use behind::{Client, in_a_line};
pub(crate) use delegate::installed;
use held::Uncovered;
use instructions::Instructions;
pub use lead::Starts;
pub use own::is_own;
use router::Router;
pub use shorten::Compacted;
use size::Measured;
use steer::Said;
pub use summary::PURPOSE as SUMMARY;
pub use team::{Gate, UNASKED_IN_COPY, agents};

/// Same call with the same result this many times in a row is refused; twice that ends the turn.
const MAX_REPEATS: usize = 3;
const REPO_MAP_TOKENS: usize = 1_200;
const MAX_LESSONS: usize = 5;
/// How much of the chat an agent is told about, in bytes. The newest part is kept.
const MAX_CHAT: usize = 16_000;
/// How many files a warning names.
const MAX_OTHERS: usize = 5;
/// Startup never waits longer than this for the index; it keeps building in the background.
const INDEX_WAIT: Duration = Duration::from_millis(1_500);
const PLAN_APPROVED: &str = "plan_approved";

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stop {
    Done,
    /// Still failing its checks after every allowed attempt.
    VerifyFailed,
    StepLimit,
    /// The turn cost more than `max_turn_usd`.
    Budget,
    /// The model declined to answer.
    Refused,
    /// The reply kept hitting the output limit.
    CutOff,
    NoProgress,
    AgentFailed,
    Cancelled,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct TurnOutcome {
    pub stop: Stop,
    pub text: String,
    pub changed: Vec<PathBuf>,
    pub checks: Status,
    /// A check fails, and nobody knows whether it did before this change.
    pub unclear: bool,
    /// What else is not as it was, although no snapshot has it, so that undo cannot bring it back.
    pub uncovered: Vec<PathBuf>,
}

pub struct Options {
    pub workspace: Workspace,
    pub config: Config,
    pub trusted: bool,
    pub store: SessionStore,
    pub resume: Option<String>,
    pub approver: Arc<dyn Approver>,
    /// What the user allowed for good in this project. `None` where only the config counts.
    pub saved: Option<Saved>,
    pub live: LiveSink,
}

pub struct Engine {
    pub workspace: Workspace,
    pub config: Config,
    pub session: Session,
    pub skills: Arc<SkillSet>,
    pub policy: Policy,
    pub router: Router,
    trusted: bool,
    registry: Registry,
    /// How to ask the user. Its policy and its sink are taken from here when it is used: `consent()`.
    consent: Consent,
    /// What was asked and answered, until the session has it.
    decided: UnboundedReceiver<Value>,
    /// The same for what agents do.
    reports: reports::Reports,
    hooks: Hooks,
    ladder: Ladder,
    before: Before,
    live: LiveSink,
    state: Arc<Mutex<SharedState>>,
    format: Format,
    prompt: prompt::Prompt,
    instructions: Instructions,
    messages: Vec<Message>,
    call_ids: HashSet<String>,
    /// By model, the most pictures and PDFs it took in one request after it had refused more.
    media_limits: HashMap<String, usize>,
    /// For the next message of the user, each with the line that stands for it in the text.
    attached: Vec<(String, Attachment)>,
    /// All that the user has put into messages of this chat. The chat holds the same list.
    pub(crate) files: Files,
    /// The files of the request at hand. They outlive a summary and go to a stronger model.
    own: Vec<Attachment>,
    /// What the user knows does not go along.
    told: HashSet<(media::Why, String)>,
    /// Vendor session to continue, per agent.
    agent_sessions: HashMap<String, String>,
    /// The built-in skills each of those sessions has been given.
    agent_skills: HashMap<String, BTreeSet<String>>,
    /// How many of `messages` each of those sessions knows.
    agents_seen: HashMap<String, usize>,
    /// Agents the user always lets start in this chat.
    agents_allowed: Arc<Mutex<HashSet<String>>>,
    /// The lines about agents that work without a question, each shown once.
    agents_told: Arc<Mutex<HashSet<String>>>,
    /// Extra context for the next turn, from hooks.
    pending_context: Option<String>,
    /// The last of it that a message was given.
    given_context: Option<String>,
    /// What the user typed to get the next turn, when that is not its text.
    typed: Option<String>,
    /// Snapshot taken before the first change of this turn.
    checkpoint: Option<String>,
    /// Snapshot from before the first change for the user's last message, which undo goes back to.
    undo_from: Option<String>,
    /// The files that whoever works is known to have changed since then.
    wrote: BTreeSet<PathBuf>,
    /// Other files that changed during this turn.
    others: BTreeSet<PathBuf>,
    unsaved: held::Unsaved,
    /// The files as they were when the last checks started.
    tested: Option<String>,
    /// Something may have changed files this turn without a snapshot to compare against.
    unsnapshotted: bool,
    /// A command or another agent ran this turn, so any file may have changed because of us.
    ran_commands: bool,
    /// What the user asked for this turn.
    goal: String,
    /// What the user writes meanwhile. The chat puts it in.
    pub(crate) pending: Pending,
    /// What was read of it and has no answer yet.
    unanswered: Vec<Said>,
    old: old::Old,
    /// Failed test runs with no pass since, across turns.
    failed_tests: Vec<Evidence>,
    /// Tokens every request carries besides the messages: instructions and tool schemas.
    overhead: usize,
    measured: Option<Measured>,
    /// The summary that is written before it is needed.
    ahead: ahead::Ahead,
    /// The model last written to the log, so a resumed session keeps using it.
    logged_model: String,
    purse: purse::Purse,
    /// This engine does a task for another one, whose turn pays for it.
    helper: bool,
    client: Client,
    /// What runs in the background.
    commands: Commands,
    /// Commands that ended with an earlier process, which the model does not know yet.
    lost: Vec<(String, String)>,
    /// Commands that were ended because the last turn was over.
    pub ended_with_turn: Vec<String>,
}

fn lesson_store(workspace: &Workspace) -> PathBuf {
    workspace.state_dir().join("lessons.jsonl")
}

/// The model a session was using when it was last open.
pub fn last_model(events: &[Event]) -> Option<String> {
    events
        .iter()
        .rev()
        .find(|e| e.kind == "model")
        .and_then(|e| text(&e.payload, "spec"))
}

impl Engine {
    pub async fn new(options: Options) -> Result<Self> {
        let router = Router::new(options.config.clone()).await?;
        Self::with_router(options, router).await
    }

    /// For tests and embedding: bring your own backends.
    pub async fn with_router(options: Options, router: Router) -> Result<Self> {
        let Options {
            workspace,
            mut config,
            trusted,
            store,
            resume,
            approver,
            saved,
            live,
        } = options;
        // Helpers get it with the rest of the config, because the same person waits for them.
        let usual = patience::usual(approver.attended()).as_secs();
        config.max_wait_secs.get_or_insert(usual);
        let session = match &resume {
            Some(id) => store.resume(id)?,
            None => store.create()?,
        };
        let past = past::Past::of(&session);
        // Also of what was taken back: a call is in the ledger for good.
        let call_ids = session
            .events()
            .iter()
            .filter(|e| e.kind == "tool_call_emitted")
            .filter_map(call_id)
            .collect();

        let skills = Arc::new(SkillSet::discover(&workspace, &config, trusted));
        let rules = [&config.permissions.deny[..], &config.permissions.ask].concat();
        let (graph, repo_map) =
            graph_tool::open(&workspace, REPO_MAP_TOKENS, INDEX_WAIT, &rules).await;
        crate::process::work_in(workspace.root());
        let mut registry = tools::builtin(&config.permissions, &config.research);
        let commands = Commands::new(past.left.count);
        commands.set_end(true);
        for tool in tools::for_commands(&commands) {
            registry.register(tool);
        }
        registry.register(extend::skills::tool(skills.clone()));
        registry.register(graph);
        registry.register(Arc::new(tools::ask::Ask));
        mcp::client::warnings(&workspace, trusted)
            .into_iter()
            .for_each(|warning| live.notice(warning));
        let servers = mcp::client::servers(&workspace, &config, trusted);
        if !servers.is_empty() {
            for tool in mcp::client::tools(servers) {
                registry.register(tool);
            }
        }
        let plan_pending = config.require_plan && !past.approved;
        let policy = Policy::new(config.mode, config.permissions.clone(), plan_pending);
        let reports = reports::Reports::default();
        let live = reports.listen_for_notices(&live);
        let (consent, decided) = Consent::new(
            policy.clone(),
            workspace.clone(),
            approver,
            saved,
            reports.listen(&live),
        );
        let purse = purse::Purse::default();
        if trusted {
            let tool = team::TeamTool::new(config.clone(), purse.clone(), consent.clone());
            registry.register(Arc::new(tool));
        }

        let hooks = Hooks::load(&workspace, &config, trusted);
        let pending_context = hooks.session_start(session.id()).await;
        let places = instructions::Places::from_env();
        let warn = |warning| live.notice(warning);
        let listed = &config.instructions;
        let instructions = Instructions::open(&workspace, places, listed, &policy, warn).await;
        let told = instructions.block();
        let mut prompt = prompt::Prompt::build(&workspace, &skills, &repo_map, told);
        // They can come with the project, and the model takes them for its instructions.
        if trusted {
            prompt.add_lessons(&yama::lessons(&lesson_store(&workspace), MAX_LESSONS));
        }
        let schemas: usize = registry
            .specs()
            .iter()
            .map(|s| s.description.len() + s.input_schema.to_string().len())
            .sum();
        Ok(Self {
            format: Format::new(&config.format, trusted)?,
            overhead: (prompt.len_chars() + schemas) / 4,
            prompt,
            instructions,
            policy,
            ladder: Ladder::new(workspace.clone(), config.verify.clone()),
            before: Before::new(workspace.clone(), live.clone()),
            state: Arc::new(Mutex::new(SharedState {
                todos: past.todos,
                ..SharedState::default()
            })),
            agents_allowed: Arc::default(),
            agents_told: Arc::default(),
            checkpoint: None,
            undo_from: None,
            wrote: BTreeSet::new(),
            others: BTreeSet::new(),
            unsaved: held::Unsaved::default(),
            tested: None,
            unsnapshotted: false,
            ran_commands: false,
            goal: String::new(),
            pending: Pending::default(),
            unanswered: Vec::new(),
            old: old::Old::NotAsked,
            failed_tests: Vec::new(),
            measured: past.measured,
            ahead: ahead::Ahead::default(),
            logged_model: String::new(),
            purse,
            helper: false,
            client: Client::Once,
            commands,
            lost: past.left.lost,
            ended_with_turn: Vec::new(),
            workspace,
            config,
            session,
            skills,
            router,
            trusted,
            registry,
            consent,
            decided,
            reports,
            hooks,
            live,
            messages: past.messages,
            call_ids,
            media_limits: HashMap::new(),
            files: Files::default(),
            attached: Vec::new(),
            own: Vec::new(),
            told: HashSet::new(),
            agent_sessions: past.agent_sessions,
            agent_skills: past.agent_skills,
            agents_seen: past.agents_seen,
            pending_context,
            given_context: None,
            typed: None,
        })
    }

    /// After the user has picked another Claude account, whose skills are others. The list in the
    /// instructions stays as it was, for the provider's cache.
    pub fn rescan_skills(&mut self) {
        let found = SkillSet::discover(&self.workspace, &self.config, self.trusted);
        self.skills = Arc::new(found);
        self.registry
            .register(extend::skills::tool(self.skills.clone()));
    }

    pub fn todos(&self) -> Vec<Todo> {
        self.state
            .lock()
            .map(|s| s.todos.clone())
            .unwrap_or_default()
    }

    /// Writes down what background summaries and side questions have cost since the last turn.
    pub fn settle(&mut self) -> Result<()> {
        self.settle_ahead()?;
        self.settle_aside()
    }

    /// Run one user request to an end state. Always leaves the ledger closed.
    /// `@claude ... @codex ...` in it gives each named agent its part, all at the same time.
    pub async fn turn(&mut self, input: &str, cancel: &CancellationToken) -> Result<TurnOutcome> {
        let jobs = self.jobs(input);
        self.settle()?;
        self.purse.refill(self.config.max_turn_usd);
        let brought = self.contents_for(input, cancel).await;
        self.attached.extend(brought.media);
        self.turn_with(input, &brought.text, jobs, cancel).await
    }

    /// What each agent that the message names has to do.
    fn jobs(&self, input: &str) -> Result<Vec<Job>> {
        mention::named(input, self.workspace.root(), &self.config)
    }

    /// Run text that a model or a file wrote, such as a plan. A name in it is not the user's order.
    pub async fn follow(&mut self, text: &str, cancel: &CancellationToken) -> Result<TurnOutcome> {
        self.settle()?;
        self.purse.refill(self.config.max_turn_usd);
        self.turn_with(text, "", Ok(Vec::new()), cancel).await
    }

    /// Does not fill the purse: a helper gets here with that of the turn it belongs to. `contents` is what the
    /// files say that the message names.
    async fn turn_with(
        &mut self,
        input: &str,
        contents: &str,
        jobs: Result<Vec<Job>>,
        cancel: &CancellationToken,
    ) -> Result<TurnOutcome> {
        self.checkpoint = None;
        self.undo_from = None;
        self.wrote.clear();
        self.reports.edited.clear();
        self.others.clear();
        self.unsaved.begin_turn();
        self.tested = None;
        self.unsnapshotted = false;
        self.ran_commands = false;
        // A command has ended, and the work is still the same.
        let goes_on = input.is_empty();
        if !goes_on {
            self.goal = input.to_string();
        }
        // What began as work is no plan, whatever the mode is at its end.
        let planning = self.policy.only_reads();
        self.own.clear();
        self.old = old::Old::NotAsked;
        self.before.release();
        self.hooks
            .take_warnings()
            .into_iter()
            .for_each(|warning| self.live.notice(warning));
        self.consent().load_saved();
        if self.trusted && !self.helper {
            // The mode and the plan may be others than at the last turn.
            self.registry.register(Arc::new(self.team_tool()));
        }
        let jobs = self.close_interrupted().and(jobs);
        let jobs = self.hear_commands().await.and(jobs);
        self.ended_with_turn.clear();
        let model = self.router.main().label().to_string();
        if model != self.logged_model {
            self.session.append("model", json!({"spec": model}))?;
            self.logged_model = model;
        }
        // It goes with what the user says next.
        let context = self.pending_context.take_if(|_| !goes_on);
        if context.is_some() {
            self.given_context.clone_from(&context);
        }
        let mut jobs = jobs;
        if !goes_on {
            let typed = self.typed.get_or_insert_with(|| input.to_string());
            let files = media::named_in(typed, &self.files, self.session.store());
            jobs = files.map(|files| self.attached.extend(files)).and(jobs);
        }
        let named = jobs.as_mut().map_or(&mut [][..], |jobs| jobs);
        let to_agent = match &*named {
            [] => matches!(self.router.main(), router::Target::Agent(_)),
            // A model that is named alone leads the turn, and sees them itself.
            [job] => !router::is_model(&job.agent),
            _ => true,
        };
        let place = to_agent.then_some(self.session.store());
        for job in named {
            job.enclosed = media::enclosed(&self.attached, &job.task, self.session.store());
            let files = media::attached_lines(&self.attached, Some(&job.task), place);
            job.task += &files;
        }
        let with_context = |text: &str| match &context {
            Some(context) => text.to_owned() + &context_block(context),
            None => text.to_string(),
        };
        let files = media::attached_lines(&self.attached, None, place);
        let input = with_context(&(input.to_owned() + &files)) + contents;
        let attached = self.attached.len();
        let outcome = match jobs {
            Err(error) => Err(error),
            Ok(mut jobs) => match &mut jobs[..] {
                [] => self.usual_turn(&input, cancel).await,
                [job] => {
                    job.task = with_context(&job.task);
                    self.named_turn(&input, job, cancel).await
                }
                _ => self.team_turn(&input, jobs, cancel).await,
            },
        };
        let outcome = self.give_back(outcome);
        // They belong to a message that did not get as far as the session.
        self.typed = None;
        self.attached.clear();
        let outcome = match outcome {
            Err(Error::Cancelled) => {
                self.drop_question()?;
                Ok(TurnOutcome {
                    stop: Stop::Cancelled,
                    text: String::new(),
                    changed: self.changed_this_turn().await,
                    checks: Status::Inconclusive,
                    unclear: false,
                    uncovered: Vec::new(),
                })
            }
            Err(error) if self.old.is_open() && !self.went_on().await => {
                if is_sign_in(&error) {
                    self.router.forget();
                }
                self.live.notice(format!(
                    "The work is done. Only the question about what failed before got no answer: {error}"
                ));
                self.finish(Stop::Done, String::new(), Status::Skipped)
                    .await
            }
            other => other,
        };
        self.leave_nothing_running().await;
        let mut outcome = self.note_changes().await.and(outcome);
        if let Ok(done) = &mut outcome {
            let root = self.workspace.root();
            let uncovered = self.unsaved.changed.iter().map(|path| root.join(path));
            done.uncovered = uncovered.collect();
        }
        if cancel.is_cancelled() || !self.consent.approver.attended() {
            outcome = self.stop_unfinished().and(outcome);
        }
        let outcome = self.settle().and(outcome);
        self.warn_of_others();
        let outcome = self.record_owed().and(outcome);
        let outcome = self.record_decided().and(outcome);
        let outcome = self.reports.close(&mut self.session).and(outcome);
        match &outcome {
            Ok(done) => {
                let planned = planning
                    && self.policy.only_reads()
                    && done.stop == Stop::Done
                    && !done.text.trim().is_empty();
                let changed = done
                    .changed
                    .iter()
                    .map(|path| self.workspace.relative(path));
                let ended = json!({
                    "stop": done.stop, "checks": done.checks, "planned": planned,
                    "changed": changed.collect::<Vec<_>>(), "unclear": done.unclear,
                    "uncovered": self.unsaved.changed,
                });
                self.session.append("turn_ended", ended)?;
            }
            Err(error) => {
                // Before anything that needs a session which can still be written.
                self.live.send(LiveEvent::Error {
                    message: error.to_string(),
                });
                self.session
                    .append("error", json!({"message": error.to_string()}))?;
                // Nobody has read it, and the user sends it again or drops it.
                if !goes_on && take_back(&mut self.messages, &input, attached) {
                    self.session.append(
                        "message_dropped",
                        json!({"text": input, "attached": attached}),
                    )?;
                    self.pending_context = context;
                }
                if is_sign_in(error) {
                    self.router.forget();
                }
            }
        }
        self.live.send(LiveEvent::TurnEnd);
        outcome
    }

    /// A result that could not be saved leaves a call without an answer, and providers refuse such a
    /// chat. It is put right here in the way it would be when the session is resumed.
    fn close_interrupted(&mut self) -> Result<()> {
        if close_dangling(&mut self.messages) || !self.session.pending_calls().is_empty() {
            self.session.close_interrupted()?;
            (self.messages, self.measured) = replay(&self.session.now().events);
        }
        Ok(())
    }

    /// Write down what helpers used since the last time. They share the purse, and leave this to its owner.
    fn record_owed(&mut self) -> Result<()> {
        if self.helper {
            return Ok(());
        }
        let mut owed = self.purse.take_owed().into_iter();
        owed.try_for_each(|cost| self.session.record_cost(&cost))
    }

    pub fn set_mode(&self, mode: Mode) {
        self.policy.set_mode(mode);
    }

    /// The user's yes to a plan, which is what `require_plan` waits for. It holds for this session, also
    /// after it was resumed, and ends with it: a new session needs its own.
    pub fn approve_plan(&mut self, text: &str) -> Result<()> {
        self.session.append(PLAN_APPROVED, json!({"text": text}))?;
        self.policy.plan_pending = false;
        Ok(())
    }

    /// What the user typed to get the next turn. That comes back into the box when they undo it.
    pub fn typed(&mut self, line: &str) {
        self.typed = Some(line.into());
    }

    /// What undo needs, recorded when the work for a message is over, however it ended. Gives the
    /// snapshot of the files as they are now, if there was something to compare it with.
    async fn note_changes(&mut self) -> Result<Option<String>> {
        if self.undo_from.is_some() {
            self.hold_reported().await?;
        }
        let Some(before) = self.undo_from.take() else {
            return Ok(None);
        };
        let beside = self.before.beside();
        // Without it nothing shows what was changed, and undo has to say so.
        let after = checkpoint::create(&self.workspace, "after turn", "unknown").await;
        let mut after = after.ok().map(|point| point.id);
        let edited = std::mem::take(&mut self.reports.edited);
        self.credit(edited);
        let noted = match &after {
            Some(now) => Some(self.before.ended(now).await),
            None => None,
        };
        let uncovered = self.uncovered_since(&beside, after.is_some()).await;
        let wrote = std::mem::take(&mut self.wrote);
        if let Some(now) = &after
            && let Ok(files) = checkpoint::changed(&self.workspace, &before, now).await
        {
            if files.is_empty() {
                // Said with the same snapshot twice, because work that says nothing counts as cut off.
                after = Some(before.clone());
            }
            let others = files.into_iter().filter(|file| !wrote.contains(file));
            self.others.extend(others);
        }
        let change = Change {
            before,
            after: after.clone(),
        };
        self.record_change(&change, noted.as_ref(), Some(&uncovered))?;
        Ok(after)
    }

    /// `noted` is what later turns need to know about the files after it.
    fn record_change(
        &mut self,
        change: &Change,
        noted: Option<&Noted>,
        uncovered: Option<&Uncovered>,
    ) -> Result<()> {
        let files = uncovered.map(|uncovered| &uncovered.files);
        let large = uncovered.map(|uncovered| &uncovered.too_large);
        let change = json!({
            "before": change.before, "after": change.after, "noted": noted,
            "uncovered": files.into_iter().flatten().collect::<Vec<_>>(),
            "too_large": large.into_iter().flatten().collect::<Vec<_>>(),
            "unseen": uncovered.is_some_and(|uncovered| uncovered.is_part),
        });
        self.session.append("turn_changed", change).map(drop)
    }

    /// Whoever works says that it changed these.
    fn credit(&mut self, files: Vec<String>) {
        let files = files.into_iter().map(|file| self.workspace.place(file));
        self.wrote.extend(files);
    }

    /// Undo goes by how the files were, so it also takes back what somebody else changed meanwhile.
    fn warn_of_others(&mut self) {
        let mut others = std::mem::take(&mut self.others);
        let uncovered = &self.unsaved.changed;
        others.retain(|file| {
            let path = self.workspace.relative(file);
            !path.ancestors().any(|path| uncovered.contains(path))
        });
        // What a helper works on is a copy.
        if others.is_empty() || self.helper {
            return;
        }
        let who = if self.ran_commands || !self.commands.running().is_empty() {
            "by a command or by you"
        } else {
            "but not by this session"
        };
        let names = others.iter().take(MAX_OTHERS);
        let names = names.map(|file| self.workspace.relative(file).display().to_string());
        let mut list = names.collect::<Vec<_>>().join(", ");
        if others.len() > MAX_OTHERS {
            list += &format!(" and {} more", others.len() - MAX_OTHERS);
        }
        self.live.notice(format!(
            "Also changed during this turn, {who}: {list}. Undo would put them back too."
        ));
    }

    fn push_user(&mut self, message: &str, source: &str) -> Result<()> {
        let mut said = json!({"text": message, "source": source});
        if let Some(typed) = self.typed.take_if(|_| source == "user")
            && typed != message
        {
            said["typed"] = typed.into();
        }
        let mut attached = Vec::new();
        if source == "user" && !self.attached.is_empty() {
            attached.extend(self.attached.drain(..).map(|(_, one)| one));
            said["attachments"] = json!(attached);
            self.own.extend(attached.clone());
        }
        self.session.append("user_message", said)?;
        push_user(&mut self.messages, message, attached);
        Ok(())
    }

    /// An answer that did not come from a model step. Kept so whoever is next knows what happened.
    /// `shown` is what of it the reports do not have, to show the chat again.
    fn push_answer(&mut self, text: &str, shown: &str) -> Result<()> {
        self.session.append(
            "assistant_message",
            json!({"text": text, "shown": shown, "calls": [], "native": null}),
        )?;
        self.messages.push(Message::Assistant {
            text: text.into(),
            calls: Vec::new(),
            native: None,
        });
        Ok(())
    }

    /// What was said since this agent last had a turn, or in the whole chat.
    fn chat_since(&self, agent: Option<&str>) -> Option<String> {
        let seen = agent.and_then(|id| self.agents_seen.get(id)).copied();
        let start = seen.filter(|n| *n <= self.messages.len()).unwrap_or(0);
        let chat = context::transcript(&self.messages[start..], MAX_CHAT);
        (!chat.is_empty()).then(|| {
            format!(
                "What was said in this chat before your task, for background. Other agents and models wrote parts of it. \
                Those turns are over: an agent that failed or was stopped there is not one that works now.\n{}",
                untrusted("chat", &chat)
            )
        })
    }

    async fn ensure_checkpoint(&mut self, label: &str) -> Result<()> {
        if self.undo_from.is_some() {
            return Ok(());
        }
        match checkpoint::create(&self.workspace, label, "unknown").await {
            Ok(point) => {
                if self.checkpoint.is_some() {
                    self.before.look_beside(&point.id).await;
                }
                self.begin_changes(point.id).await?;
            }
            Err(error) => {
                if self.checkpoint.is_none() {
                    self.start_comparing(None).await;
                }
                let why = json!({"error": error.to_string()});
                self.session.append(undo::NO_CHECKPOINT, why)?;
                if !std::mem::replace(&mut self.unsnapshotted, true) {
                    self.live
                        .notice(format!("No undo point for this change: {error}"));
                }
            }
        }
        Ok(())
    }

    /// Undo of the last message goes back to this snapshot. The first one of a turn is also what its
    /// checks compare with, whatever the user says in the middle.
    async fn begin_changes(&mut self, snapshot: String) -> Result<()> {
        let mut event = json!({"id": snapshot});
        if self.checkpoint.is_none() {
            // After a change that no snapshot was taken for, this is not how the files were.
            let is_start = !self.unsnapshotted;
            let noted = self.start_comparing(is_start.then_some(&*snapshot)).await;
            event["noted"] = serde_json::to_value(noted)?;
            self.checkpoint = Some(snapshot.clone());
        }
        self.session.append("checkpoint", event)?;
        self.undo_from = Some(snapshot);
        Ok(())
    }

    /// The checks of this turn say what is new since this snapshot. Returns what later turns need to know
    /// about it.
    async fn start_comparing(&mut self, snapshot: Option<&str>) -> Noted {
        let history = history::of(self.session.events());
        self.before.start(snapshot, history).await
    }

    /// Every file changed since this turn's checkpoint, including by shell commands and agents. Of those
    /// that no snapshot shows only what a tool or an agent named.
    async fn changed_this_turn(&mut self) -> Vec<PathBuf> {
        if let Err(error) = self.hold_reported().await {
            self.live
                .notice(format!("Could not save what the agent did: {error}"));
        }
        let Some(before) = &self.checkpoint else {
            return Vec::new();
        };
        let Ok(after) = checkpoint::create(&self.workspace, "after turn", "unknown").await else {
            return Vec::new();
        };
        let mut changed = checkpoint::changed(&self.workspace, before, &after.id)
            .await
            .unwrap_or_default();
        let mut unseen = self.unsaved.known(self.workspace.root());
        unseen.retain(|file| !changed.contains(file));
        changed.extend(unseen);
        self.tested = Some(after.id);
        changed
    }

    /// A pass only counts for the files that were tested, so anything edited meanwhile takes it back.
    async fn finish(
        &mut self,
        mut stop: Stop,
        mut text: String,
        mut checks: Status,
    ) -> Result<TurnOutcome> {
        if let Some(ended) = self.left_alone(&text).await? {
            stop = Stop::Done;
            (text, checks) = ended;
        }
        let tested = self.tested.take();
        let changed = self.changed_this_turn().await;
        let mut settled = None;
        if let (Some(tested), Some(now)) = (tested, &self.tested) {
            let moved = checkpoint::changed(&self.workspace, &tested, now).await?;
            let counts = matches!(checks, Status::Passed | Status::FailedBefore);
            if counts && moved.iter().any(|file| changed.contains(file)) {
                self.live.notice("Files changed while the checks ran, so their result does not count. Run /verify again.");
                checks = Status::Inconclusive;
            }
            settled = moved.is_empty().then_some(now.as_str());
        }
        self.before.finished(settled);
        if checks == Status::Passed && settled.is_some() {
            checkpoint::create(&self.workspace, "checks passed", "passed").await?;
        }
        if checks == Status::Passed {
            self.learn(&changed);
        }
        // A check that is missing or was stopped is no failure, and leaves the same status.
        let has_ended = stop == Stop::Done && checks == Status::Inconclusive;
        let unclear = has_ended && self.last_checks().iter().any(Evidence::is_unclear);
        Ok(TurnOutcome {
            stop,
            text,
            changed,
            checks,
            unclear,
            uncovered: Vec::new(),
        })
    }

    fn last_checks(&self) -> Vec<Evidence> {
        let mut events = self.session.events().iter().rev();
        let last = events.find(|event| event.kind == "verification");
        last.map_or_else(Vec::new, |event| {
            serde_json::from_value(event.payload["evidence"].clone()).unwrap_or_default()
        })
    }

    /// Tests that failed at least twice and now pass become a lesson for later sessions.
    fn learn(&mut self, changed: &[PathBuf]) {
        for pass in self
            .last_checks()
            .into_iter()
            .filter(|e| e.rung == Rung::Test && e.status == Status::Passed)
        {
            let (runs, rest) = std::mem::take(&mut self.failed_tests)
                .into_iter()
                .partition(|e| e.command == pass.command);
            self.failed_tests = rest;
            let runs: Vec<Evidence> = runs;
            let Some(last) = runs.last() else { continue };
            let finding = yama::Finding {
                command: pass.command.clone(),
                rung: Rung::Test,
                summary: prompt::cut(
                    last.output
                        .lines()
                        .find(|l| !l.trim().is_empty())
                        .unwrap_or("the tests failed"),
                    200,
                ),
                scope: changed
                    .iter()
                    .map(|p| self.workspace.relative(p).to_path_buf())
                    .collect(),
                runs,
                fixed: Some(pass),
            };
            // Losing a lesson is not worth failing a finished turn.
            if let Err(error) = yama::promote(&lesson_store(&self.workspace), &finding) {
                self.live
                    .notice(format!("Could not save what this turn taught: {error}"));
            }
        }
    }

    async fn turn_diff(&self) -> String {
        let Some(before) = &self.checkpoint else {
            return String::new();
        };
        let Ok(after) = checkpoint::create(&self.workspace, "attempt", "failed").await else {
            return String::new();
        };
        checkpoint::diff(&self.workspace, before, &after.id)
            .await
            .unwrap_or_default()
    }

    fn checking(&self, what: &str) {
        self.live.send(LiveEvent::Checking { what: what.into() });
    }

    /// Checks after an edit. They run the project's own code, so an untrusted project gets the parser only.
    async fn check_edit(
        &mut self,
        changed: &[PathBuf],
        cancel: &CancellationToken,
    ) -> Vec<Evidence> {
        self.checking("checking the changes");
        let before = Some(&mut self.before);
        if self.trusted {
            self.ladder.after_edit(changed, before, cancel).await
        } else {
            vec![self.ladder.syntax_after(changed, before, cancel).await]
        }
    }

    async fn check_tests(
        &mut self,
        changed: &[PathBuf],
        cancel: &CancellationToken,
    ) -> Vec<Evidence> {
        if self.trusted {
            self.checking("running the tests");
            let before = Some(&mut self.before);
            return self.ladder.tests(changed, before, cancel).await;
        }
        vec![Evidence {
            rung: Rung::Test,
            status: Status::Unavailable,
            command: "tests need `varuna trust`".into(),
            exit_code: None,
            signal: None,
            duration_ms: 0,
            scope: changed.to_vec(),
            output: String::new(),
        }]
    }

    /// Every check on finished work, recorded.
    async fn check_all(
        &mut self,
        changed: &[PathBuf],
        cancel: &CancellationToken,
    ) -> Result<Vec<Evidence>> {
        self.before.finishing();
        let mut evidence = Vec::new();
        // With no names the ladder reads every file there is. In a home folder that is far too many.
        if !changed.is_empty() || !self.workspace.is_wide() {
            evidence = self.check_edit(changed, cancel).await;
        }
        if verdict(&evidence) != Status::Failed {
            evidence.extend(self.check_tests(changed, cancel).await);
        }
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        self.record_checks(None, &describe(&evidence), &evidence)?;
        Ok(evidence)
    }

    /// Record evidence durably and show it.
    fn record_checks(
        &mut self,
        call: Option<&str>,
        note: &str,
        evidence: &[Evidence],
    ) -> Result<()> {
        for item in evidence {
            self.live.send(LiveEvent::Verify {
                evidence: item.clone(),
            });
        }
        self.remember_failed(evidence);
        self.session.append(
            "verification",
            json!({"call_id": call, "note": note, "evidence": evidence}),
        )?;
        Ok(())
    }

    fn remember_failed(&mut self, evidence: &[Evidence]) {
        let failed = |e: &&Evidence| e.rung == Rung::Test && e.status == Status::Failed;
        self.failed_tests
            .extend(evidence.iter().filter(failed).cloned());
    }

    fn route(&mut self, role: Role, backend: &str, trigger: &str) -> Result<()> {
        self.session.append(
            "routing",
            json!({"role": role, "backend": backend, "trigger": trigger}),
        )?;
        self.live.send(LiveEvent::Routing {
            role,
            backend: backend.into(),
            trigger: trigger.into(),
        });
        Ok(())
    }

    fn recovery(&mut self, action: &str) -> Result<()> {
        self.session.append("recovery", json!({"action": action}))?;
        self.live.send(LiveEvent::Recovery {
            action: action.into(),
        });
        Ok(())
    }
}

/// Consecutive user messages are merged: some providers reject them, and it is the same speaker.
fn push_user(messages: &mut Vec<Message>, message: &str, attached: Vec<Attachment>) {
    match messages.last_mut() {
        Some(Message::User { text, attachments }) => {
            text.push_str("\n\n");
            text.push_str(message);
            attachments.extend(attached);
        }
        _ => messages.push(Message::User {
            text: message.into(),
            attachments: attached,
        }),
    }
}

/// Undo `push_user`, when no answer has followed. `attached` is how many files came with the message.
fn take_back(messages: &mut Vec<Message>, message: &str, attached: usize) -> bool {
    let Some(Message::User { text, attachments }) = messages.last_mut() else {
        return false;
    };
    if text == message {
        messages.pop();
        return true;
    }
    let Some(before) = text.strip_suffix(message) else {
        return false;
    };
    *text = before.trim_end().to_owned();
    attachments.truncate(attachments.len().saturating_sub(attached));
    true
}

fn is_sign_in(error: &Error) -> bool {
    match error {
        Error::Credential(_) => true,
        Error::Backend { kind, .. } => *kind == crate::BackendErrorKind::Auth,
        _ => false,
    }
}

/// What the model reads after an edit. Failures in full, passes in one line.
fn describe(evidence: &[Evidence]) -> String {
    let mut out = String::from("[verification]");
    for item in evidence {
        let rung = format!("{:?}", item.rung).to_lowercase();
        match item.status {
            Status::Passed => out.push_str(&format!("\n{rung}: passed")),
            Status::Skipped => {}
            Status::Failed => {
                let output = redact_text(&item.output, &[]);
                out.push_str(&format!(
                    "\n{rung}: FAILED ({})\n{}",
                    item.command,
                    prompt::cut(&output, 6_000)
                ));
            }
            Status::FailedBefore => out.push_str(&format!(
                "\n{rung}: fails as it did before your change ({}). Repair that only if it was asked for. {}",
                item.command,
                redact_text(item.output.lines().next().unwrap_or(""), &[])
            )),
            Status::Inconclusive if item.is_unclear() => {
                let output = redact_text(&item.output, &[]);
                out.push_str(&format!(
                    "\n{rung}: unclear ({})\n{}",
                    item.command,
                    prompt::cut(&output, 6_000)
                ));
            }
            other => out.push_str(&format!(
                "\n{rung}: not checked ({other:?}: {})",
                item.command
            )),
        }
    }
    out
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(String::from)
}

fn call_id(event: &Event) -> Option<String> {
    text(&event.payload, "id")
}

/// How a message ends that carries the words of a hook.
fn context_block(context: &str) -> String {
    format!("\n\n<context>\n{context}\n</context>")
}

fn attachments(payload: &Value) -> Vec<Attachment> {
    let known = payload.get("attachments").cloned();
    let known = known.and_then(|all| serde_json::from_value(all).ok());
    known.unwrap_or_default()
}
fn rebuild(events: &[&Event]) -> Vec<Message> {
    replay(events).0
}

/// What a request of ours had, if this is the bill for it.
fn asked_with(event: &Event) -> Option<Usage> {
    // A wrapped agent has a conversation of its own.
    let backend = event.payload["backend"].as_str();
    let is_step = backend.is_some_and(|name| name.contains('/'));
    is_step.then(|| serde_json::from_value(event.payload["usage"].clone()).ok())?
}

/// Conversation state from durable events only, and how large it was when a provider last counted it.
fn replay(events: &[&Event]) -> (Vec<Message>, Option<Measured>) {
    let mut messages: Vec<Message> = Vec::new();
    let mut measured = None;
    let mut asked = None;
    for event in events {
        let payload = &event.payload;
        if event.kind == "cost_recorded" && payload["purpose"] == SUMMARY {
            continue;
        }
        match event.kind.as_str() {
            "cost_recorded" => asked = asked_with(event),
            // Whoever goes on is told anew what is different from the beginning of the chat. It has its
            // place until the end, because what stayed beside a summary is counted.
            "user_message" if instructions::is_news(event) => {
                asked = None;
                push_user(&mut messages, "", Vec::new());
            }
            "user_message" => {
                // Whatever was asked before it has no answer.
                asked = None;
                let said = text(payload, "text").unwrap_or_default();
                push_user(&mut messages, &said, attachments(payload));
            }
            "message_dropped" => {
                let attached = payload["attached"].as_u64().unwrap_or(0);
                let said = text(payload, "text").unwrap_or_default();
                take_back(&mut messages, &said, usize::try_from(attached).unwrap_or(0));
            }
            "assistant_message" => {
                if let Some(usage) = asked.take() {
                    measured = Measured::next(measured, messages.len(), usage);
                }
                let calls = payload
                    .get("calls")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok());
                let native = payload
                    .get("native")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok());
                messages.push(Message::Assistant {
                    text: text(payload, "text").unwrap_or_default(),
                    calls: calls.unwrap_or_default(),
                    native: native.unwrap_or_default(),
                });
            }
            "tool_result_recorded" => {
                let Ok(result) = serde_json::from_value::<ToolResult>(payload.clone()) else {
                    continue;
                };
                // Delegations are ledger entries too, but no model asked for them.
                if !asked_for(&messages, &result.call_id) {
                    continue;
                }
                match messages.last_mut() {
                    Some(Message::Tool { results }) => results.push(result),
                    _ => messages.push(Message::Tool {
                        results: vec![result],
                    }),
                }
            }
            "verification" | "note" => {
                let (Some(id), Some(note)) = (text(payload, "call_id"), text(payload, "note"))
                else {
                    continue;
                };
                if let Some(Message::Tool { results }) = messages.last_mut()
                    && let Some(result) = results.iter_mut().find(|r| r.call_id == id)
                {
                    result.content.push_str(&format!("\n\n{note}"));
                }
            }
            "context_evicted" => {
                let calls: Vec<String> =
                    serde_json::from_value(payload["calls"].clone()).unwrap_or_default();
                let saved = context::drop_outputs(&mut messages, &calls);
                measured = measured.map(|measured: Measured| measured.without(saved));
            }
            "context_reset" => {
                // It was closed when that happened, and what stayed is counted from the end.
                close_dangling(&mut messages);
                let packet = text(payload, "packet").unwrap_or_default();
                let kept: context::Kept =
                    serde_json::from_value(payload["kept"].clone()).unwrap_or_default();
                context::replace(&mut messages, &packet, &kept, attachments(payload));
                let tokens = payload["tokens"].as_u64().and_then(|n| n.try_into().ok());
                measured = tokens.map(|tokens| Measured::anew(messages.len(), tokens));
            }
            _ => {}
        }
    }
    close_dangling(&mut messages);
    let is_empty = |message: &Message| matches!(message, Message::User { text, attachments } if text.is_empty() && attachments.is_empty());
    let measured = measured.map(|measured: Measured| {
        let known = messages.iter().take(measured.messages);
        let gone = known.filter(|message| is_empty(message)).count();
        measured.earlier_by(gone)
    });
    messages.retain(|message| !is_empty(message));
    (messages, measured)
}

fn agent_skills(events: &[&Event]) -> HashMap<String, BTreeSet<String>> {
    let told = events.iter().filter(|e| e.kind == "delegation");
    told.filter_map(|e| {
        let skills = e.payload.get("skills")?.clone();
        Some((
            text(&e.payload, "agent")?,
            serde_json::from_value(skills).ok()?,
        ))
    })
    .collect()
}

/// Every agent has read the chat up to its own last answer, unless a summary took its place since.
fn agents_seen(events: &[&Event]) -> HashMap<String, usize> {
    let mut ends = HashMap::new();
    for (at, event) in events.iter().enumerate() {
        if event.kind == "context_reset" {
            ends.clear();
        }
        if event.kind == "delegation"
            && let Some(agent) = text(&event.payload, "agent")
        {
            // Without an answer, the next one is somebody else's.
            let its = events[at..].iter().take_while(|e| e.kind != "user_message");
            let answer = its.enumerate().find(|(_, e)| e.kind == "assistant_message");
            ends.insert(agent, answer.map_or(at, |(n, _)| at + n + 1));
        }
    }
    ends.into_iter()
        .map(|(agent, end)| (agent, rebuild(&events[..end]).len()))
        .collect()
}

fn asked_for(messages: &[Message], id: &str) -> bool {
    messages
        .iter()
        .rev()
        .find_map(|m| match m {
            Message::Assistant { calls, .. } => Some(calls.iter().any(|c| c.id == id)),
            _ => None,
        })
        .unwrap_or(false)
}

/// A crash between "the model asked" and "the call was emitted" leaves a call with no result.
/// Whether there was one.
fn close_dangling(messages: &mut Vec<Message>) -> bool {
    let mut found = false;
    let mut index = 0;
    while index < messages.len() {
        if let Message::Assistant { calls, .. } = &messages[index]
            && !calls.is_empty()
        {
            let wanted: Vec<String> = calls.iter().map(|c| c.id.clone()).collect();
            if !matches!(messages.get(index + 1), Some(Message::Tool { .. })) {
                messages.insert(
                    index + 1,
                    Message::Tool {
                        results: Vec::new(),
                    },
                );
            }
            if let Some(Message::Tool { results }) = messages.get_mut(index + 1) {
                for id in wanted {
                    if !results.iter().any(|r| r.call_id == id) {
                        found = true;
                        results.push(synthetic(
                            &id,
                            Outcome::Interrupted,
                            "The process stopped before this ran.",
                        ));
                    }
                }
            }
        }
        index += 1;
    }
    found
}

fn synthetic(id: &str, outcome: Outcome, content: impl Into<String>) -> ToolResult {
    ToolResult {
        call_id: id.into(),
        outcome,
        content: content.into(),
        diff: None,
        data: Value::Null,
        attachments: Vec::new(),
    }
}

/// Only a failing test is a reason to try a stronger model. Earlier rungs retry at the same tier.
fn escalates(evidence: &[Evidence]) -> bool {
    evidence
        .iter()
        .any(|e| e.rung == Rung::Test && e.status == Status::Failed)
}

fn dedupe(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    paths
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

#[cfg(test)]
mod behind_tests;
#[cfg(test)]
mod beside_tests;
#[cfg(test)]
mod blame_tests;
#[cfg(test)]
mod media_tests;
#[cfg(test)]
mod old_tests;
#[cfg(test)]
mod patience_tests;

#[cfg(test)]
mod reports_tests;
#[cfg(test)]
mod shorten_tests;
#[cfg(test)]
mod steer_tests;
#[cfg(test)]
mod team_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod undo_tests;
