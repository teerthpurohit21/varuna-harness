//! The code graph: indexed once, invalidated by content hash, queried under a budget.

use std::path::{Path, PathBuf};

use crate::Result;
use crate::workspace::Workspace;

pub mod syntax;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct RefreshStats {
    pub files: usize,
    pub reused: usize,
    pub parsed: usize,
    pub removed: usize,
}

/// Persisted at `.varuna/graph.json`.
#[derive(Debug)]
pub struct Graph {
    _private: (),
}

impl Graph {
    /// Load the saved index (discarding a corrupt or old one) and refresh it.
    pub fn open(_workspace: &Workspace) -> Result<Self> {
        todo!("group E")
    }

    /// Re-parse only files whose content hash changed. Gitignore-aware.
    pub fn refresh(&mut self) -> Result<RefreshStats> {
        todo!("group E")
    }

    /// Ranked symbols and files for a question, with `path:line` for each, within `max_tokens`.
    /// `scope` limits results to these workspace-relative prefixes; empty means everything.
    pub fn query(&self, _question: &str, _scope: &[String], _max_tokens: usize) -> String {
        todo!("group E")
    }

    /// Short map of the most referenced files and their main symbols.
    pub fn repo_map(&self, _scope: &[String], _max_tokens: usize) -> String {
        todo!("group E")
    }

    /// Files that reference something defined in `path`. Nearest first.
    pub fn dependents(&self, _path: &Path) -> Vec<PathBuf> {
        todo!("group E")
    }
}
