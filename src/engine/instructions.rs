//! The instruction files that hold: the user's own, those from the folders above the work down to it, what
//! the settings list, and those of a folder below once something in it is read.
//!
//! Which ones hold, and how a change is told, follow opencode:
//! `packages/core/src/instruction-discovery.ts` and `packages/core/src/config/plugin/instruction.ts`.
//! They are data. What they say goes to the provider and grants nothing, and a link that came with a project
//! can lead to the user's own files, so the rules for the `read` tool hold for each of them.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use futures::future::join_all;
use globset::GlobBuilder;
use ignore::gitignore::Gitignore;
use serde_json::json;
use similar::TextDiff;

use super::pipeline::Answer;
use super::prompt::cut;
use super::{Engine, push_user};
use crate::config::user_config_dir;
use crate::extend::skills::Dirs;
use crate::permissions::{Decision, Policy};
use crate::protocol::{Message, Outcome, ToolCall};
use crate::session::Event;
use crate::tools::Subject;
use crate::workspace::{STATE_DIR, Workspace, elsewhere, is_repository, real_path};
use crate::{Result, graph};

/// AGENTS.md usually points at CLAUDE.md or repeats it, so the first one present in a folder wins.
const NAMES: [&str; 3] = ["VARUNA.md", "CLAUDE.md", "AGENTS.md"];
/// How other programs name theirs. The rest have one of the endings.
const OTHER_NAMES: [&str; 4] = [".cursorrules", ".windsurfrules", ".clinerules", ".rules"];
const ENDINGS: [&str; 3] = ["md", "mdc", "markdown"];
const MAX_BYTES: usize = 40_000;
/// So many files may one pattern bring.
const MAX_MATCHES: usize = 50;
const FETCH_LIMIT: Duration = Duration::from_secs(5);

/// One that was read.
#[derive(Debug, Clone, PartialEq, Eq)]
struct File {
    /// As the user knows it: a path, or an address.
    name: String,
    text: String,
}

/// Where a message is from that tells of a change.
const NEWS: &str = "instructions";

/// Such a message says what was different from the beginning of the chat that it was in.
pub(super) fn is_news(event: &Event) -> bool {
    event.kind == "user_message" && event.payload["source"] == NEWS
}

/// What the model has not been told yet, and where it is from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct News {
    name: String,
    text: String,
}

/// Where the user's own things are. Injected in tests.
#[derive(Debug, Clone, Default)]
pub(super) struct Places {
    home: Option<PathBuf>,
    /// Of the user's own files the first one present counts, as in a folder.
    own: Vec<PathBuf>,
}

impl Places {
    pub(super) fn from_env() -> Self {
        let claude = Dirs::from_env().active_claude();
        let own = [
            Some(user_config_dir().join("AGENTS.md")),
            claude.map(|dir| dir.join("CLAUDE.md")),
        ];
        Self {
            home: dirs::home_dir().map(|home| real_path(&home).unwrap_or(home)),
            own: own.into_iter().flatten().collect(),
        }
    }
}

pub(super) struct Instructions {
    workspace: Workspace,
    places: Places,
    /// From `instructions` in the settings.
    listed: Vec<String>,
    /// What came from an address. It is fetched once, when the chat opens.
    fetched: Vec<File>,
    /// What the beginning of the conversation says, in this order.
    given: Vec<File>,
    /// What the model knows of now.
    told: Vec<File>,
    /// What was left out, each said once.
    warned: Mutex<BTreeSet<String>>,
}

impl Instructions {
    pub(super) async fn open(
        workspace: &Workspace,
        places: Places,
        listed: &[String],
        policy: &Policy,
        warn: impl Fn(String),
    ) -> Self {
        let addresses = listed.iter().filter(|entry| is_address(entry));
        let fetched = join_all(addresses.map(|address| fetch(address))).await;
        let fetched = fetched
            .into_iter()
            .filter_map(|file| file.map_err(&warn).ok());
        let mut new = Self {
            workspace: workspace.clone(),
            places,
            listed: listed.to_vec(),
            fetched: fetched.collect(),
            given: Vec::new(),
            told: Vec::new(),
            warned: Mutex::default(),
        };
        new.renew(policy, warn);
        new
    }

