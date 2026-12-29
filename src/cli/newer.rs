//! Tells the user when a newer Varuna can be installed. It never installs one, and it asks the registry at
//! most once a day, with nothing in the request but the name of the package. After opencode,
//! `packages/cli/src/services/updater.ts` and `updater-action.ts`.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::{self, Config};

const NEWEST: &str = "https://registry.npmjs.org/varuna-harness/latest";
/// In the user's own data folder.
const FILE: &str = "newest-version.json";
const DAY: u64 = 24 * 60 * 60;
const LIMIT: Duration = Duration::from_secs(10);
const MAX_BYTES: usize = 1 << 20;

/// What was seen last, and when somebody looked, in seconds since 1970.
#[derive(Default, Serialize, Deserialize)]
struct Seen {
    looked: u64,
    newest: Option<String>,
}

/// Only numbers, so that nothing else from the registry gets onto the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Version([u64; 3]);

impl Version {
    /// `None` for a version that is not finished, such as `1.0.0-beta.2`.
    fn finished(text: &str) -> Option<Self> {
        let mut parts = text.trim().split('.').map(|part| part.parse().ok());
        let version = Self([parts.next()??, parts.next()??, parts.next()??]);
        parts.next().is_none().then_some(version)
    }
}

/// A line for the user, if there is something to tell.
pub(super) async fn notice(config: &Config) -> Option<String> {
    if !config.update_check || std::env::var_os("CI").is_some() {
        return None;
    }
    // One that was built here has its own way to a newer one.
    let command = command(&std::env::current_exe().ok()?)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    let newest = newest(NEWEST, &config::user_data_dir(), now).await?;
    line(env!("CARGO_PKG_VERSION"), newest, command)
}

/// What installs a newer one, by where this program lies. `None` when no package manager put it there.
fn command(program: &Path) -> Option<&'static str> {
    let has = |name: &str| program.iter().any(|part| part == name);
    if !has("node_modules") {
        return None;
    }
    Some(if has(".bun") {
        "bun add -g varuna-harness@latest"
    } else if has(".pnpm") {
        "pnpm add -g varuna-harness@latest"
    } else {
        "npm install -g varuna-harness@latest"
    })
}

fn line(mine: &str, newest: Version, command: &str) -> Option<String> {
    let (core, unfinished) = match mine.split_once('-') {
        Some((core, _)) => (core, true),
        None => (mine, false),
    };
    let core = Version::finished(core)?;
    let is_newer = newest > core || (unfinished && newest == core);
    let [major, minor, patch] = newest.0;
    is_newer.then(|| {
        format!("  Varuna {major}.{minor}.{patch} is out, and this is {mine}. To update: {command}")
    })
}

/// The newest version, from the registry when nobody has looked for a day.
async fn newest(address: &str, folder: &Path, now: u64) -> Option<Version> {
    let file = folder.join(FILE);
    let seen = std::fs::read(&file).ok();
    let seen: Seen = seen
        .and_then(|seen| serde_json::from_slice(&seen).ok())
        .unwrap_or_default();
    if now.abs_diff(seen.looked) < DAY {
        return Version::finished(&seen.newest?);
    }
    // Before the look, so that one that fails counts too. If it cannot be noted, there is none.
    let mut next = Seen {
        looked: now,
        ..seen
    };
    note(&file, &next)?;
    if let Some(found) = look(address).await {
        next.newest = Some(found);
        note(&file, &next)?;
    }
    Version::finished(&next.newest?)
}

fn note(file: &Path, seen: &Seen) -> Option<()> {
    std::fs::create_dir_all(file.parent()?).ok()?;
    std::fs::write(file, serde_json::to_vec(seen).ok()?).ok()
}

