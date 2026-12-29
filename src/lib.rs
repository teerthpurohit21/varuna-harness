//! Varuna: a model-agnostic control plane for coding agents.

pub mod acp;
pub mod agents;
pub mod auth;
pub mod backends;
pub mod cli;
pub mod config;
pub mod engine;
pub mod error;
pub mod eval;
pub mod extend;
mod files;
pub mod graph;
pub mod mcp;
pub mod media;
pub mod pdf;
mod pending;
pub mod permissions;
pub mod picture;
pub(crate) mod process;
pub mod protocol;
pub mod redaction;
pub(crate) mod research;
pub mod session;
pub(crate) mod state;
pub mod swarm;
pub mod tools;
pub mod vcs;
pub mod verify;
pub mod workspace;

pub use error::{BackendErrorKind, Error, Result};
pub use process::was_guard;
