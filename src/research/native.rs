//! The native tier: one GET per hop, in process. A page's JavaScript is not run.

use futures::StreamExt;
use reqwest::{Response, Url, header};

use super::preflight::{self, Preflight, Stopped};
use super::{Budget, Failure, Page, Retrieved, Tier, markdown};

pub(crate) async fn retrieve(
    gate: Preflight,
    url: Url,
    budget: &Budget,
) -> Result<Retrieved, Failure> {
    tokio::time::timeout(budget.time, follow(gate, url, budget))
        .await
        .unwrap_or(Err(Failure::TimedOut(budget.time)))
}

async fn follow(gate: Preflight, requested: Url, budget: &Budget) -> Result<Retrieved, Failure> {
    let mut url = requested.clone();
    let mut response = gate.get(&url).await?;
    let mut hops = 0;
    while let Some(next) = redirect_target(&response, &url) {
        hops += 1;
        if hops > budget.max_redirects {
            return Err(Failure::TooManyRedirects);
        }
        let next = preflight::parse(next.as_str())
            .map_err(|refusal| Stopped::Refused(refusal.to_string()))?;
        if next.host_str() != url.host_str() {
            return Ok(Retrieved::Elsewhere {
                status: response.status().as_u16(),
                from: url,
                to: next,
            });
        }
        url = next;
        response = gate.get(&url).await?;
    }
    read(requested, url, response, budget)
        .await
        .map(Retrieved::Page)
}

fn redirect_target(response: &Response, from: &Url) -> Option<Url> {
    if !response.status().is_redirection() {
        return None;
    }
    let location = response.headers().get(header::LOCATION)?.to_str().ok()?;
    from.join(location).ok()
}

async fn read(
    requested: Url,
    url: Url,
    response: Response,
    budget: &Budget,
) -> Result<Page, Failure> {
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let (body, truncated) = body_within(response, budget.max_bytes).await?;
    if body.contains(&0) {
        return Err(Failure::NotText { url, content_type });
    }
    let text = String::from_utf8_lossy(&body);
    let (title, text) = if content_type.contains("html") {
        let document = markdown::from_html(&text, &url);
        (document.title, document.text)
    } else {
        (None, text.into_owned())
    };
    Ok(Page {
        requested,
        url,
        status,
        title,
        retrieved_at: chrono::Utc::now(),
        tier: Tier::Native,
        text,
        truncated,
    })
}

pub(super) async fn body_within(
    response: Response,
    max_bytes: usize,
) -> Result<(Vec<u8>, bool), Stopped> {
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk
            .map_err(|e| Stopped::Unreachable(format!("Download failed: {}", e.without_url())))?;
        let room = max_bytes - body.len();
        body.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if chunk.len() > room {
            return Ok((body, true));
        }
    }
    Ok((body, false))
}
