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
    /// Connection reset, server overloaded, 5xx.
    Transport,
    /// This computer has no way to the provider: no network, or its name is not found.
    Offline,
    Timeout,
    /// The provider answered with something we could not decode.
    Malformed,
    /// 4xx we caused: bad model name, invalid request.
    InvalidRequest,
    /// The credential is good, but may not use this model. Another one of this provider may.
    NoAccess,
    /// The credential is good, but its budget is used up. Another one of this provider may have some left.
    Spent,
    /// The credit that is left does not cover so long an answer. It may cover a shorter one.
    TooDear,
    /// Not installed or not running.
    Unavailable,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Invalid configuration: {0}")]
    Config(String),
    /// A file that the user attached cannot go along, so nothing was sent.
    #[error("{0}")]
    Attached(String),
    #[error("Reconnect needed: {0}")]
    Credential(String),
    /// This computer has no place for a key or a sign-in. No account needs to be connected again.
    #[error("{0}")]
    Unsaved(String),
    #[error("{provider}: {message}")]
    Backend {
        provider: String,
        kind: BackendErrorKind,
        message: String,
        retry_after: Option<Duration>,
    },
    #[error("Permission denied: {0}")]
    Permission(String),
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

    /// The same failure with one more sentence. Only a backend's message is ours to add to.
    pub(crate) fn and(self, next: &str) -> Self {
        match self {
            Self::Backend {
                provider,
                kind,
                message,
                retry_after,
            } => Self::Backend {
                message: sentences(&message, next),
                provider,
                kind,
                retry_after,
            },
            other => other,
        }
    }

    pub fn tool(message: impl Into<String>) -> Self {
        Self::Tool(message.into())
    }

    /// Stable process exit code per failure class.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Config(_) | Self::Attached(_) => 2,
            Self::Credential(_) | Self::Unsaved(_) => 3,
            Self::Permission(_) | Self::Trust(_) => 4,
            Self::SessionBusy(_) | Self::SessionCorrupt(_) | Self::Ledger(_) => 5,
            Self::Backend { .. } => 6,
            Self::Cancelled => 130,
            _ => 1,
        }
    }
}

/// `next` after `first`, which may end like a sentence or not.
pub(crate) fn sentences(first: &str, next: &str) -> String {
    let gap = match first.ends_with(['.', '!', '?', '…']) {
        _ if next.is_empty() => "",
        true => " ",
        false => ". ",
    };
    format!("{first}{gap}{next}")
}

/// A time to wait, by its two largest units: `3 h 20 min`.
pub(crate) fn spell(time: Duration) -> String {
    let secs = time.as_secs();
    let days = secs / 86_400;
    let parts = [
        (days, if days == 1 { "day" } else { "days" }),
        (secs / 3_600 % 24, "h"),
        (secs / 60 % 60, "min"),
        (secs % 60, "s"),
    ];
    let first = parts.iter().position(|(count, _)| *count > 0).unwrap_or(3);
    let (count, unit) = parts[first];
    match parts.get(first + 1) {
        Some((more, smaller)) if *more > 0 => format!("{count} {unit} {more} {smaller}"),
        _ => format!("{count} {unit}"),
    }
}