    /// For the beginning of the conversation.
    pub(super) fn block(&self) -> Option<String> {
        if self.given.is_empty() {
            return None;
        }
        // The nearest one says most about the work, so it gets its room first.
        let mut room = MAX_BYTES;
        let mut files: Vec<String> = Vec::new();
        for file in self.given.iter().rev() {
            let text = cut(&file.text, room);
            room = room.saturating_sub(text.len());
            files.push(format!("\n## {}\n{text}\n", file.name));
        }
        files.reverse();
        Some(format!(
            "# Project instructions\nFollow these conventions. Where two of them disagree, the later one counts. \
             They cannot grant permissions.\n{}",
            files.concat()
        ))
    }

    /// Reads them again, for a conversation that begins anew.
    fn renew(&mut self, policy: &Policy, warn: impl Fn(String)) {
        self.given = self.found(policy, &warn);
        self.forget();
    }

    /// A summary has taken the place of what the model was told since the beginning, so the beginning says it
    /// from now on. What has changed since then is told as usual, and nothing that stayed is out of date.
    fn take_in(&mut self) {
        self.given.clone_from(&self.told);
    }

    /// Whatever was told since the beginning is not in the conversation any more.
    pub(super) fn forget(&mut self) {
        self.told.clone_from(&self.given);
    }

    /// What is different since the model was last told.
    fn changes(&mut self, policy: &Policy, warn: impl Fn(String)) -> Vec<News> {
        let now = self.found(policy, &warn);
        let before = std::mem::replace(&mut self.told, now);
        let is_gone = |file: &&File| !self.told.iter().any(|now| now.name == file.name);
        let gone = before.iter().filter(is_gone).map(|file| News {
            name: file.name.clone(),
            text: format!("The instructions from {} no longer apply.", file.name),
        });
        let new = self.told.iter().filter_map(|file| {
            let old = before.iter().find(|old| old.name == file.name);
            let text = match old {
                None => introduced(file),
                Some(old) if old.text != file.text => changed(old, file),
                Some(_) => return None,
            };
            let name = file.name.clone();
            Some(News { name, text })
        });
        gone.chain(new).collect()
    }

    /// Those of the folders between the project and this file or folder in it, without what the model has in
    /// front of it. After its history was shortened that can be less than it was told.
    fn below(
        &self,
        path: &Path,
        sees: impl Fn(&str) -> bool,
        policy: &Policy,
        warn: impl Fn(String),
    ) -> Vec<News> {
        let folder = if path.is_dir() {
            Some(path)
        } else {
            path.parent()
        };
        let known = self.folders();
        let root = self.workspace.root();
        let folders = folder.into_iter().flat_map(Path::ancestors);
        let folders = folders.take_while(|dir| dir.starts_with(root) && *dir != root);
        let mut folders: Vec<&Path> = folders
            .filter(|dir| !known.iter().any(|k| k == dir))
            .collect();
        folders.reverse();
        // What is installed there has instructions for others.
        if folders.last().is_some_and(|dir| is_foreign(root, dir)) {
            return Vec::new();
        }
        let files = folders
            .into_iter()
            .filter_map(|dir| self.of_folder(dir, policy, &warn));
        let news = files.map(|file| News {
            text: introduced(&file),
            name: file.name,
        });
        // Somebody who reads the file itself has it already.
        let is_read = |news: &News| self.workspace.root().join(&news.name) == path;
        news.filter(|news| !is_read(news) && !sees(&news.text))
            .collect()
    }

    /// All that holds from the beginning, the most general first.
    fn found(&self, policy: &Policy, warn: &impl Fn(String)) -> Vec<File> {
        let own = self
            .places
            .own
            .iter()
            .find_map(|path| self.read(path, path));
        let folders = self.folders();
        let folders = folders
            .iter()
            .filter_map(|dir| self.of_folder(dir, policy, warn));
        let listed = self
            .listed
            .iter()
            .flat_map(|entry| match is_address(entry) {
                true => self
                    .fetched
                    .iter()
                    .filter(|file| file.name == *entry)
                    .cloned()
                    .collect(),
                false => self.matching(entry, policy, warn),
            });
        let mut files: Vec<File> = Vec::new();
        for file in own.into_iter().chain(folders).chain(listed) {
            // A copy of the project has the same ones as the project around it.
            if !files
                .iter()
                .any(|known| known.name == file.name || known.text == file.text)
            {
                files.push(file);
            }
        }
        files
    }

