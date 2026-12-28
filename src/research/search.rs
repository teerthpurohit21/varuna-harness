//! Discovery: ranked addresses for a query, from a SearXNG instance the operator runs.

use chrono::{DateTime, Utc};
use reqwest::Url;
use serde::Deserialize;

use super::markdown::one_line;
use super::native::body_within;
use super::preflight::{self, Preflight, Stopped};
use super::{Budget, Failure};

/// One result. Title and snippet are what a site and a search engine wrote: data, never instructions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hit {
    pub rank: usize,
    pub title: String,
    pub url: Url,
    pub snippet: String,
}

#[derive(Debug, Clone)]
pub(crate) struct Hits {
    pub list: Vec<Hit>,
    /// Results left out because their address was not plain http(s).
    pub dropped: usize,
    pub retrieved_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub(crate) struct SearxNg {
    /// Ends in a slash, so that `search` is joined below it.
    endpoint: Url,
}

/// What SearXNG sends for `format=json`. Its other fields are not needed.
#[derive(Deserialize)]
struct Reply {
    results: Vec<Found>,
}

#[derive(Deserialize)]
struct Found {
    url: Option<String>,
    title: Option<String>,
    content: Option<String>,
}

const JSON_IS_OFF: &str = " SearXNG answers 403 while its JSON output is off: add `json` to \
     `search.formats` in its settings.yml and restart it.";

impl SearxNg {
    /// `address` is `research.searxng` from the config.
    pub(crate) fn at(address: &str) -> std::result::Result<Self, String> {
        let mut endpoint = preflight::parse(address).map_err(|refusal| refusal.to_string())?;
        if !endpoint.path().ends_with('/') {
            endpoint.set_path(&format!("{}/", endpoint.path()));
        }
        endpoint.set_query(None);
        endpoint.set_fragment(None);
        Ok(Self { endpoint })
    }

    pub(crate) fn endpoint(&self) -> &Url {
        &self.endpoint
    }

    pub(crate) async fn search(
        &self,
        query: &str,
        max_results: usize,
        budget: &Budget,
    ) -> Result<Hits, Failure> {
        let asking = self.ask(query, budget.max_bytes);
        let reply = tokio::time::timeout(budget.time, asking)
            .await
            .unwrap_or(Err(Failure::TimedOut(budget.time)))?;
        Ok(ranked(reply, max_results))
    }

    async fn ask(&self, query: &str, max_bytes: usize) -> Result<Reply, Failure> {
        let mut url = self
            .endpoint
            .join("search")
            .map_err(|e| Stopped::Refused(format!("`research.searxng` cannot be searched: {e}")))?;
        url.query_pairs_mut()
            .append_pair("q", query)
            .append_pair("format", "json");

        let response = Preflight::operator_endpoint().get(&url).await?;
        let status = response.status();
        if status.is_redirection() {
            // Only the address the operator named may be local. Following it would widen that.
            return Err(Stopped::Refused(
                "The search endpoint redirects elsewhere, and a search is not followed to another \
                 address. Set `research.searxng` to the address that answers."
                    .into(),
            )
            .into());
        }
        if !status.is_success() {
            let advice = if status.as_u16() == 403 {
                JSON_IS_OFF
            } else {
                ""
            };
            return Err(Failure::Rejected {
                status: status.as_u16(),
                advice,
            });
        }
        let (body, truncated) = body_within(response, max_bytes).await?;
        if truncated {
            return Err(Failure::Unreadable(format!(
                "SearXNG sent more than {max_bytes} bytes, so its results were not read. Ask for \
                 fewer results."
            )));
        }
        serde_json::from_slice(&body).map_err(|e| {
            Failure::Unreadable(format!(
                "SearXNG did not answer with its JSON results ({e}). Check that \
                 `research.searxng` is the address of a SearXNG instance."
            ))
        })
    }
}

fn ranked(reply: Reply, max_results: usize) -> Hits {
    let mut list = Vec::new();
    let mut dropped = 0;
    for found in reply.results {
        if list.len() == max_results {
            break;
        }
        let address = found.url.as_deref().map(preflight::parse);
        let Some(Ok(url)) = address else {
            dropped += 1;
            continue;
        };
        list.push(Hit {
            rank: list.len() + 1,
            title: one_line(found.title.as_deref().unwrap_or_default()),
            url,
            snippet: one_line(found.content.as_deref().unwrap_or_default()),
        });
    }
    Hits {
        list,
        dropped,
        retrieved_at: Utc::now(),
    }
}