/// `None` without a network or with an answer that makes no sense. Nobody asked, so nobody is told.
async fn look(address: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Package {
        version: String,
    }
    let client = reqwest::Client::builder()
        .timeout(LIMIT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()?;
    let answer = client.get(address).send().await.ok()?;
    let mut answer = answer.error_for_status().ok()?;
    let mut text = Vec::new();
    while let Some(part) = answer.chunk().await.ok()? {
        text.extend_from_slice(&part);
        if text.len() > MAX_BYTES {
            return None;
        }
    }
    let package: Package = serde_json::from_slice(&text).ok()?;
    Version::finished(&package.version)?;
    Some(package.version)
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    const NOW: u64 = 1_800_000_000;

    async fn registry(answer: ResponseTemplate) -> MockServer {
        let server = MockServer::start().await;
        let get = Mock::given(method("GET")).respond_with(answer);
        get.mount(&server).await;
        server
    }

    fn version(text: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({"version": text}))
    }

    #[tokio::test]
    async fn it_looks_once_a_day_and_says_nothing_about_the_user() {
        let server = registry(version("9.8.7")).await;
        let data = tempfile::tempdir().unwrap();
        let folder = data.path().join("varuna");
        for later in [0, 60, DAY - 1] {
            let found = newest(&server.uri(), &folder, NOW + later).await;
            assert_eq!(found, Some(Version([9, 8, 7])));
        }
        let asked = server.received_requests().await.unwrap();
        assert_eq!(asked.len(), 1);
        let headers: Vec<&str> = asked[0].headers.keys().map(|name| name.as_str()).collect();
        assert!(
            headers.iter().all(|name| ["accept", "host"].contains(name)),
            "{headers:?}"
        );
        newest(&server.uri(), &folder, NOW + DAY).await;
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_look_that_fails_counts_too_and_the_last_answer_stays() {
        let data = tempfile::tempdir().unwrap();
        let good = registry(version("9.8.7")).await;
        newest(&good.uri(), data.path(), NOW).await;
        let bad = registry(ResponseTemplate::new(500)).await;
        for later in [DAY, DAY + 1] {
            let found = newest(&bad.uri(), data.path(), NOW + later).await;
            assert_eq!(found, Some(Version([9, 8, 7])));
        }
        assert_eq!(bad.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn an_answer_that_is_no_version_is_nothing() {
        for text in ["", "9.8", "9.8.7.6", "9.8.7-beta.1", "9.8.\u{1b}[2J"] {
            let data = tempfile::tempdir().unwrap();
            let server = registry(version(text)).await;
            assert_eq!(
                newest(&server.uri(), data.path(), NOW).await,
                None,
                "{text:?}"
            );
        }
    }

    #[tokio::test]
    async fn nobody_looks_when_it_cannot_be_noted() {
        let server = registry(version("9.8.7")).await;
        let data = tempfile::tempdir().unwrap();
        let file = data.path().join("file");
        std::fs::write(&file, "").unwrap();
        assert_eq!(newest(&server.uri(), &file, NOW).await, None);
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[test]
    fn only_a_newer_one_is_told() {
        let told = |mine| line(mine, Version([0, 10, 0]), "npm install").is_some();
        assert!(told("0.9.9") && told("0.10.0-beta.1"));
        assert!(!told("0.10.0") && !told("0.11.0") && !told("0.11.0-beta.1"));
        let text = line("0.9.9", Version([0, 10, 0]), "npm install").unwrap();
        assert!(text.contains("Varuna 0.10.0") && text.ends_with("npm install"));
    }

    #[test]
    fn the_command_is_that_of_who_installed_it() {
        let by = |program: &str| command(Path::new(program));
        assert_eq!(by("/home/me/code/target/debug/varuna"), None);
        assert_eq!(by("/home/me/.cargo/bin/varuna"), None);
        let npm = by("/usr/lib/node_modules/varuna-harness/node_modules/varuna-linux-x64/varuna");
        assert!(npm.unwrap().starts_with("npm "));
        let bun = by("/home/me/.bun/install/global/node_modules/varuna-linux-x64/varuna");
        assert!(bun.unwrap().starts_with("bun "));
        let pnpm = by(
            "/me/pnpm/global/5/.pnpm/varuna-linux-x64@1.0.0/node_modules/varuna-linux-x64/varuna",
        );
        assert!(pnpm.unwrap().starts_with("pnpm "));
    }
}
