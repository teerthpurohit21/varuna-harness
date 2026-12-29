//! The files and folders that a message names with `@`. What they say goes to a model with the message, of
//! `@src/main.rs#20-45` only those lines, so that it does not have to ask for them first. An agent gets the
//! names alone, because it reads by its own rules.
//! The names are read as in opencode, `packages/cli-rs/crates/ui/src/prompt_input/parse.rs`, and told as in
//! its `packages/core/src/session/runner/to-llm-message.ts`.

use std::fmt;

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::mention::{is_agent, quoted};
use super::{Engine, Starts};
use crate::config::Config;
use crate::extend::hooks::HookVerdict;
use crate::media;
use crate::permissions::Decision;
use crate::protocol::{Attachment, ToolCall};
use crate::tools::MAX_OUTPUT_BYTES;
use crate::vcs::forge::untrusted;
use crate::workspace::Workspace;
use crate::{Error, Result};

/// For all files of one message together.
const MAX_BYTES: usize = 2 * MAX_OUTPUT_BYTES;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Named {
    path: String,
    lines: Option<Lines>,
}

/// From the first to the last one, or to the end of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Lines {
    first: u64,
    last: Option<u64>,
}

impl fmt::Display for Named {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.path)?;
        match self.lines {
            None => Ok(()),
            Some(Lines { first, last: None }) => write!(f, ", from line {first} on"),
            Some(Lines { first, last }) if last == Some(first) => write!(f, ", line {first}"),
            Some(Lines { first, last }) => write!(f, ", lines {first}-{}", last.unwrap_or(first)),
        }
    }
}

impl Named {
    fn arguments(&self) -> Value {
        let mut arguments = json!({"path": self.path});
        if let Some(Lines { first, last }) = self.lines {
            arguments["offset"] = first.into();
            if let Some(last) = last {
                arguments["limit"] = (last - first + 1).into();
            }
        }
        arguments
    }
}

/// What a message brings along.
#[derive(Default)]
pub(super) struct Brought {
    /// What its files say, to put after it.
    pub text: String,
    /// Its pictures and PDFs, with a line about each.
    pub media: Vec<(String, Attachment)>,
}

impl Engine {
    /// The same for the beginning of a turn, if a model is who reads it.
    pub(super) async fn contents_for(&self, message: &str, cancel: &CancellationToken) -> Brought {
        match self.starts(message).await {
            Starts::Nobody => self.contents(message, cancel).await,
            Starts::One(_) | Starts::Several => Brought::default(),
        }
    }

    /// The user hears what goes along with this message, and why something does not.
    pub(super) async fn contents(&self, message: &str, cancel: &CancellationToken) -> Brought {
        let mut brought = Brought::default();
        let mut taken = Vec::new();
        for file in files(message, &self.workspace, &self.config) {
            match self.look_at(&file, &mut brought, cancel).await {
                Ok(true) => taken.push(file.to_string()),
                Ok(false) => {}
                Err(why) => self.live.notice(format!("{file} was not attached: {why}")),
            }
        }
        if !taken.is_empty() {
            self.live.notice(format!("Attached: {}", taken.join("; ")));
        }
        brought
    }

