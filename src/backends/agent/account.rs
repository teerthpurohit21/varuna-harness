//! Claude keeps each sign-in in a folder of its own and starts with `~/.claude` unless it is told another.
//! People with a second account have a second folder, such as `~/.claude-work`.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;
use tokio::process::Command;

use super::ask_with;

const VARIABLE: &str = "CLAUDE_CONFIG_DIR";
const ASK_LIMIT: Duration = Duration::from_secs(3);

/// The folder every `claude` is started with. `None` leaves it to the environment.
static CHOSEN: Mutex<Option<Home>> = Mutex::new(None);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Home {
    /// Not the same as naming `~/.claude`: then Claude keeps its settings file in another place.
    Default,
    At(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Ready,
    /// Claude itself still calls this one signed in, and then refuses to work.
    RanOut,
    SignedOut,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub home: Home,
    pub state: State,
    /// Such as `max`. Empty when Claude does not say.
    pub plan: String,
}

impl Home {
    /// How the user knows it: `work` for `~/.claude-work`.
    pub fn name(&self) -> String {
        let Self::At(dir) = self else {
            return "default".into();
        };
        let name = dir.file_name().unwrap_or(dir.as_os_str());
        let name = name.to_string_lossy();
        let short = name.trim_start_matches('.').trim_start_matches("claude");
        match short.trim_start_matches(['-', '_']) {
            "" => name.into_owned(),
            short => short.to_owned(),
        }
    }

    fn apply(&self, command: &mut Command) {
        match self {
            Self::Default => command.env_remove(VARIABLE),
            Self::At(dir) => command.env(VARIABLE, dir),
        };
    }
}

pub fn choose(home: Option<Home>) {
    *CHOSEN.lock().unwrap_or_else(PoisonError::into_inner) = home;
}

pub fn chosen() -> Option<Home> {
    CHOSEN
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Whether the environment names a folder, which then wins over what was picked last time.
pub fn named_outside() -> Option<PathBuf> {
    let dir = std::env::var_os(VARIABLE).filter(|dir| !dir.is_empty())?;
    Some(dir.into())
}

/// The folder in use now.
pub fn current() -> Home {
    chosen().unwrap_or_else(|| named_outside().map_or(Home::Default, Home::At))
}

pub(super) fn apply(command: &mut Command) {
    if let Some(home) = chosen() {
        home.apply(command);
    }
}

/// Every folder that has a sign-in, and the one in use. Claude is asked; its files are never read.
pub async fn all() -> Vec<Account> {
    let user = dirs::home_dir();
    let mut homes = vec![Home::Default];
    homes.extend(user.iter().flat_map(|user| beside(user)).map(Home::At));
    let now = current();
    if !homes.contains(&now) {
        homes.push(now.clone());
    }
    let asked = homes.into_iter().map(|home| async move {
        let mut command = super::process::program("claude");
        super::process::scrub_env(&mut command);
        home.apply(&mut command);
        let said = ask_with(command, &["auth", "status"], "", ASK_LIMIT).await;
        let (state, plan) = read(&said.unwrap_or_default(), Utc::now());
        Account { home, state, plan }
    });
    let mut found = futures::future::join_all(asked).await;
    found.retain(|account| account.state != State::SignedOut || account.home == now);
    // Those that work first. The order says nothing about which one is meant.
    found.sort_by_key(|account| account.state != State::Ready);
    found
}

fn beside(user: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(user).into_iter().flatten().flatten();
    let mut dirs: Vec<PathBuf> = entries
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(".claude-"))
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();
    dirs
}

/// What `claude auth status` says, with the end of the sign-in taken seriously.
pub(super) fn read(status: &str, now: DateTime<Utc>) -> (State, String) {
    let status: Value = serde_json::from_str(status).unwrap_or_default();
    let plan = status["subscriptionType"].as_str().unwrap_or_default();
    let ends = status["loginExpiresAt"].as_str();
    let ends = ends.and_then(|ends| DateTime::parse_from_rfc3339(ends).ok());
    let state = if status["loggedIn"] != true {
        State::SignedOut
    } else if ends.is_some_and(|ends| ends < now) {
        State::RanOut
    } else {
        State::Ready
    };
    (state, plan.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sign_in_that_ran_out_is_not_one() {
        let now = "2026-12-27T00:00:00Z".parse().unwrap();
        let status = |ends: &str| {
            format!(r#"{{"loggedIn":true,"subscriptionType":"max","loginExpiresAt":{ends}}}"#)
        };
        let state = |text: &str| read(text, now).0;
        assert_eq!(
            state(&status(r#""2026-12-25T22:13:09.349Z""#)),
            State::RanOut
        );
        assert_eq!(state(&status(r#""2027-01-22T11:51:37Z""#)), State::Ready);
        assert_eq!(state(&status("null")), State::Ready);
        assert_eq!(state(r#"{"loggedIn":false}"#), State::SignedOut);
        assert_eq!(state("no JSON"), State::SignedOut);
        assert_eq!(read(&status("null"), now).1, "max");
    }

    #[test]
    fn an_account_is_named_after_its_folder() {
        let name = |dir: &str| Home::At(dir.into()).name();
        assert_eq!(name("/home/me/.claude-work"), "work");
        assert_eq!(name("/srv/claude"), "claude");
        assert_eq!(name("/srv/agent"), "agent");
        assert_eq!(Home::Default.name(), "default");
    }

    #[test]
    fn only_claude_folders_are_looked_at() {
        let user = tempfile::tempdir().unwrap();
        for dir in [".claude", ".claude-work", ".claude-home", ".codex"] {
            std::fs::create_dir(user.path().join(dir)).unwrap();
        }
        std::fs::write(user.path().join(".claude-notes"), "").unwrap();
        let found = beside(user.path());
        let names: Vec<String> = found.into_iter().map(|dir| Home::At(dir).name()).collect();
        assert_eq!(names, ["home", "work"]);
    }
}