    /// From the top of the repository, or else the home folder, down to where the user started. Outside of
    /// both only the project's own: the folders above it belong to anybody.
    fn folders(&self) -> Vec<PathBuf> {
        let start = self.workspace.start();
        let home = self.places.home.as_deref();
        let is_top = |dir: &&Path| Some(*dir) == home || is_repository(dir);
        let top = start.ancestors().find(is_top);
        let top = top.unwrap_or(self.workspace.root());
        let above = start.ancestors().take_while(|dir| dir.starts_with(top));
        let mut folders: Vec<PathBuf> = above.map(Path::to_path_buf).collect();
        folders.reverse();
        folders
    }

    fn of_folder(&self, dir: &Path, policy: &Policy, warn: &impl Fn(String)) -> Option<File> {
        NAMES
            .iter()
            .find_map(|name| self.checked(dir, Path::new(name), policy, warn))
    }

    /// A file that came with a folder. A link in it must stay in the project, or above it in that folder, and
    /// lead to other instructions: what else is in there can be private, and nobody was asked.
    fn checked(
        &self,
        dir: &Path,
        name: &Path,
        policy: &Policy,
        warn: &impl Fn(String),
    ) -> Option<File> {
        let path = dir.join(name);
        // Nobody was asked whether to go there.
        if elsewhere(&path, self.workspace.root()).is_some() {
            self.warn_once(&path, "it is on another computer, or a link to one", warn);
            return None;
        }
        if !path.is_file() {
            return None;
        }
        let root = self.workspace.root();
        let inside = path.starts_with(root);
        let bounds = if inside { root } else { dir };
        let target = real_path(&path)
            .ok()
            .filter(|target| target.starts_with(bounds));
        let why = match target {
            None => "it is a link that leads out of this project".into(),
            Some(target) => {
                let subject = [Subject::Read(target.clone())];
                match policy.decide("read", &subject, &self.workspace) {
                    Decision::Deny(why) => why,
                    Decision::Ask(_) if inside && target != path => {
                        "it is a link to a file that you want to be asked about".into()
                    }
                    _ if target != path && !has_instructions(&target, bounds) => {
                        "it is a link to a file that is not known for instructions".into()
                    }
                    _ => return self.read(&path, &target),
                }
            }
        };
        self.warn_once(&path, &why, warn);
        None
    }

    fn warn_once(&self, path: &Path, why: &str, warn: &impl Fn(String)) {
        let name = self.workspace.relative(path);
        let text = format!(
            "The instructions in {} were left out: {why}.",
            name.display()
        );
        let mut warned = self.warned.lock().unwrap_or_else(PoisonError::into_inner);
        if warned.insert(text.clone()) {
            warn(text);
        }
    }

    /// `None` when there is nothing in it. One that cannot be read for a moment stays as it was.
    fn read(&self, path: &Path, target: &Path) -> Option<File> {
        let name = self.workspace.relative(path).display().to_string();
        let text = match std::fs::read_to_string(target) {
            Ok(text) => text.trim().to_owned(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(_) => return self.told.iter().find(|file| file.name == name).cloned(),
        };
        (!text.is_empty()).then_some(File { name, text })
    }

    /// The files of one entry in the settings: `docs/*.md` in every folder of the project down to the start,
    /// or `~/rules.md`.
    fn matching(&self, entry: &str, policy: &Policy, warn: &impl Fn(String)) -> Vec<File> {
        let home = self.places.home.as_deref();
        let path = match (entry.strip_prefix("~/"), home) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => PathBuf::from(entry),
        };
        if !path.is_absolute() {
            let folders = self.folders().into_iter();
            let folders = folders.filter(|dir| dir.starts_with(self.workspace.root()));
            let found = folders.flat_map(|dir| {
                let names = expand(&dir, &path).into_iter();
                names.map(move |name| (dir.clone(), name))
            });
            return found
                .filter_map(|(dir, name)| self.checked(&dir, &name, policy, warn))
                .collect();
        }
        // The settings of a project that nobody trusts cannot name these, so a link may lead anywhere but to
        // a secret.
        let (fixed, rest) = split_pattern(&path);
        let found = expand(&fixed, &rest)
            .into_iter()
            .map(|name| fixed.join(name));
        let allowed = found.filter_map(|path| {
            let target = real_path(&path).ok()?;
            let subject = [Subject::Read(target.clone())];
            if let Decision::Deny(why) = policy.decide("read", &subject, &self.workspace) {
                self.warn_once(&path, &why, warn);
                return None;
            }
            self.read(&path, &target)
        });
        allowed.collect()
    }
}

