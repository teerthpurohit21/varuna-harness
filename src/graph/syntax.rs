//! Tree-sitter parsing, shared by the graph and the syntax rung.

use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxError {
    /// 1-based.
    pub line: usize,
    pub column: usize,
    pub message: String,
}

/// `None` when the language is not supported. An empty list means it parses.
pub fn check(_path: &Path, _source: &str) -> Option<Vec<SyntaxError>> {
    todo!("group E")
}
