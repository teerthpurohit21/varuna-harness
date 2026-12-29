//! What `/` and `@` in the box complete to: names, and the files of the project with those that are used
//! often in front. The order follows opencode, `packages/tui/src/component/prompt/autocomplete.tsx`, and
//! what counts as often its `packages/tui/src/prompt/frecency.tsx`.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::{Deserialize, Serialize};

use super::menu::Item;
use super::ui::plain;
use crate::workspace::STATE_DIR;
use crate::workspace::slashed;

const FILE: &str = "file";
const FOLDER: &str = "folder";
/// shortcut: a project with more shows only the first ones, search while typing when somebody misses one.
const MAX_FILES: usize = 50_000;
/// So many files are remembered, those used last.
const REMEMBERED: usize = 1000;
const DAY: f64 = 86_400_000.0;
/// How well a name fits, from the best to the least.
const FITS: [f64; 5] = [16.0, 8.0, 4.0, 2.0, 1.0];
/// Fewer letters are in almost every path, one after the other.
const ENOUGH: usize = 3;

/// The files and folders below `root`, a folder with `/` at its end.
pub(super) fn files(root: &Path) -> Vec<String> {
    let own = |entry: &ignore::DirEntry| {
        let name = entry.file_name();
        entry.depth() == 0 || (name != ".git" && name != STATE_DIR)
    };
    let mut walk = ignore::WalkBuilder::new(root);
    walk.hidden(false).require_git(false).filter_entry(own);
    let found = walk.build().flatten().filter_map(|entry| {
        let path = slashed(entry.path().strip_prefix(root).ok()?);
        let kind = entry.file_type()?;
        match (path.is_empty(), kind.is_dir(), kind.is_file()) {
            (false, true, _) => Some(path + "/"),
            (false, _, true) => Some(path),
            _ => None,
        }
    });
    // A name that would change the screen cannot be typed either.
    let found = found.filter(|path| plain(path) == *path && !path.contains('"'));
    found.take(MAX_FILES).collect()
}

/// What `word` can become, the best first.
pub(super) fn offered(names: &[Item], files: &[String], used: &Used, word: &str) -> Vec<Item> {
    let typed = word.to_lowercase();
    let starts = |item: &&Item| item.label.to_lowercase().starts_with(&typed);
    let mut items: Vec<Item> = names.iter().filter(starts).cloned().collect();
    let Some(typed) = typed.strip_prefix('@') else {
        return items;
    };
    let typed = typed.trim_start_matches('"');
    let (typed, lines) = typed.split_at(typed.rfind('#').unwrap_or(typed.len()));
    let now = Utc::now().timestamp_millis();
    let mut found: Vec<(f64, &String)> = files
        .iter()
        .filter_map(|path| Some((fit(path, typed)? * (1.0 + used.score(path, now)), path)))
        .collect();
    // Without a word to go by, the files stay in the order of their folders.
    let short = |path: &String| if typed.is_empty() { 0 } else { path.len() };
    found
        .sort_by(|(a, one), (b, other)| b.total_cmp(a).then_with(|| short(one).cmp(&short(other))));
    items.extend(found.into_iter().map(|(_, path)| item(path, lines)));
    items
}

fn item(path: &str, lines: &str) -> Item {
    let name = match path.contains(char::is_whitespace) {
        true => format!("@\"{path}\""),
        false => format!("@{path}"),
    };
    match is_folder(path) {
        true => Item::new(name, FOLDER),
        false => Item::new(name + lines, FILE),
    }
}

fn is_folder(path: &str) -> bool {
    path.ends_with('/')
}

/// The file or folder that this item stands for, and whether it is a folder.
pub(super) fn file_of(item: &Item) -> Option<(&str, bool)> {
    let is_folder = item.note == FOLDER;
    if !is_folder && item.note != FILE {
        return None;
    }
    let name = item.label.strip_prefix('@')?;
    let path = match name.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"')?.0,
        None => name,
    };
    Some((path, is_folder))
}