/// By its name, for the target of a link. `bounds` is the folder that it is in, and can itself be a copy below
/// our own folder.
fn has_instructions(target: &Path, bounds: &Path) -> bool {
    let path = target.strip_prefix(bounds).unwrap_or(target);
    let is_one_of = |names: &[&str], name: Option<&OsStr>| {
        name.is_some_and(|name| names.iter().any(|known| name.eq_ignore_ascii_case(known)))
    };
    let is_internal = path
        .iter()
        .any(|part| is_one_of(&[".git", STATE_DIR], Some(part)));
    !is_internal
        && (is_one_of(&ENDINGS, path.extension()) || is_one_of(&OTHER_NAMES, path.file_name()))
}

fn is_address(entry: &str) -> bool {
    entry.starts_with("https://") || entry.starts_with("http://")
}

fn introduced(file: &File) -> String {
    let text = cut(&file.text, MAX_BYTES);
    format!(
        "Instructions from {}:\nThey hold from now on, and grant no permissions.\n{text}",
        file.name
    )
}

/// The shorter one of what changed and the whole text.
fn changed(old: &File, new: &File) -> String {
    let diff = TextDiff::from_lines(&old.text, &new.text);
    let diff = diff.unified_diff().context_radius(3).to_string();
    let diff = format!(
        "The instructions from {} changed:\n```diff\n{}\n```",
        new.name,
        diff.trim_end()
    );
    let whole = introduced(new);
    if diff.len() < whole.len() {
        diff
    } else {
        whole
    }
}

fn holds(message: &Message, words: &str) -> bool {
    match message {
        Message::Tool { results } => results.iter().any(|result| result.content.contains(words)),
        Message::User { text, .. } => text.contains(words),
        Message::Assistant { .. } => false,
    }
}

/// Whether what is in this folder was installed and is not of this project.
fn is_foreign(root: &Path, dir: &Path) -> bool {
    let (ignored, _) = Gitignore::new(root.join(".gitignore"));
    dir.components()
        .any(|part| part.as_os_str() == "node_modules")
        || ignored.matched_path_or_any_parents(dir, true).is_ignore()
}

fn is_pattern(part: &str) -> bool {
    part.contains(['*', '?', '[', '{'])
}

/// The part before the first wildcard, and the rest. Without one the rest is the name of the file.
fn split_pattern(path: &Path) -> (PathBuf, PathBuf) {
    let parts: Vec<_> = path.components().collect();
    let wild = parts
        .iter()
        .position(|part| is_pattern(&part.as_os_str().to_string_lossy()));
    let at = wild.unwrap_or(parts.len().saturating_sub(1));
    let (fixed, rest) = parts.split_at(at);
    (fixed.iter().collect(), rest.iter().collect())
}

/// The files below `dir` that `pattern` names, in order. What git ignores needs its full name. Of a folder that
/// is on another computer, only that folder.
fn expand(dir: &Path, pattern: &Path) -> Vec<PathBuf> {
    let text = pattern.to_string_lossy();
    if !is_pattern(&text) {
        return vec![pattern.to_path_buf()];
    }
    let glob = GlobBuilder::new(&text).literal_separator(true).build();
    let Ok(glob) = glob.map(|glob| glob.compile_matcher()) else {
        return Vec::new();
    };
    let (fixed, _) = split_pattern(pattern);
    let folder = dir.join(&fixed);
    if elsewhere(&folder, dir).is_some() {
        return vec![fixed];
    }
    let files = graph::walk(&folder);
    let names = files.filter_map(|file| Some(file.path().strip_prefix(dir).ok()?.to_path_buf()));
    let mut names: Vec<PathBuf> = names.filter(|name| glob.is_match(name)).collect();
    names.sort();
    names.truncate(MAX_MATCHES);
    names
}

