//! Where the text of a check leads to that is not in a copy of the project.

use std::path::{Component, Path, PathBuf};

use regex::bytes::Regex;

use crate::permissions::Place;
use crate::workspace::slashed;
use crate::{Error, Result};

/// A longer file is data.
const MAX_FILE: u64 = 1 << 20;
/// What people read, and what no check takes its orders from.
const PROSE: [&str; 6] = ["md", "mdx", "rst", "adoc", "svg", "lock"];
/// Settings of editors and agents, which hold full paths.
const EDITORS: [&str; 8] = [
    ".claude", ".codex", ".cursor", ".gemini", ".idea", ".varuna", ".vscode", ".zed",
];

#[derive(Debug, Default, PartialEq)]
pub(super) struct Leads {
    /// What names the project by its full path: this file, or the command.
    pub to_itself: Option<String>,
    /// Something names a path that is outside the project and there.
    pub outside: bool,
}

/// Looks through the command, which runs in `dir`, and through the files of the project in `copy`.
pub(super) fn find(place: &Place, dir: &Path, command: &str, copy: &Path) -> Result<Leads> {
    let itself = names_of(&place.top)?;
    let upwards = pattern(r"(?:\.\.[/\\])+[\w.@/\\ -]*[\w-]")?;
    let mut leads = Leads::default();
    let project = place.top.join(&place.inside);
    let mut look = |name: &str, text: &[u8], from: &[&Path]| {
        if leads.to_itself.is_none() && itself.is_match(text) {
            leads.to_itself = Some(name.to_owned());
        }
        let named = upwards.find_iter(text).map(|found| found.as_bytes());
        for named in named.filter_map(|named| std::str::from_utf8(named).ok()) {
            leads.outside = leads.outside
                || from.iter().any(|from| {
                    let path = plain(&from.join(named));
                    !path.starts_with(&place.top) && path.exists()
                });
        }
    };
    look("the command", command.as_bytes(), &[dir, &project]);
    for (path, found) in super::untracked::below(copy) {
        let inside = path.strip_prefix(copy).unwrap_or(&path);
        if !found.is_file() || found.len() > MAX_FILE || is_only_read(inside) {
            continue;
        }
        let present = place.top.join(inside);
        let above = present.parent().unwrap_or(&place.top);
        // What cannot be read has just been laid out by git and is no text.
        if let Ok(text) = std::fs::read(&path) {
            let name = format!("'{}'", slashed(inside));
            look(&name, &text, &[above, dir, &project]);
        }
    }
    Ok(leads)
}

fn pattern(text: &str) -> Result<Regex> {
    Regex::new(text).map_err(|e| Error::Other(format!("a path could not be searched for: {e}")))
}

/// All usual ways to write the path of a folder.
fn names_of(folder: &Path) -> Result<Regex> {
    let mut names = vec![folder.display().to_string(), slashed(folder)];
    if let Some(inside) =
        dirs::home_dir().and_then(|home| folder.strip_prefix(home).ok().map(slashed))
    {
        names.extend(["~", "$HOME", "${HOME}"].map(|home| format!("{home}/{inside}")));
    }
    // As in JSON and in most languages.
    names.extend(names.clone().iter().map(|name| name.replace('\\', r"\\")));
    let names: Vec<String> = names.iter().map(|name| regex::escape(name)).collect();
    pattern(&format!(r"(?:{})(?:[^\w.-]|\.?$|\.\W)", names.join("|")))
}

fn is_only_read(inside: &Path) -> bool {
    let end = inside.extension().unwrap_or_default().to_string_lossy();
    PROSE.contains(&end.as_ref())
        || inside
            .components()
            .any(|part| EDITORS.iter().any(|name| part.as_os_str() == *name))
}

/// Without `..`, as far as that goes without looking at links.
pub(super) fn plain(path: &Path) -> PathBuf {
    let mut plain = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                plain.pop();
            }
            Component::CurDir => {}
            part => plain.push(part),
        }
    }
    plain
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_projects_own_path_and_ways_out_of_it_are_found() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().join("app");
        let copy = dir.path().join("copy");
        for folder in [&top, &copy, &dir.path().join("beside")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::create_dir(copy.join("src")).unwrap();
        let place = Place {
            top: top.clone(),
            inside: PathBuf::new(),
        };
        let own = top.display().to_string();
        let find = |command: &str| {
            let leads = find(&place, &top, command, &copy).unwrap();
            (leads.to_itself, leads.outside)
        };
        let command = Some("the command".to_owned());
        assert_eq!(find("npm test"), (None, false));
        assert_eq!(find(&format!("cd {own} && x")), (command.clone(), false));
        assert_eq!(find(&format!("ls \"{own}\"")), (command, false));
        assert_eq!(
            find(&format!("ls {own}le {own}.old {own}-2/x")),
            (None, false)
        );
        assert_eq!(find("cat ../beside"), (None, true));
        assert_eq!(find("cat ../nothing ../app/x"), (None, false));

        std::fs::write(copy.join("notes.md"), &own).unwrap();
        std::fs::write(copy.join("src/a.js"), "import '../b'").unwrap();
        assert_eq!(find("x"), (None, false));
        std::fs::write(copy.join("src/a.js"), "read('../../beside')").unwrap();
        assert_eq!(find("x"), (None, true));
        std::fs::write(copy.join("run.sh"), format!("cd {own}\n")).unwrap();
        assert_eq!(find("x"), (Some("'run.sh'".into()), true));
    }
}