/// Whether, and how well, `typed` finds this path.
fn fit(path: &str, typed: &str) -> Option<f64> {
    let path = path.to_lowercase();
    let bare = path.trim_end_matches('/');
    let name = bare.rsplit('/').next().unwrap_or(bare);
    let stem = name.split('.').next();
    let kind = if typed.is_empty() || (typed.contains('/') && path.starts_with(typed)) {
        1
    } else if name == typed || stem == Some(typed) {
        0
    } else if name.starts_with(typed) {
        1
    } else if path.starts_with(typed) || name.contains(typed) {
        2
    } else if path.contains(typed) {
        3
    } else if typed.len() >= ENOUGH && has_in_order(&path, typed) {
        4
    } else {
        return None;
    };
    FITS.get(kind).copied()
}

fn has_in_order(path: &str, typed: &str) -> bool {
    let mut left = path.chars();
    typed.chars().all(|wanted| left.any(|c| c == wanted))
}

/// The files that the user has picked, in all projects.
#[derive(Default)]
pub struct Used {
    root: PathBuf,
    file: Option<PathBuf>,
    picked: HashMap<PathBuf, Picked>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Picked {
    frequency: u32,
    /// In milliseconds since 1970.
    #[serde(rename = "lastOpen")]
    last_open: i64,
}

#[derive(Serialize, Deserialize)]
struct Line {
    path: PathBuf,
    #[serde(flatten)]
    picked: Picked,
}

impl Used {
    /// A missing file is normal on first use, and a line that cannot be read is left out.
    pub fn in_file(file: PathBuf, root: &Path) -> Self {
        let saved = std::fs::read_to_string(&file).unwrap_or_default();
        let lines = saved.lines().filter(|line| !line.is_empty());
        let count = lines.clone().count();
        let read = lines.filter_map(|line| serde_json::from_str::<Line>(line).ok());
        let mut used = Self {
            root: root.into(),
            picked: read.map(|line| (line.path, line.picked)).collect(),
            file: Some(file),
        };
        if count > REMEMBERED {
            used.forget_old();
        }
        used
    }

    /// The more often and the later it was picked, the higher.
    fn score(&self, path: &str, now: i64) -> f64 {
        self.picked
            .get(&self.root.join(path))
            .map_or(0.0, |picked| {
                let days = (now - picked.last_open).max(0) as f64 / DAY;
                f64::from(picked.frequency) / (1.0 + days)
            })
    }

    pub fn pick(&mut self, path: &str) {
        let path = self.root.join(path);
        let before = self.picked.get(&path).map_or(0, |picked| picked.frequency);
        let picked = Picked {
            frequency: before.saturating_add(1),
            last_open: Utc::now().timestamp_millis(),
        };
        self.picked.insert(path.clone(), picked);
        self.save(&[Line { path, picked }], false);
    }

    fn forget_old(&mut self) {
        let picked = std::mem::take(&mut self.picked).into_iter();
        let mut lines: Vec<Line> = picked.map(|(path, picked)| Line { path, picked }).collect();
        lines.sort_by_key(|line| std::cmp::Reverse(line.picked.last_open));
        lines.truncate(REMEMBERED);
        self.save(&lines, true);
        let kept = lines.into_iter().map(|line| (line.path, line.picked));
        self.picked = kept.collect();
    }

