//! One root error. Variants exist only where a caller branches on them.

use std::time::Duration;

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Why a backend call failed. Decides recovery; none of these ever escalates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendErrorKind {
    /// Credential rejected. Surfaces as "reconnect", never as a model error.
    Auth,
    RateLimit,
    ContextOverflow,
    /// Connection reset, DNS failure, 5xx.
    Transport,
    Timeout,
    /// The provider answered with something we could not decode.
    Malformed,
    /// 4xx we caused: bad model name, invalid request.
    InvalidRequest,
    /// Not installed or not running.
    Unavailable,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Invalid configuration: {0}")]
    Config(String),
    #[error("Reconnect needed: {0}")]
    Credential(String),
    #[error("{provider}: {message}")]
    Backend {
        provider: String,
        kind: BackendErrorKind,
        message: String,
        retry_after: Option<Duration>,
    },
    #[error("Permission denied: {0}")]
    Permission(String),
    #[error("No approved plan: {0}")]
    PhaseGate(String),
    #[error("Project not trusted: {0}")]
    Trust(String),
    #[error("Session '{0}' is already open in another process")]
    SessionBusy(String),
    #[error("Session history is corrupt: {0}")]
    SessionCorrupt(String),
    #[error("Ledger invariant broken: {0}")]
    Ledger(String),
    /// A tool refused or failed. The text is shown to the model, so it names the next safe action.
    #[error("{0}")]
    Tool(String),
    #[error("Cancelled")]
    Cancelled,
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Other(String),
}

impl Error {
    pub fn backend(provider: &str, kind: BackendErrorKind, message: impl Into<String>) -> Self {
        Self::Backend {
            provider: provider.into(),
            kind,
            message: message.into(),
            retry_after: None,
        }
    }

    pub fn tool(message: impl Into<String>) -> Self {
        Self::Tool(message.into())
    }

    /// Stable process exit code per failure class.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Config(_) => 2,
            Self::Credential(_) => 3,
            Self::Permission(_) | Self::PhaseGate(_) | Self::Trust(_) => 4,
            Self::SessionBusy(_) | Self::SessionCorrupt(_) | Self::Ledger(_) => 5,
            Self::Backend { .. } => 6,
            Self::Cancelled => 130,
            _ => 1,
        }
    }
}
