//! The provider-neutral contract. The engine, ledger and UI see only these types.

use async_trait::async_trait;
use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

use crate::Result;
pub use crate::pending::Inbox;
use crate::permissions::Consent;
use crate::process::Family;
use crate::verify::Evidence;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

impl ToolCall {
    /// The name without the server that offers it.
    pub fn short_name(&self) -> &str {
        self.name.rsplit("__").next().unwrap_or(&self.name)
    }

    /// Whether it changes a file, whoever's tool it is.
    pub fn is_edit(&self) -> bool {
        let edits = [
            "edit",
            "write",
            "write_file",
            "multiedit",
            "notebookedit",
            "apply_patch",
            "file_change",
            "write_to_file",
            "replace_file_content",
        ];
        edits.contains(&self.short_name().to_lowercase().as_str())
    }

    /// The file it changes.
    pub fn edited(&self) -> Option<&str> {
        let mut names = ["path", "file_path", "notebook_path"].into_iter();
        names
            .find_map(|name| self.arguments[name].as_str())
            .filter(|_| self.is_edit())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Success,
    Error,
    Denied,
    Cancelled,
    Interrupted,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolResult {
    pub call_id: String,
    pub outcome: Outcome,
    /// Text the model sees. Already bounded.
    pub content: String,
    /// Unified diff when the call changed a file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    /// Structured facts (exit code, signal, match counts).
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub data: Value,
    /// What the model sees besides the text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
}

/// A picture or a PDF in the conversation. Its content is in the session store, never in the history.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    /// What stands for it in the user's message, such as `Image 1`. Empty when it came another way.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// Its name in the store: the SHA-256 of the content and an ending.
    pub file: String,
    /// What the user and the model know it by, such as a path.
    pub name: String,
    pub mime: String,
    pub bytes: usize,
    /// Of a picture.
    pub width: u32,
    pub height: u32,
    /// Of a PDF. 0 when they could not be counted.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pages: u32,
}

impl Attachment {
    /// Its label as the message has it.
    pub fn mark(&self) -> String {
        format!("[{}]", self.label)
    }

