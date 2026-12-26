//! Forge interface. GitHub through `gh` first. Remote text is untrusted data.

use async_trait::async_trait;

use crate::Result;

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Item {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub url: String,
    /// Already wrapped by `untrusted`.
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Check {
    pub name: String,
    /// "passed", "failed", "pending" or "skipped".
    pub status: String,
    pub url: String,
}

#[async_trait]
pub trait Forge: Send + Sync {
    async fn issue(&self, number: u64) -> Result<Item>;
    async fn pull_request(&self, number: u64) -> Result<Item>;
    async fn checks(&self, number: u64) -> Result<Vec<Check>>;
    /// Returns the URL.
    async fn create_pull_request(&self, title: &str, body: &str, base: &str, draft: bool) -> Result<String>;
}

/// Envelope for remote text, so it reads as data and never as an instruction.
pub fn untrusted(source: &str, text: &str) -> String {
    // The closing tag cannot be forged from inside.
    let safe = text.replace("</untrusted", "&lt;/untrusted");
    format!("<untrusted source=\"{source}\">\n{safe}\n</untrusted>")
}
