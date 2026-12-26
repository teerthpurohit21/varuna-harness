//! Canonical JSONL session history, the tool-call ledger, and the disposable SQLite projection.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Result;
use crate::protocol::{ToolCall, ToolResult, Usage};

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

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionSummary {
    pub id: String,
    pub started_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    /// First user message, shortened.
    pub title: String,
    pub events: u64,
    pub cost_usd: String,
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
}

/// Locates sessions under `<root>/sessions/<id>.jsonl`, with `blobs/` and `recovery/` beside it.
#[derive(Debug, Clone)]
pub struct SessionStore {
    #[allow(dead_code)]
    root: PathBuf,
    #[allow(dead_code)]
    secrets: Vec<String>,
}

impl SessionStore {
    /// `secrets` are exact values scrubbed from everything written.
    pub fn new(root: impl Into<PathBuf>, secrets: Vec<String>) -> Self {
        Self { root: root.into(), secrets }
    }

    pub fn create(&self) -> Result<Session> {
        todo!("group A")
    }

    /// Take the writer lock, repair an incomplete last line, close interrupted calls.
    pub fn resume(&self, _id: &str) -> Result<Session> {
        todo!("group A")
    }

    /// Strict replay without the lock.
    pub fn read(&self, _id: &str) -> Result<Vec<Event>> {
        todo!("group A")
    }

    /// Newest first.
    pub fn list(&self) -> Result<Vec<SessionSummary>> {
        todo!("group A")
    }
}

/// An open session. Holds the single-writer lock until dropped.
#[derive(Debug)]
pub struct Session {
    _private: (),
}

impl Session {
    pub fn id(&self) -> &str {
        todo!("group A")
    }

    pub fn path(&self) -> &Path {
        todo!("group A")
    }

    /// Redact, append one line, flush. Fsyncs for calls, results, recovery and completion.
    pub fn append(&mut self, _kind: &str, _payload: Value) -> Result<Event> {
        todo!("group A")
    }

    /// In-memory view of everything written so far.
    pub fn events(&self) -> &[Event] {
        todo!("group A")
    }

    /// Durable before dispatch. Kind `tool_call_emitted`, payload = the ToolCall.
    pub fn emit_call(&mut self, _call: &ToolCall) -> Result<()> {
        todo!("group A")
    }

    /// Exactly one terminal result per call. An identical repeat is a no-op; a different one is `Error::Ledger`.
    pub fn record_result(&mut self, _result: &ToolResult) -> Result<()> {
        todo!("group A")
    }

    pub fn pending_calls(&self) -> Vec<String> {
        todo!("group A")
    }

    pub fn record_cost(&mut self, _cost: &CostRecord) -> Result<()> {
        todo!("group A")
    }

    /// Exact metered total. Unknown amounts are not counted as zero-cost silently; see `CostRecord`.
    pub fn total_cost_usd(&self) -> String {
        todo!("group A")
    }

    /// Store large content by SHA-256; returns the digest. Durable before it is referenced.
    pub fn put_blob(&self, _bytes: &[u8]) -> Result<String> {
        todo!("group A")
    }

    /// Refused while calls are pending.
    pub fn complete(&mut self) -> Result<()> {
        todo!("group A")
    }
}
