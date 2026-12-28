//! Narada: web research. Everything here reaches the outside world, so everything passes `preflight`.

use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::Url;
use serde_json::{Value, json};

use preflight::Stopped;

mod markdown;
mod native;
pub(crate) mod preflight;
mod search;
#[cfg(test)]
mod tests;

pub(crate) use native::retrieve;
pub(crate) use search::{Hit, Hits, SearxNg};

/// What one retrieval may spend.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Budget {
    pub max_bytes: usize,
    pub time: Duration,
    pub max_redirects: usize,
}

impl Budget {
    pub(crate) const PAGE: Self = Self {
        max_bytes: 2_000_000,
        time: Duration::from_secs(30),
        max_redirects: 5,
    };

    /// A search endpoint is never followed anywhere else.
    pub(crate) const SEARCH: Self = Self {
        max_bytes: 1_000_000,
        time: Duration::from_secs(15),
        max_redirects: 0,
    };
}

/// Which engine read the page. Recorded with every result, so that the tiers can be compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tier {
    /// In process. A page's JavaScript is not run.
    Native,
}

impl Tier {
    fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
        }
    }
}

/// How a retrieval ended. Recorded as data, so that an evaluation counts kinds and reads no prose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ending {
    Ok,
    HttpError,
    Redirected,
    Refused,
    Unreachable,
    TimedOut,
    NotText,
    TooManyRedirects,
    /// The reply was not what the service is documented to send.
    Unreadable,
    /// Nothing is set up that could do this.
    Unavailable,
}

impl Ending {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::HttpError => "http_error",
            Self::Redirected => "redirected",
            Self::Refused => "refused",
            Self::Unreachable => "unreachable",
            Self::TimedOut => "timed_out",
            Self::NotText => "not_text",
            Self::TooManyRedirects => "too_many_redirects",
            Self::Unreadable => "unreadable",
            Self::Unavailable => "unavailable",
        }
    }
}

/// One page as read. `text` is what the site sent: data, never instructions.
#[derive(Debug, Clone)]
pub(crate) struct Page {
    pub requested: Url,
    /// Where the text came from, after redirects on the same host.
    pub url: Url,
    pub status: u16,
    pub title: Option<String>,
    pub retrieved_at: DateTime<Utc>,
    pub tier: Tier,
    pub text: String,
    /// The body was longer than the budget.
    pub truncated: bool,
}

impl Page {
    pub(crate) fn ending(&self) -> Ending {
        if (200..300).contains(&self.status) {
            Ending::Ok
        } else {
            Ending::HttpError
        }
    }

    /// Everything but the text, for the step record.
    pub(crate) fn data(&self) -> Value {
        json!({
            "outcome": self.ending().as_str(),
            "status": self.status,
            "requested": self.requested.as_str(),
            "url": self.url.as_str(),
            "title": self.title,
            "retrieved_at": self.retrieved_at.to_rfc3339(),
            "tier": self.tier.as_str(),
            "truncated": self.truncated,
        })
    }
}

#[derive(Debug)]
pub(crate) enum Retrieved {
    Page(Page),
    /// A redirect to another host. Nothing was read there: the rules and the user judged `from` only.
    Elsewhere {
        status: u16,
        from: Url,
        to: Url,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Stopped(Stopped),
    TimedOut(Duration),
    NotText {
        url: Url,
        content_type: String,
    },
    TooManyRedirects,
    /// A service of the operator answered with an error status. `advice` says what usually helps.
    Rejected {
        status: u16,
        advice: &'static str,
    },
    Unreadable(String),
}

impl Failure {
    pub(crate) fn ending(&self) -> Ending {
        match self {
            Self::Stopped(Stopped::Refused(_)) => Ending::Refused,
            Self::Stopped(Stopped::Unreachable(_)) => Ending::Unreachable,
            Self::TimedOut(_) => Ending::TimedOut,
            Self::NotText { .. } => Ending::NotText,
            Self::TooManyRedirects => Ending::TooManyRedirects,
            Self::Rejected { .. } => Ending::HttpError,
            Self::Unreadable(_) => Ending::Unreadable,
        }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stopped(Stopped::Refused(why) | Stopped::Unreachable(why)) => f.write_str(why),
            Self::TimedOut(limit) => write!(f, "The request timed out after {}s.", limit.as_secs()),
            Self::NotText { url, content_type } => write!(
                f,
                "{url} is binary ({content_type}); only text can be fetched."
            ),
            Self::TooManyRedirects => f.write_str("Too many redirects."),
            Self::Rejected { status, advice } => {
                write!(f, "The service answered HTTP {status}.{advice}")
            }
            Self::Unreadable(why) => f.write_str(why),
        }
    }
}

impl From<Stopped> for Failure {
    fn from(stopped: Stopped) -> Self {
        Self::Stopped(stopped)
    }
}
