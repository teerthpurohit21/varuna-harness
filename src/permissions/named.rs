//! Which programs of a project its own config starts: the script in the command of a hook, or the file
//! that `node` runs as a server. A yes to the project was for these too.
//! shortcut: what such a program loads itself, and what `npm run x` or `python -m x` stands for, is not
//! followed; a program can load anything, so only a list from its author could name that.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::{plain, shell, word_paths};
use crate::extend::frontmatter;
use crate::workspace::elsewhere;

/// Rules, and the checks that run the tests of the project. Both name files that are no part of the config.
const OTHERS: [&str; 2] = ["permissions", "verify"];
/// Its folders are read like the config itself.
const FOLDERS: &str = "skill_dirs";
/// What starts programs in the head of an agent, a command or a skill.
const IN_HEAD: [&str; 2] = ["hooks", "mcpServers"];

/// Whether a file of the config is of a kind that is read here.
pub(super) fn can_name(file: &Path) -> bool {
    matches!(ending(file), Some("json" | "toml" | "md"))
}

fn ending(file: &Path) -> Option<&str> {
    file.extension()?.to_str()
}

/// What one file of the config names, relative to the project.
pub(super) fn programs(file: &Path, content: &[u8], root: &Path) -> Vec<PathBuf> {
    if !can_name(file) {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(content);
    let mut commands = Vec::new();
    let mut folders = Vec::new();
    match ending(file) {
        Some("json") => match serde_json::from_str(&text) {
            Ok(value) => strings(&value, &mut commands),
            // Some of them may have comments.
            Err(_) => commands.extend(text.split('"').map(String::from)),
        },
        Some("toml") => {
            if let Ok(value) = toml::from_str::<Value>(&text) {
                strings(&value, &mut commands);
                strings(&value[FOLDERS], &mut folders);
            }
        }
        _ => {
            static STARTED: LazyLock<Regex> =
                LazyLock::new(|| Regex::new("!`([^`]+)`").expect("a fixed pattern"));
            let started = STARTED.captures_iter(&text);
            commands.extend(started.map(|found| found[1].to_owned()));
            // There can be hundreds of them, and most start nothing.
            if IN_HEAD.iter().any(|key| text.contains(key))
                && let Some((head, _)) = frontmatter(&text)
                && let Ok(head) = serde_json::to_value(head)
            {
                IN_HEAD
                    .iter()
                    .for_each(|key| strings(&head[key], &mut commands));
            }
        }
    }
    let programs = commands.iter().flat_map(|command| files_in(command, root));
    let folders = folders.iter().map(|folder| shell::place(root, folder));
    let folders = folders.filter(|folder| elsewhere(folder, root).is_none() && folder.is_dir());
    let all = programs.chain(folders);
    all.filter_map(|path| Some(path.strip_prefix(root).ok()?.to_path_buf()))
        .filter(|path| path.file_name().is_some())
        .collect()
}

fn strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.push(text.clone()),
        Value::Array(all) => all.iter().for_each(|one| strings(one, out)),
        Value::Object(all) => {
            let used = all
                .iter()
                .filter(|(key, _)| !OTHERS.contains(&key.as_str()));
            used.for_each(|(_, one)| strings(one, out));
        }
        _ => {}
    }
}

/// The files of the project that this command, or this one argument of it, names.
fn files_in(command: &str, root: &Path) -> Vec<PathBuf> {
    let mut parts = Vec::new();
    shell::all_segments(command, 0, &mut parts);
    let mut named = vec![(root.to_path_buf(), command.to_owned())];
    for (part, places) in shell::places(&parts, root) {
        let words = part.words.iter().chain(&part.reads);
        for word in words.flat_map(|word| word_paths(word)) {
            named.extend(places.iter().map(|place| (place.clone(), word.to_owned())));
        }
    }
    let real = named.iter().filter_map(|(place, word)| {
        // `$CLAUDE_PROJECT_DIR/a.sh` and `${workspaceFolder}/a.sh` are in the project.
        let path = match word.split_once('/') {
            Some((start, rest)) if start.contains(['$', '%']) => root.join(rest),
            _ => shell::place(place, word),
        };
        let is_here = elsewhere(&path, root).is_none();
        is_here.then(|| plain(&path))
    });
    real.filter(|path| path.is_file()).collect()
}