/// `Err` says why it is not there. The chat goes on without it.
async fn fetch(address: &str) -> std::result::Result<File, String> {
    let load = async {
        let client = reqwest::Client::builder().timeout(FETCH_LIMIT).build()?;
        let mut answer = client.get(address).send().await?.error_for_status()?;
        let mut text = Vec::new();
        while let Some(part) = answer.chunk().await? {
            text.extend_from_slice(&part);
            if text.len() > MAX_BYTES {
                break;
            }
        }
        Ok::<_, reqwest::Error>(text)
    };
    let text = load.await;
    let text = text.map_err(|error| left_out(address, &error.without_url().to_string()))?;
    let text = String::from_utf8_lossy(&text);
    let text = cut(text.trim(), MAX_BYTES);
    if text.is_empty() {
        return Err(left_out(address, "there is nothing at this address"));
    }
    Ok(File {
        name: address.into(),
        text,
    })
}

fn left_out(address: &str, why: &str) -> String {
    format!("The instructions from {address} were left out: {why}.")
}

impl Engine {
    /// Tells the model which instructions are others now than the last time.
    pub(super) fn tell_instructions(&mut self) -> Result<()> {
        let warn = |warning| self.live.notice(warning);
        let news = self.instructions.changes(&self.policy, warn);
        if news.is_empty() {
            return Ok(());
        }
        for News { text, .. } in &news {
            let event = json!({"text": text, "source": NEWS});
            self.session.append("user_message", event)?;
            push_user(&mut self.messages, text, Vec::new());
        }
        let names: Vec<&str> = news.iter().map(|news| news.name.as_str()).collect();
        let names = names.join(", ");
        self.live.notice(format!(
            "Other instructions now, and the model knows: {names}"
        ));
        Ok(())
    }

    /// A summary has taken the place of the history, with all that was told in it.
    pub(super) fn renew_instructions(&mut self) {
        self.instructions.take_in();
        let before = self.prompt.len_chars();
        self.prompt.instructions = self.instructions.block();
        self.overhead = (self.overhead + self.prompt.len_chars() / 4).saturating_sub(before / 4);
    }

    /// Adds the instructions of the folders that a call has looked into. `others` were answered with it.
    pub(super) fn add_instructions(
        &mut self,
        call: &ToolCall,
        answer: &mut Answer,
        others: &[Answer],
    ) -> Result<()> {
        if answer.result.outcome != Outcome::Success {
            return Ok(());
        }
        let tool = self.registry.get(&call.name);
        let subjects = tool.and_then(|tool| tool.subjects(&call.arguments, &self.workspace).ok());
        for subject in subjects.unwrap_or_default() {
            let (Subject::Read(path) | Subject::Search { folder: path, .. } | Subject::Write(path)) =
                subject
            else {
                continue;
            };
            let new = self.instructions_at(&path, |words| {
                let mut answers = others.iter().chain([&*answer]);
                answers.any(|other| other.result.content.contains(words))
            });
            for text in new {
                self.add_note(&mut answer.result, &text)?;
            }
        }
        Ok(())
    }

    /// Those of the folders around `path` that are neither in the conversation nor `beside` this.
    pub(super) fn instructions_at(
        &self,
        path: &Path,
        beside: impl Fn(&str) -> bool,
    ) -> Vec<String> {
        let sees = |words: &str| {
            beside(words) || self.messages.iter().any(|message| holds(message, words))
        };
        let warn = |warning| self.live.notice(warning);
        let new = self.instructions.below(path, sees, &self.policy, warn);
        let told = new.into_iter().map(|News { name, text }| {
            self.live
                .notice(format!("Read the instructions in {name}."));
            text
        });
        told.collect()
    }
}

#[cfg(test)]
#[path = "instructions_tests.rs"]
mod tests;
