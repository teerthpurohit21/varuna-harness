//! What an agent made that git does not record, and that would go with its copy.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use ignore::WalkBuilder;

use crate::Result;
use crate::vcs::git;
use crate::workspace::{STATE_DIR, slashed};

/// Folders and files that tools make again on their own, in lower case. All others may be work.
const MADE_AGAIN: [&str; 32] = [
    STATE_DIR,
    ".coverage",
    ".dart_tool",
    ".ds_store",
    ".eggs",
    ".gradle",
    ".hypothesis",
    ".next",
    ".nox",
    ".nuxt",
    ".nyc_output",
    ".output",
    ".svelte-kit",
    ".terraform",
    ".tox",
    ".turbo",
    ".venv",
    "_build",
    "bin",
    "bower_components",
    "build",
    "coverage",
    "deriveddata",
    "dist",
    "htmlcov",
    "node_modules",
    "obj",
    "out",
    "pods",
    "target",
    "vendor",
    "venv",
];
const MADE_AGAIN_ENDS: [&str; 8] = [
    ".class",
    ".egg-info",
    ".log",
    ".o",
    ".obj",
    ".pyc",
    ".tmp",
    ".tsbuildinfo",
];

/// Ignored files, whole ignored folders, and repositories of their own that came in with `range`.
/// A copy starts with none of them, so whatever is there was made in it.
pub(super) async fn unrecorded(copy: &Path, range: &str) -> Result<BTreeSet<String>> {
    let status = [
        "status",
        "--porcelain",
        "-z",
        "--untracked-files=all",
        "--ignored=matching",
    ];
    let status = git::run(copy, &status).await?;
    let ignored = status
        .split('\0')
        .filter_map(|line| line.strip_prefix("!! "))
        .filter(|path| !made_again(copy, path));
    let changes = ["diff", "--raw", "-z", "--no-renames", range];
    let changes = git::run(copy, &changes).await?;
    let changes: Vec<&str> = changes.split('\0').collect();
    let (pairs, _) = changes.as_chunks::<2>();
    // Git keeps only the commit id of a repository inside another one.
    let nested = pairs.iter().filter_map(|[change, path]| {
        let new = change.split(' ').nth(1)?;
        (new == "160000").then_some(*path)
    });
    // One that was there before is an empty folder in a copy, and git does not say when it gets files.
    let changed: BTreeSet<PathBuf> = git::changed_files(copy).await?.into_iter().collect();
    let tracked = git::run(copy, &["ls-files", "--stage", "-z"]).await?;
    let repositories = tracked
        .split('\0')
        .filter_map(|entry| Some(entry.strip_prefix("160000 ")?.split_once('\t')?.1));
    let filled = repositories.clone().filter(|path| {
        let folder = copy.join(path);
        let empty = std::fs::read_dir(&folder).map_or(true, |mut inside| inside.next().is_none());
        let recorded = folder.join(".git").exists() && !changed.contains(Path::new(path));
        !empty && !recorded
    });
    let inside = repositories
        .filter(|path| copy.join(path).join(".git").exists())
        .flat_map(|path| ignored_in(copy, path));
    let all = ignored.chain(nested).chain(filled).map(str::to_owned);
    Ok(all.chain(inside).collect())
}

/// What a repository inside the copy ignores itself, which git does not say from outside. The files are
/// compared here, because git would start the programs that the settings in there name.
fn ignored_in(copy: &Path, repository: &str) -> Vec<String> {
    let folder = copy.join(repository);
    let entries = |filter: bool| -> BTreeSet<PathBuf> {
        let top = folder.clone();
        let mut walk = WalkBuilder::new(&folder);
        walk.standard_filters(false)
            .git_ignore(filter)
            .git_exclude(filter)
            .git_global(filter)
            .filter_entry(move |entry| {
                let path = entry.path().strip_prefix(&top).unwrap_or(entry.path());
                let made = || made_again(&top, &path.to_string_lossy());
                entry.depth() == 0 || (entry.file_name() != ".git" && !made())
            });
        let entries = walk.build().flatten();
        let inside =
            |entry: ignore::DirEntry| Some(entry.path().strip_prefix(&folder).ok()?.into());
        entries.filter_map(inside).collect()
    };
    let recorded = entries(true);
    let mut out: Vec<PathBuf> = Vec::new();
    for path in entries(false) {
        // Of a whole folder its name is enough.
        let named = out.last().is_some_and(|folder| path.starts_with(folder));
        if !named && !recorded.contains(&path) {
            out.push(path);
        }
    }
    let shown = |path: &PathBuf| format!("{repository}/{}", slashed(path));
    out.iter().map(shown).collect()
}

fn made_again(copy: &Path, path: &str) -> bool {
    let known = |part: &str| {
        let part = part.to_lowercase();
        MADE_AGAIN.contains(&part.as_str())
            || part.trim_end_matches('_').ends_with("cache")
            || MADE_AGAIN_ENDS.iter().any(|end| part.ends_with(end))
    };
    // Cargo and others mark such a folder themselves.
    path.split('/').any(known) || copy.join(path).join("CACHEDIR.TAG").exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_folders_and_files_named_as_a_cache_are_one() {
        let copy = Path::new("/nowhere");
        for made in [
            "a/__pycache__/m",
            ".eslintcache",
            ".pytest_cache/",
            ".npm-cache/x",
        ] {
            assert!(made_again(copy, made), "{made}");
        }
        for work in ["cached_results.json", "cache.db", "src/cachetools/a.py"] {
            assert!(!made_again(copy, work), "{work}");
        }
    }
}