    /// Whether more than the name goes along. If not, the model asks for the file when it needs it.
    async fn look_at(
        &self,
        file: &Named,
        brought: &mut Brought,
        cancel: &CancellationToken,
    ) -> Result<bool> {
        let path = self.workspace.resolve(&file.path)?;
        let name = if path.is_dir() { "ls" } else { "read" };
        let Some(tool) = self.registry.get(name) else {
            return Ok(false);
        };
        let call = ToolCall {
            id: "attached".into(),
            name: name.into(),
            arguments: file.arguments(),
        };
        let subjects = tool.subjects(&call.arguments, &self.workspace)?;
        if let HookVerdict::Deny(why) = self.hooks.pre_tool(self.session.id(), &call).await {
            return Err(Error::Permission(format!(
                "a project hook refused it: {why}"
            )));
        }
        match self.policy.decide(name, &subjects, &self.workspace) {
            Decision::Allow => {}
            Decision::Ask(_) => return Ok(false),
            Decision::Deny(why) => return Err(Error::Permission(why)),
        }
        if media::is_ours(&file.path) {
            let one = self.open_media(&path, cancel).await?;
            let one = one.map_err(Error::tool)?;
            let kept = self.session.put_media(&one)?;
            // It can be named twice, or be attached already.
            let mut known = self.attached.iter().chain(&brought.media);
            let is_new = known.all(|(_, known)| known.file != kept.file);
            if is_new {
                brought.media.push((one.line(), kept));
            }
            return Ok(is_new);
        }
        let output = tool
            .run(call.arguments.clone(), &self.tool_ctx(&call, cancel))
            .await?;
        // One without the ending of a picture. The model looks at it itself.
        if !output.media.is_empty() {
            return Ok(false);
        }
        if brought.text.len() + output.content.len() > MAX_BYTES {
            return Err(Error::tool(
                "together with the others it is too long, so the model has to read it itself",
            ));
        }
        let said = untrusted(&file.path.replace('"', "'"), &output.content);
        let mut said = format!("\n\nThe user attached {file}:\n{said}");
        let rules = self.instructions_at(&path, |words| brought.text.contains(words));
        rules
            .iter()
            .for_each(|rules| said += &format!("\n\n{rules}"));
        brought.text += &said;
        Ok(true)
    }
}

/// Every file and folder that is there, once each.
fn files(message: &str, workspace: &Workspace, config: &Config) -> Vec<Named> {
    let there = |path: &str| workspace.resolve(path).is_ok_and(|path| path.exists());
    let quoted = quoted(message);
    let mut found = Vec::new();
    for (start, _) in message.match_indices('@') {
        let before = message[..start].chars().next_back();
        let begins = before.is_none_or(|c| c.is_whitespace() || "(,;".contains(c));
        if !begins || quoted.iter().any(|part| part.contains(&start)) {
            continue;
        }
        let Some(file) = named(&message[start + 1..], &there) else {
            continue;
        };
        if !is_agent(&file.path, workspace.root(), config) && !found.contains(&file) {
            found.push(file);
        }
    }
    found
}

/// The file that these words begin with. `"a b.txt"` is one with spaces in its name.
fn named(words: &str, there: &impl Fn(&str) -> bool) -> Option<Named> {
    let word = |text: &str| text.split(char::is_whitespace).next().map(str::to_owned);
    if let Some(quoted) = words.strip_prefix('"') {
        let line = quoted.lines().next()?;
        let (path, rest) = line.split_once('"')?;
        let lines = word(rest).and_then(|rest| in_file(&format!("{path}{rest}")).1);
        return there(path).then(|| Named {
            path: path.into(),
            lines,
        });
    }
    let word = word(words)?;
    // What ends the sentence is not a part of the name, unless there is such a file.
    let bare = word.trim_end_matches(|c: char| ".,:;!?)]}'\"".contains(c));
    [word.as_str(), bare].into_iter().find_map(|word| {
        let whole = Named {
            path: word.into(),
            lines: None,
        };
        let (path, lines) = in_file(word);
        let part = Named {
            path: path.into(),
            lines,
        };
        let is_there = |file: &Named| !file.path.is_empty() && there(&file.path);
        [whole, part].into_iter().find(is_there)
    })
}

/// `main.rs#20-45`, `main.rs#20-` and `main.rs#20`, which is one line. A colon does the same.
fn in_file(word: &str) -> (&str, Option<Lines>) {
    let found = word.rfind(['#', ':']).and_then(|at| {
        let (first, last) = match word[at + 1..].split_once('-') {
            Some((first, "")) => (first, None),
            Some((first, last)) => (first, Some(last)),
            None => (&word[at + 1..], Some(&word[at + 1..])),
        };
        let number = |text: &str| text.parse::<u64>().ok().filter(|number| *number > 0);
        let first = number(first)?;
        let last = match last {
            Some(last) => Some(number(last).filter(|last| *last >= first)?),
            None => None,
        };
        Some((&word[..at], Some(Lines { first, last })))
    });
    found.unwrap_or((word, None))
}

#[cfg(test)]
#[path = "attached_tests.rs"]
mod tests;