    /// What to call it in a sentence.
    pub fn title(&self) -> String {
        match &self.label[..] {
            "" => self.name.clone(),
            label => format!("{label} ({})", self.name),
        }
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)] // Serde wants it so.
fn is_zero(number: &u32) -> bool {
    *number == 0
}

/// Which files a model takes besides text.
#[derive(Debug, Clone, Copy)]
pub struct Takes {
    pub pictures: bool,
    pub pdfs: bool,
    /// For all in one request together, in bytes of base64.
    pub room: usize,
}

impl Takes {
    pub fn takes(self, file: &Attachment) -> bool {
        match file.mime.as_str() {
            crate::pdf::MIME => self.pdfs,
            _ => self.pictures,
        }
    }
}

impl Default for Takes {
    /// The room is opencode's, from `packages/core/src/session/model-request.ts`.
    fn default() -> Self {
        Self {
            pictures: true,
            pdfs: true,
            room: 25 * 1024 * 1024,
        }
    }
}

impl ToolResult {
    /// Of a call that nobody has seen the end of.
    pub fn unfinished(call_id: String) -> Self {
        Self {
            call_id,
            outcome: Outcome::Interrupted,
            content: String::new(),
            diff: None,
            data: Value::Null,
            attachments: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema for the arguments object.
    pub input_schema: Value,
}

/// Provider-specific blocks (e.g. signed thinking) replayed only to the provider that made them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Native {
    pub provider: String,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum Message {
    User {
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<Attachment>,
    },
    Assistant {
        text: String,
        calls: Vec<ToolCall>,
        native: Option<Native>,
    },
    Tool {
        results: Vec<ToolResult>,
    },
}

impl Message {
    pub fn user(text: impl Into<String>) -> Self {
        Self::User {
            text: text.into(),
            attachments: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Request {
    /// System blocks, most stable first, so the provider's prefix cache survives.
    pub system: Vec<String>,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    pub max_tokens: u32,
    /// The content of the attachments in `messages`, by `file`.
    pub media: HashMap<String, Vec<u8>>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Uncached input tokens.
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
}

impl std::ops::AddAssign for Usage {
    fn add_assign(&mut self, other: Self) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.cache_write_tokens += other.cache_write_tokens;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    EndTurn,
    ToolUse,
    /// Output was cut off. Recovery, not escalation.
    MaxTokens,
    Refused,
}

/// What a model adapter yields. Tool calls arrive whole, with parsed arguments.
#[derive(Debug, Clone, PartialEq)]
pub enum BackendEvent {
    Text(String),
    Thinking(String),
    ToolCall(ToolCall),
    /// Opaque blocks to store on the assistant message.
    Native(Native),
    /// Cumulative for this request; the last one wins.
    Usage(Usage),
    /// Always the final event of a successful stream.
    Stop(StopReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Capabilities {
    pub context_window: u32,
    pub max_output: u32,
    /// Runs on this machine: needs no credential and costs nothing.
    pub local: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Plan,
    Edit,
    Search,
    Review,
    Compact,
    Commit,
    Vision,
    Escalate,
}

pub type EventStream = BoxStream<'static, Result<BackendEvent>>;

/// A step-level model. Varuna runs the tools.
#[async_trait]
pub trait ModelBackend: Send + Sync {
    /// Provider id from config, e.g. "anthropic".
    fn provider(&self) -> &str;
    fn model(&self) -> &str;
    /// Who trained the model, e.g. "anthropic" for Claude via OpenRouter. Cross-review needs this to differ.
    fn family(&self) -> &str;
    fn capabilities(&self) -> Capabilities;
    fn takes(&self) -> Takes {
        Takes::default()
    }
    /// Answers come out of a plan the user already pays for, not at a price per token. Changes when
    /// another credential takes over.
    fn on_plan(&self) -> bool {
        false
    }
    /// What the user has to know about the credential in use, such as that a key pays now. Given once.
    fn notice(&self) -> Option<String> {
        None
    }
    /// Dropping the stream cancels the request.
    async fn stream(&self, request: Request) -> Result<EventStream>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DelegateAccess {
    ReadOnly,
    /// It asks before each change, through `OfferedTools`. Only for an agent that `asks`.
    Ask,
    WorkspaceWrite,
}

/// The typed contract handed to a wrapped vendor agent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Delegation {
    pub objective: String,
    /// Extra context: facts, evidence, constraints.
    #[serde(default)]
    pub inputs: Vec<String>,
    /// Paths the agent should stay inside. Empty means the whole workdir.
    #[serde(default)]
    pub scope: Vec<String>,
    /// The user's deny rules, such as `edit(migrations/**)`. They hold for an agent too.
    #[serde(default)]
    pub deny: Vec<String>,
    pub workdir: PathBuf,
    pub access: DelegateAccess,
    pub timeout: Duration,
    /// A model, an effort, or both: `opus`, `high`, `opus:high`.
    #[serde(default)]
    pub model: Option<String>,
    /// Vendor session to continue.
    #[serde(default)]
    pub resume: Option<String>,
    /// Told the vendor's session id as soon as it is known.
    #[serde(skip)]
    pub started: Option<UnboundedSender<String>>,
    /// Varuna's own tools, for an agent that can take them.
    #[serde(skip)]
    pub tools: Option<OfferedTools>,
    /// Who decides about what the agent asks, for one whose questions come to us with its other news.
    #[serde(skip)]
    pub consent: Option<Consent>,
    /// What the user says while it works. Only for an agent that `takes_messages`.
    #[serde(skip)]
    pub messages: Option<Inbox>,
    /// What the user attached. The text names these places too, for what an agent cannot take as it is.
    #[serde(skip)]
    pub enclosed: Vec<Enclosed>,
    /// It goes on with a conversation that has seen them.
    #[serde(skip)]
    pub has_seen: bool,
}

impl Delegation {
    /// Those that go along as they are, for an agent that takes them.
    pub fn pictures(&self) -> impl Iterator<Item = &Enclosed> {
        let is_new = |file: &&Enclosed| !self.has_seen && file.mime.starts_with("image/");
        self.enclosed.iter().filter(is_new)
    }
}

/// Our copy of a file from the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Enclosed {
    pub path: PathBuf,
    pub mime: String,
}

/// An MCP server named `varuna` that an agent starts and then calls.
#[derive(Debug, Clone)]
pub struct OfferedTools {
    pub command: PathBuf,
    pub args: Vec<String>,
    /// It has a tool that says whether another tool may run, for an agent that asks before it goes on.
    pub approves: bool,
    /// Calls being worked on. The agent is silent meanwhile, but not stuck.
    pub running: Arc<AtomicUsize>,
    /// The agent, once it runs. Only its own processes are answered.
    pub family: Family,
}

/// One more of those calls, until this is dropped.
pub struct Running<'a>(&'a AtomicUsize);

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DelegateStatus {
    Completed,
    Failed,
    Cancelled,
    TimedOut,
    /// It spent as much as one task may. Another try would spend the same again.
    OverBudget,
    /// It gave up after its own waiting for its provider. Another try would wait as long again.
    Unreachable,
}

impl DelegateStatus {
    /// What the agent did, after its name.
    pub fn told(self) -> &'static str {
        match self {
            Self::Completed => "finished",
            Self::Failed => "failed",
            Self::Cancelled => "was stopped",
            Self::TimedOut => "ran out of time",
            Self::OverBudget => "reached its spending limit",
            Self::Unreachable => "could not be reached",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DelegationResult {
    pub agent: String,
    pub status: DelegateStatus,
    /// The agent's final message, bounded. Of a run that did not complete: why, an empty line, and what it said.
    pub summary: String,
    pub session_ref: Option<String>,
    pub usage: Option<Usage>,
    pub exit_code: Option<i32>,
    /// Raw trace on disk. Stays out of the coordinator's context unless asked for.
    pub trace_path: Option<PathBuf>,
    /// The vendor no longer has the conversation that was to go on.
    #[serde(default)]
    pub lost: bool,
}

impl DelegationResult {
    /// Why a run did not complete, without what the agent said before.
    pub fn reason(&self) -> &str {
        self.summary.split("\n\n").next().unwrap_or_default()
    }
}

/// How an agent gets an answer before it goes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asks {
    /// Not at all. What it may do is settled before it starts.
    No,
    /// It calls a tool that we offer.
    Tool,
    /// It asks in its own way, and we answer by `Delegation::consent`.
    Itself,
}

/// A task-level vendor agent that owns its own loop. Never used for a single step.
#[async_trait]
pub trait AgentBackend: Send + Sync {
    /// "claude", "codex", "agy".
    fn id(&self) -> &str;
    fn family(&self) -> &str;
    /// Binary found on PATH.
    fn available(&self) -> bool;
    /// The most bytes one task's text may have. A longer one is an error, never cut.
    fn prompt_limit(&self) -> usize {
        usize::MAX
    }
    /// Whether it can stop before a change and wait for the answer.
    async fn asks(&self) -> Asks {
        Asks::No
    }
    /// Whether it can be told something in the middle of its work. It reads `Delegation::messages` then.
    /// Where that depends on the version of a program, it is known once `asks` has been called.
    fn takes_messages(&self) -> bool {
        false
    }
    /// Whether the user can tell it to shorten its conversation. Its `run` then gets `/compact`, with what
    /// the user said about it, as the whole task and the session to do it in.
    fn shortens(&self) -> bool {
        false
    }
    /// Cancelling kills and reaps the whole process group before returning.
    async fn run(
        &self,
        task: Delegation,
        live: LiveSink,
        cancel: CancellationToken,
    ) -> Result<DelegationResult>;
}

/// Ephemeral progress for a renderer. Never a source of truth for resume. Some of it is kept, but only to
/// show it again.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LiveEvent {
    Text {
        text: String,
    },
    /// The final answer of one agent of a team. It takes the place of what was shown while it wrote.
    Answer {
        agent: String,
        text: String,
    },
    Thinking {
        text: String,
    },
    ToolStart {
        call: ToolCall,
    },
    ToolOutput {
        call_id: String,
        chunk: String,
    },
    ToolEnd {
        result: ToolResult,
    },
    Usage {
        usage: Usage,
        cost_usd: Option<String>,
    },
    /// How full the conversation is, in tokens. Not every agent says so.
    Context {
        used: u64,
        window: u64,
    },
    Routing {
        role: Role,
        backend: String,
        /// `env:` and a variable when only the key found there speaks for this model.
        trigger: String,
    },
    /// A swarm task has started or ended.
    Task {
        id: String,
        state: String,
    },
    /// Checks have started. They can take minutes.
    Checking {
        what: String,
    },
    Verify {
        evidence: Evidence,
    },
    Recovery {
        action: String,
    },
    /// Nothing is lost: the same request goes out again in `seconds`, 0 when an agent does not say
    /// when. `attempt` counts these waits since the last answer. Any other event ends the wait.
    Waiting {
        reason: String,
        seconds: u64,
        attempt: u32,
    },
    Notice {
        text: String,
    },
    /// The user said this in the middle of the work, and whoever works has read it now.
    Message {
        text: String,
        /// How many events the session had before it.
        events: u64,
        /// What came with it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<Attachment>,
    },
    Error {
        message: String,
    },
    /// Progress from a delegated or swarm agent.
    Agent {
        agent: String,
        event: Box<LiveEvent>,
    },
    TurnEnd,
}

impl LiveEvent {
    /// The agent of a team that this is about. `None` for whoever leads the turn.
    pub fn member(&self) -> Option<&str> {
        match self {
            Self::Agent { agent, .. }
            | Self::Answer { agent, .. }
            | Self::Task { id: agent, .. } => Some(agent),
            _ => None,
        }
    }
}

/// Cheap cloneable sender. Sending never fails and never blocks.
#[derive(Debug, Clone, Default)]
pub struct LiveSink {
    events: Option<UnboundedSender<LiveEvent>>,
    agent: Option<String>,
    keeper: Option<Keeper>,
    stop: Option<CancellationToken>,
}

/// Gets the events too, and writes them down.
#[derive(Debug, Clone)]
struct Keeper {
    to: UnboundedSender<LiveEvent>,
    /// Else only the notices, because whoever sends writes down the rest.
    all: bool,
}

impl LiveSink {
    pub fn new(sender: UnboundedSender<LiveEvent>) -> Self {
        Self {
            events: Some(sender),
            ..Self::default()
        }
    }

    /// Drops everything. For tests and quiet runs.
    pub fn null() -> Self {
        Self::default()
    }

    /// A sink whose events are wrapped in `LiveEvent::Agent` under this label.
    pub fn for_agent(&self, agent: impl Into<String>) -> Self {
        Self {
            agent: Some(agent.into()),
            ..self.clone()
        }
    }

    /// The same sink, for somebody whose work is also written down. What has a keeper stays with it.
    pub fn kept_by(&self, to: &UnboundedSender<LiveEvent>) -> Self {
        self.with_keeper(to, true)
    }

    /// The same for somebody who writes down everything but notices.
    pub fn notices_kept_by(&self, to: &UnboundedSender<LiveEvent>) -> Self {
        self.with_keeper(to, false)
    }

    fn with_keeper(&self, to: &UnboundedSender<LiveEvent>, all: bool) -> Self {
        let to = to.clone();
        let old = self.keeper.clone().filter(|keeper| keeper.all);
        Self {
            keeper: Some(old.unwrap_or(Keeper { to, all })),
            ..self.clone()
        }
    }

    /// The same sink, for somebody whom this token stops. A program reports the work that a stop ended
    /// as failed or refused, each in its own way.
    pub fn stopped_by(&self, stop: &CancellationToken) -> Self {
        Self {
            stop: Some(stop.clone()),
            ..self.clone()
        }
    }

    /// Whose events these are. `None` for the one that leads.
    pub fn agent(&self) -> Option<&str> {
        self.agent.as_deref()
    }

    pub fn send(&self, mut event: LiveEvent) {
        if let LiveEvent::ToolEnd { result } = &mut event
            && matches!(result.outcome, Outcome::Error | Outcome::Denied)
            && self.stop.as_ref().is_some_and(|stop| stop.is_cancelled())
        {
            result.outcome = Outcome::Cancelled;
        }
        let keeper = self.keeper.as_ref();
        let keeper = keeper.filter(|k| k.all || matches!(event, LiveEvent::Notice { .. }));
        let event = match &self.agent {
            Some(agent) => LiveEvent::Agent {
                agent: agent.clone(),
                event: Box::new(event),
            },
            None => event,
        };
        if let Some(keeper) = keeper {
            // It is gone only when the session is, and nobody could write it down then.
            let _ = keeper.to.send(event.clone());
        }
        if let Some(sender) = &self.events {
            // A closed receiver means the UI is gone; the durable record is unaffected.
            let _ = sender.send(event);
        }
    }

    pub fn notice(&self, text: impl Into<String>) {
        self.send(LiveEvent::Notice { text: text.into() });
    }
}