    /// Losing what was picked is not worth stopping a chat for.
    fn save(&self, lines: &[Line], anew: bool) {
        let Some(file) = &self.file else { return };
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut options = std::fs::OpenOptions::new();
        options
            .create(true)
            .write(true)
            .append(!anew)
            .truncate(anew);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let lines = lines
            .iter()
            .filter_map(|line| serde_json::to_string(line).ok());
        let text: String = lines.map(|line| line + "\n").collect();
        if let Ok(mut file) = options.open(file) {
            let _ = file.write_all(text.as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offers(files: &[&str], used: &Used, word: &str) -> Vec<String> {
        let files: Vec<String> = files.iter().map(ToString::to_string).collect();
        let names = [Item::new("@codex", "agent"), Item::new("/model", "")];
        let items = offered(&names, &files, used, word).into_iter();
        items.map(|item| item.label).collect()
    }

    #[test]
    fn a_file_is_found_by_any_part_and_the_best_comes_first() {
        let files = [
            "docs/remodel.md",
            "src/model.rs",
            "src/",
            "src/model/mod.rs",
            "x/m-o-d.rs",
        ];
        let none = Used::default();
        let all = [
            "@src/model/mod.rs",
            "@src/model.rs",
            "@docs/remodel.md",
            "@x/m-o-d.rs",
        ];
        assert_eq!(offers(&files, &none, "@mod"), all);
        assert_eq!(
            offers(&files, &none, "@src/m"),
            ["@src/model.rs", "@src/model/mod.rs"]
        );
        assert_eq!(offers(&files, &none, "@SRC")[0], "@src/");
        assert_eq!(offers(&files, &none, "@co"), ["@codex"]);
        assert_eq!(offers(&files, &none, "/mod"), ["/model"]);
        assert_eq!(offers(&files, &none, "@").len(), 6);
    }

    #[test]
    fn lines_stay_and_a_name_with_spaces_is_quoted() {
        let files = ["my notes.md", "src/a.rs", "src/"];
        let none = Used::default();
        assert_eq!(offers(&files, &none, "@a.rs#20-45"), ["@src/a.rs#20-45"]);
        assert_eq!(offers(&files, &none, "@notes#3"), ["@\"my notes.md\"#3"]);
        assert_eq!(offers(&files, &none, "@\"my"), ["@\"my notes.md\""]);
        assert_eq!(offers(&files, &none, "@src/#3"), ["@src/", "@src/a.rs#3"]);
        let file = item("my notes.md", "#3");
        assert_eq!(file_of(&file), Some(("my notes.md", false)));
        assert_eq!(file_of(&item("src/", "")), Some(("src/", true)));
        assert_eq!(file_of(&Item::new("@codex", "agent")), None);
    }

    #[test]
    fn what_is_picked_often_and_lately_comes_first_also_in_the_next_chat() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("data/files.jsonl");
        let files = ["a/test.rs", "b/test.rs", "c/test.rs"];
        let mut used = Used::in_file(store.clone(), dir.path());
        used.pick("c/test.rs");
        used.pick("c/test.rs");
        used.pick("b/test.rs");
        let order = ["@c/test.rs", "@b/test.rs", "@a/test.rs"];
        assert_eq!(offers(&files, &used, "@test"), order);
        assert_eq!(
            offers(&files, &used, "@"),
            ["@codex", order[0], order[1], order[2]]
        );

        std::fs::write(
            &store,
            std::fs::read_to_string(&store).unwrap() + "broken\n",
        )
        .unwrap();
        let again = Used::in_file(store.clone(), dir.path());
        assert_eq!(offers(&files, &again, "@test"), order);
        let elsewhere = Used::in_file(store, &dir.path().join("other"));
        assert_eq!(offers(&files, &elsewhere, "@test")[0], "@a/test.rs");

        let now = Utc::now().timestamp_millis();
        assert!((again.score("c/test.rs", now) - 2.0).abs() < 0.01);
        let tomorrow = now + 86_400_000;
        assert!((again.score("c/test.rs", tomorrow) - 1.0).abs() < 0.01);
    }

    #[test]
    fn only_the_last_ones_are_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("files.jsonl");
        let line = |n: usize| format!(r#"{{"path":"/p/{n}","frequency":1,"lastOpen":{n}}}"#) + "\n";
        std::fs::write(&store, (0..REMEMBERED + 5).map(line).collect::<String>()).unwrap();
        let used = Used::in_file(store.clone(), Path::new("/p"));
        assert_eq!(used.picked.len(), REMEMBERED);
        assert!(!used.picked.contains_key(Path::new("/p/4")));
        let kept = std::fs::read_to_string(&store).unwrap();
        assert_eq!(kept.lines().count(), REMEMBERED);
    }

    #[test]
    fn hidden_files_and_folders_are_there_but_not_what_git_ignores() {
        let dir = tempfile::tempdir().unwrap();
        for file in [
            ".github/ci.yml",
            ".git/config",
            ".varuna/x",
            "out/a.o",
            "src/main.rs",
        ] {
            let file = dir.path().join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "").unwrap();
        }
        std::fs::write(dir.path().join(".gitignore"), "out\n").unwrap();
        let mut found = files(dir.path());
        found.sort();
        let all = [
            ".github/",
            ".github/ci.yml",
            ".gitignore",
            "src/",
            "src/main.rs",
        ];
        assert_eq!(found, all);
    }
}
