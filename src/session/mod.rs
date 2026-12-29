//! Canonical JSONL session history, the tool-call ledger, and the disposable SQLite projection.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::media::Media;
use crate::pdf;
use crate::protocol::{Attachment, Outcome, ToolCall, ToolResult, Usage};
use crate::redaction::{redact_text, redact_value};
use crate::vcs::git;
use crate::workspace::FileLock;
use crate::{Error, Result, state};

pub mod back;
pub mod projection;

/// One immutable line. `sequence` orders a session; time is informational.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub schema_version: u32,
    pub event_id: String,
    pub session_id: String,
    pub sequence: u64,
    pub recorded_at: chrono::DateTime<chrono::Utc>,
    #[serde(rename = "type")]
    pub kind: String,
    pub payload: Value,
}

/// Where a history comes from. A project can bring one along, with any words in it, and a model reads those as
/// said by the user.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub enum Origin {
    #[default]
    Here,
    /// Git keeps its file.
    Project,
    /// Git could not tell, for this reason.
    Unknown(String),
}

impl Origin {
    /// That this `what` may be somebody else's, `None` when it is not.
    pub fn told(&self, what: &str) -> Option<String> {
        match self {
            Self::Here => None,
            Self::Project => Some(format!("This {what} came with the project.")),
            Self::Unknown(why) => Some(format!(
                "Git could not tell whether this {what} came with the project ({why})."
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionSummary {
    pub id: String,
    pub started_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    /// First user message, shortened.
    pub title: String,
    pub events: u64,
    /// Ends in `+` when some replies had no known price, so the real cost is higher.
    pub cost_usd: String,
    /// The history is damaged: only `id` and the file's own times are known. Listed last.
    pub unreadable: bool,
    pub origin: Origin,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CostRecord {
    pub backend: String,
    pub usage: Usage,
    pub latency_ms: u64,
    /// Exact decimal string. `None` means unknown or subscription, never zero.
    pub cost_usd: Option<String>,
    /// "metered", "subscription", "local" or "unknown".
    pub billing: String,
    /// What it was for, when it was no step of the work: "summary".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
}

const SCHEMA_VERSION: u32 = 1;
const BLOBS: &str = "blobs";
const STARTED: &str = "session_started";
const RECOVERED: &str = "session_recovered";
const CALL: &str = "tool_call_emitted";
const RESULT: &str = "tool_result_recorded";
const COST: &str = "cost_recorded";
/// Kinds that must survive a power cut before anything acts on them.
const DURABLE: [&str; 4] = [STARTED, RECOVERED, CALL, RESULT];
const TITLE_CHARS: usize = 80;
pub(crate) const ASK_GIT: Duration = Duration::from_secs(10);

/// Locates sessions under `<root>/sessions/<id>.jsonl`, with `blobs/` and `recovery/` beside it.
#[derive(Clone)]
pub struct SessionStore {
    root: PathBuf,
    secrets: Vec<String>,
}

// Hand-written so that `{:?}` can never print the registered secrets.
impl std::fmt::Debug for SessionStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionStore")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl SessionStore {
    /// `secrets` are exact values scrubbed from everything written.
    pub fn new(root: impl Into<PathBuf>, secrets: Vec<String>) -> Self {
        Self {
            root: root.into(),
            secrets,
        }
    }

    /// Bytes that stored content takes, pictures and PDFs above all.
    pub fn stored(&self) -> u64 {
        let files = fs::read_dir(self.root.join(BLOBS)).into_iter().flatten();
        let sizes = files.filter_map(|file| Some(file.ok()?.metadata().ok()?.len()));
        sizes.sum()
    }

    pub fn create(&self) -> Result<Session> {
        let id = uuid::Uuid::new_v4().to_string();
        let sessions = self.root.join("sessions");
        state::folder(&sessions)?;
        let lock = self.lock(&id)?;
        let path = self.event_path(&id);
        let file = private().append(true).create_new(true).open(&path)?;
        let mut session = self.session(id, path, file, lock, Vec::new());
        session.append(STARTED, json!({}))?;
        state::sync_dir(&sessions)?;
        Ok(session)
    }

    /// Take the writer lock, repair an incomplete last line, close interrupted calls.
    pub fn resume(&self, id: &str) -> Result<Session> {
        let path = self.existing(id)?;
        let lock = self.lock(id)?;
        let mut raw = fs::read(&path)?;
        // A crash can cut just the newline off a complete event.
        let last = raw.rsplit(|b| *b == b'\n').next().unwrap_or_default();
        let unterminated = serde_json::from_slice::<Event>(last).is_ok();
        if unterminated {
            raw.push(b'\n');
        }
        let valid = raw.iter().rposition(|b| *b == b'\n').map_or(0, |at| at + 1);
        let (history, tail) = raw.split_at(valid);
        if !tail.is_empty() && history.is_empty() {
            return Err(corrupt(id, "no complete event before the damaged tail"));
        }
        // Validate everything we keep before touching the file.
        let events = replay(history, &path, id)?;
        let file = OpenOptions::new().append(true).open(&path)?;
        let origin = self.origin(id);
        let mut session = self.session(id.to_owned(), path, file, lock, events);
        session.origin = origin;
        if unterminated {
            session.file.write_all(b"\n")?;
        }
        if !tail.is_empty() {
            let name = format!("{id}-{}.tail", uuid::Uuid::new_v4().simple());
            let recovery = self.root.join("recovery").join(&name);
            state::write(&recovery, &self.redact_bytes(tail))?;
            shorten(&session.path, history.len() as u64)?;
            session.append(RECOVERED, json!({ "rejected_tail": name }))?;
        }
        session.close_interrupted()?;
        if session.origin != Origin::Here {
            session.brought = session.events.len() as u64;
        }
        Ok(session)
    }

    /// Strict replay without the lock.
    pub fn read(&self, id: &str) -> Result<Vec<Event>> {
        let path = self.existing(id)?;
        replay(&fs::read(&path)?, &path, id)
    }

    /// The last session of this user where something was said. Opening a chat and leaving it writes one too.
    pub fn latest(&self) -> Result<SessionSummary> {
        let mut said = self.list()?;
        said.retain(|s| !s.title.is_empty());
        let by_id = "see `varuna sessions` for its id, and open it with `varuna --resume <id>`";
        if let Some(Origin::Unknown(why)) = said.first().map(|s| &s.origin) {
            return Err(Error::Other(format!(
                "git could not tell which sessions came with the project ({why}). To go on with one, {by_id}"
            )));
        }
        let brought = said.len();
        said.retain(|s| s.origin == Origin::Here);
        match (said.is_empty(), brought) {
            (false, _) => Ok(said.swap_remove(0)),
            (true, 0) => Err(Error::Other("there is no session here yet".into())),
            (true, _) => Err(Error::Other(format!(
                "there is no session of yours here yet. One came with the project: {by_id}"
            ))),
        }
    }

    /// Whether this session came with the project.
    pub fn origin(&self, id: &str) -> Origin {
        origin_of(&file_name(id), &self.brought())
    }

    /// The files in the repository that a session here can have its name from.
    fn brought(&self) -> Result<HashSet<String>> {
        git::kept_now(&self.root.join("sessions"), ".jsonl", ASK_GIT)
    }

    /// Newest first; damaged ones last, so the first entry can be resumed.
    pub fn list(&self) -> Result<Vec<SessionSummary>> {
        let entries = match fs::read_dir(self.root.join("sessions")) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        // Only a cache: every failure in it falls back to reading the JSONL.
        let cache = projection::Projection::open(&self.root.join("sessions.sqlite3")).ok();
        let brought = self.brought();
        let mut out: Vec<SessionSummary> = Vec::new();
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_none_or(|e| e != "jsonl") {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(meta) = path.symlink_metadata() else {
                continue;
            };
            let stamp = projection::Stamp::of(&meta);
            // A link that came with the project can lead anywhere, also to something without an end.
            let is_ours = state::check(&path).is_ok() && meta.is_file();
            if let Some(summary) = cache.as_ref().and_then(|c| c.get(id, stamp)) {
                out.push(summary);
            } else if let Some(summary) = is_ours.then(|| summarize(&path, id)).flatten() {
                if let Some(cache) = &cache {
                    cache.put(&summary, stamp);
                }
                out.push(summary);
            } else {
                let changed = meta.modified().map(Into::into).unwrap_or_default();
                out.push(SessionSummary {
                    id: id.to_owned(),
                    started_at: changed,
                    updated_at: changed,
                    title: "(unreadable)".into(),
                    events: 0,
                    cost_usd: "0".into(),
                    unreadable: true,
                    origin: Origin::Here,
                });
            }
        }
        // The cache can have come with the project too.
        out.iter_mut()
            .for_each(|one| one.origin = origin_of(&file_name(&one.id), &brought));
        out.sort_by(|a, b| {
            a.unreadable
                .cmp(&b.unreadable)
                .then_with(|| b.updated_at.cmp(&a.updated_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(out)
    }

    fn session(
        &self,
        id: String,
        path: PathBuf,
        file: File,
        lock: FileLock,
        events: Vec<Event>,
    ) -> Session {
        Session {
            id,
            path,
            store: self.clone(),
            file,
            _lock: lock,
            origin: Origin::Here,
            brought: 0,
            events,
            broken: false,
        }
    }

    fn event_path(&self, id: &str) -> PathBuf {
        self.root.join("sessions").join(format!("{id}.jsonl"))
    }

    /// The history file of a session that exists. Rejects ids that could leave the root.
    fn existing(&self, id: &str) -> Result<PathBuf> {
        let portable = (1..=128).contains(&id.len())
            && id.starts_with(|c: char| c.is_ascii_alphanumeric())
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        let path = self.event_path(id);
        if portable && path.is_file() {
            state::check(&path)?;
            Ok(path)
        } else {
            Err(Error::Other(format!(
                "Session '{}' does not exist. List sessions to find a valid id.",
                redact_text(id, &self.secrets)
            )))
        }
    }

    fn lock(&self, id: &str) -> Result<FileLock> {
        let path = self.root.join("sessions").join(format!("{id}.lock"));
        state::check(&path)?;
        // Windows does not lock a file that is open for appending only.
        let file = private()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(FileLock(file)),
            Err(TryLockError::WouldBlock) => Err(Error::SessionBusy(id.to_owned())),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }

    /// Under the name of its content, which is returned.
    fn put(&self, name: &str, content: &[u8]) -> Result<()> {
        if self.kept(name, content.len()).is_none() {
            state::write(&self.root.join(BLOBS).join(name), content)?;
        }
        Ok(())
    }

    /// The same for whoever opens it, so only when it is what was stored.
    pub fn whole_media(&self, attachment: &Attachment) -> Option<PathBuf> {
        // The history may have come with a repository, and other endings can start a program.
        let (_, ending) = attachment.file.split_once('.')?;
        let is_shown = ["png", "jpg", "pdf"].contains(&ending);
        self.kept(&attachment.file, attachment.bytes)
            .filter(|_| is_shown)?;
        Some(self.media_path(attachment))
    }

    pub(crate) fn media_path(&self, attachment: &Attachment) -> PathBuf {
        self.root.join(BLOBS).join(&attachment.file)
    }

    /// Store a picture or a PDF as it is, because hiding a secret in it would break it.
    pub(crate) fn put_media(&self, media: &Media) -> Result<Attachment> {
        let one = attachment(media);
        self.put(&one.file, &media.bytes)?;
        Ok(one)
    }

    pub(crate) fn media(&self, attachment: &Attachment) -> Option<Vec<u8>> {
        self.kept(&attachment.file, attachment.bytes)
    }

    /// What is stored under a name, if it is what the name says.
    fn kept(&self, name: &str, bytes: usize) -> Option<Vec<u8>> {
        let path = self.root.join(BLOBS).join(name);
        // The folder may have come with a repository, with anything in it.
        let found = fs::symlink_metadata(&path).ok()?;
        if !found.is_file() || found.len() != bytes as u64 {
            return None;
        }
        let content = fs::read(path).ok()?;
        (name.split('.').next()? == digest(&content)).then_some(content)
    }

    fn redact_bytes(&self, bytes: &[u8]) -> Vec<u8> {
        if let Ok(text) = std::str::from_utf8(bytes) {
            return redact_text(text, &self.secrets).into_bytes();
        }
        let mut out = bytes.to_vec();
        for secret in self.secrets.iter().filter(|s| !s.is_empty()) {
            let needle = secret.as_bytes();
            let mut from = 0;
            while let Some(at) = out[from..].windows(needle.len()).position(|w| w == needle) {
                let at = from + at;
                out.splice(at..at + needle.len(), crate::redaction::MARKER.bytes());
                from = at + crate::redaction::MARKER.len();
            }
        }
        out
    }
}

/// An open session. Holds the single-writer lock until dropped.
pub struct Session {
    id: String,
    path: PathBuf,
    store: SessionStore,
    file: File,
    _lock: FileLock,
    events: Vec<Event>,
    origin: Origin,
    /// How many of the events were there when it was opened, if it may have come with the project.
    brought: u64,
    /// A failed write could not be rolled back; appending more would corrupt the history.
    broken: bool,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("id", &self.id)
            .field("events", &self.events.len())
            .finish_non_exhaustive()
    }
}

impl Session {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn origin(&self) -> &Origin {
        &self.origin
    }

    /// Whether this was written here, by this user and their models. In a session that may have come with the
    /// project only what was added since it was opened counts.
    pub fn is_ours(&self, event: &Event) -> bool {
        event.sequence > self.brought
    }

    /// Redact, append one line, flush. Fsyncs for calls, results and recovery.
    pub fn append(&mut self, kind: &str, payload: Value) -> Result<Event> {
        if self.broken {
            return Err(Error::Other(format!(
                "Session '{}' had a failed write. Resume it again to repair it.",
                self.id
            )));
        }
        let event = Event {
            schema_version: SCHEMA_VERSION,
            event_id: uuid::Uuid::new_v4().to_string(),
            session_id: self.id.clone(),
            sequence: self.events.len() as u64 + 1,
            recorded_at: chrono::Utc::now(),
            kind: kind.to_owned(),
            payload: redact_value(&payload, &self.store.secrets),
        };
        let mut line = serde_json::to_vec(&event)?;
        line.push(b'\n');
        let before = self.file.metadata()?.len();
        let written = self.file.write_all(&line).and_then(|()| {
            if DURABLE.contains(&kind) {
                self.file.sync_data()
            } else {
                Ok(())
            }
        });
        if let Err(error) = written {
            self.broken = shorten(&self.path, before).is_err();
            return Err(error.into());
        }
        self.events.push(event.clone());
        Ok(event)
    }

    /// In-memory view of everything written so far.
    pub fn events(&self) -> &[Event] {
        &self.events
    }

    /// Durable before dispatch. Kind `tool_call_emitted`, payload = the ToolCall.
    pub fn emit_call(&mut self, call: &ToolCall) -> Result<()> {
        let payload = redact_value(&serde_json::to_value(call)?, &self.store.secrets);
        if self.payloads(CALL).any(|p| p["id"] == payload["id"]) {
            return Err(Error::Ledger(format!(
                "tool call '{}' was already emitted",
                call.id
            )));
        }
        self.append(CALL, payload).map(drop)
    }

    /// Exactly one terminal result per call. An identical repeat is a no-op; a different one is `Error::Ledger`.
    pub fn record_result(&mut self, result: &ToolResult) -> Result<()> {
        let payload = redact_value(&serde_json::to_value(result)?, &self.store.secrets);
        let id = &payload["call_id"];
        if !self.payloads(CALL).any(|p| p["id"] == *id) {
            return Err(Error::Ledger(format!(
                "tool call '{}' was not emitted",
                result.call_id
            )));
        }
        let repeat = self
            .payloads(RESULT)
            .find(|p| p["call_id"] == *id)
            .map(|p| *p == payload);
        match repeat {
            Some(true) => Ok(()),
            Some(false) => Err(Error::Ledger(format!(
                "tool call '{}' already has a different result",
                result.call_id
            ))),
            None => self.append(RESULT, payload).map(drop),
        }
    }

    pub fn pending_calls(&self) -> Vec<String> {
        let done: HashSet<&str> = self
            .payloads(RESULT)
            .filter_map(|p| p["call_id"].as_str())
            .collect();
        self.payloads(CALL)
            .filter_map(|p| p["id"].as_str())
            .filter(|id| !done.contains(id))
            .map(str::to_owned)
            .collect()
    }

    /// Give every call that has no result one that says so.
    pub fn close_interrupted(&mut self) -> Result<()> {
        for call_id in self.pending_calls() {
            self.record_result(&ToolResult {
                call_id,
                outcome: Outcome::Interrupted,
                content: "Interrupted: the result of this call was not saved. \
                          Check what it changed before retrying."
                    .into(),
                diff: None,
                data: Value::Null,
                attachments: Vec::new(),
            })?;
        }
        Ok(())
    }

    pub fn record_cost(&mut self, cost: &CostRecord) -> Result<()> {
        if let Some(amount) = &cost.cost_usd
            && !Decimal::from_str_exact(amount).is_ok_and(|d| d >= Decimal::ZERO)
        {
            return Err(Error::Ledger(
                "cost_usd must be a non-negative exact decimal string, or None if unknown".into(),
            ));
        }
        self.append(COST, serde_json::to_value(cost)?).map(drop)
    }

    /// Exact metered total. Unknown amounts are not counted as zero-cost silently; see `CostRecord`.
    pub fn total_cost_usd(&self) -> String {
        total(&self.events)
    }

    /// How much of that was for something else than the work. `None` when nothing was.
    pub fn cost_of(&self, purpose: &str) -> Option<String> {
        let of = |e: &&Event| e.kind == COST && e.payload["purpose"] == purpose;
        let events: Vec<Event> = self.events.iter().filter(of).cloned().collect();
        (!events.is_empty()).then(|| total(&events))
    }

    pub fn unpriced(&self) -> usize {
        unpriced(&self.events)
    }

    /// The total for a program that reads it. `None` when a part of it is not known: unknown is not free.
    pub fn whole_cost_usd(&self) -> Option<String> {
        (self.unpriced() == 0).then(|| self.total_cost_usd())
    }

    /// Store large content by SHA-256; returns the digest. Durable before it is referenced.
    pub fn put_blob(&self, bytes: &[u8]) -> Result<String> {
        let content = self.store.redact_bytes(bytes);
        let name = digest(&content);
        self.store.put(&name, &content)?;
        Ok(name)
    }

    pub fn put_media(&self, media: &Media) -> Result<Attachment> {
        self.store.put_media(media)
    }

    /// Where it is kept.
    pub fn store(&self) -> &SessionStore {
        &self.store
    }

    /// The content of a stored picture or PDF. `None` when it is gone, or is not what was stored.
    pub fn media(&self, attachment: &Attachment) -> Option<Vec<u8>> {
        self.store.media(attachment)
    }

    /// Where other programs find it.
    pub fn media_path(&self, attachment: &Attachment) -> PathBuf {
        self.store.media_path(attachment)
    }

    fn payloads<'a>(&'a self, kind: &'a str) -> impl Iterator<Item = &'a Value> {
        self.events
            .iter()
            .filter(move |e| e.kind == kind)
            .map(|e| &e.payload)
    }
}

/// How it will be known once it is in the store. The ending lets other programs open it.
pub fn attachment(media: &Media) -> Attachment {
    let ending = match media.mime {
        "image/png" => ".png",
        pdf::MIME => ".pdf",
        _ => ".jpg",
    };
    Attachment {
        label: String::new(),
        file: digest(&media.bytes) + ending,
        name: media.name.clone(),
        mime: media.mime.into(),
        bytes: media.bytes.len(),
        width: media.width,
        height: media.height,
        pages: media.pages,
    }
}

fn digest(content: &[u8]) -> String {
    let digest = Sha256::digest(content);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn corrupt(id: &str, what: &str) -> Error {
    Error::SessionCorrupt(format!(
        "session {id}: {what}. The file was left unchanged."
    ))
}

/// Strict: every line is a schema-1 event of this session, in gap-free order.
fn replay(raw: &[u8], path: &Path, id: &str) -> Result<Vec<Event>> {
    let body = raw.strip_suffix(b"\n").unwrap_or(raw);
    if body.is_empty() {
        return Err(corrupt(id, "the history is empty"));
    }
    let mut seen = HashSet::new();
    let mut events = Vec::new();
    for (index, line) in body.split(|b| *b == b'\n').enumerate() {
        let number = index as u64 + 1;
        let bad = |what: &str| {
            let fix = match number {
                1 => "Nothing before it can be saved, so start a new session".to_owned(),
                _ => format!(
                    "To keep everything before it, copy {} somewhere safe, then delete line {number} and all lines after it",
                    path.display()
                ),
            };
            corrupt(id, &format!("line {number} {what}. {fix}"))
        };
        // The parser's message can quote file content, so it is not passed on.
        let event: Event = serde_json::from_slice(line).map_err(|_| bad("is not a valid event"))?;
        if event.schema_version != SCHEMA_VERSION || event.session_id != id {
            return Err(bad("has the wrong schema version or session id"));
        }
        if event.sequence != number || !seen.insert(event.event_id.clone()) {
            return Err(bad("breaks the sequence"));
        }
        events.push(event);
    }
    Ok(events)
}

fn total(events: &[Event]) -> String {
    events
        .iter()
        .filter(|e| e.kind == COST)
        .filter_map(|e| Decimal::from_str(e.payload["cost_usd"].as_str()?).ok())
        .fold(Decimal::ZERO, Decimal::saturating_add)
        .to_string()
}

/// Replies whose price is not known. Local models and agent subscriptions are not among them.
fn unpriced(events: &[Event]) -> usize {
    let unknown = |e: &&Event| e.kind == "cost_recorded" && e.payload["billing"] == "unknown";
    events.iter().filter(unknown).count()
}

fn file_name(id: &str) -> String {
    format!("{id}.jsonl")
}

/// Of the file with this name, when these are the ones that git keeps.
pub(crate) fn origin_of(file: &str, brought: &Result<HashSet<String>>) -> Origin {
    match brought {
        Ok(names) if names.contains(&file.to_ascii_lowercase()) => Origin::Project,
        Ok(_) => Origin::Here,
        Err(error) => Origin::Unknown(error.to_string()),
    }
}

/// `None` for a history that cannot be read; it still fails loudly on `resume` and `read`.
fn summarize(path: &Path, id: &str) -> Option<SessionSummary> {
    let raw = fs::read(path).ok()?;
    // A writer may be mid-line; only complete lines count here.
    let complete = raw.iter().rposition(|b| *b == b'\n')? + 1;
    let events = replay(&raw[..complete], path, id).ok()?;
    let words = |e: &Event| {
        let user = e.kind.starts_with("user") || e.payload["role"] == "user";
        let keys: &[&str] = if user { &["typed", "text"] } else { &["goal"] };
        let mut words = keys.iter().filter_map(|key| e.payload[*key].as_str());
        words.next().map(String::from)
    };
    // What was taken back still says what the chat was about, when nothing else does.
    let mut now = back::Now::of(&events).events.into_iter();
    let title = now
        .find_map(words)
        .or_else(|| events.iter().find_map(words));
    let title = title.unwrap_or_default();
    Some(SessionSummary {
        id: id.to_owned(),
        started_at: events.first()?.recorded_at,
        updated_at: events.last()?.recorded_at,
        title: title
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(TITLE_CHARS)
            .collect(),
        events: events.len() as u64,
        cost_usd: total(&events) + if unpriced(&events) > 0 { "+" } else { "" },
        unreadable: false,
        origin: Origin::Here,
    })
}

/// Open options for files only the user may read.
fn private() -> OpenOptions {
    #[cfg(unix)]
    {
        let mut options = OpenOptions::new();
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options
    }
    // On Windows a user's folder is closed to others already.
    #[cfg(windows)]
    OpenOptions::new()
}

/// Through a handle of its own: on Windows, one that appends cannot do it.
fn shorten(path: &Path, bytes: u64) -> std::io::Result<()> {
    let file = OpenOptions::new().write(true).open(path)?;
    file.set_len(bytes)?;
    file.sync_all()
}

#[cfg(test)]
mod tests;
