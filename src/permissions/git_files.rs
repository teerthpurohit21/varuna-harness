//! Which files a git command prints the text of. Git is asked for their names.

use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use super::reads::{GIT, UNKNOWN, Words};
use super::{after_option, git_command, is_secret, shell};
use crate::vcs::git;
use crate::workspace::real_path;

/// How long git may take to name them.
const LIMIT: Duration = Duration::from_secs(5);

const POSES: &str =
    "and a folder there poses as a git repository, whose settings can start programs";

/// Flags that print text of files, for commands that otherwise do not.
const PRINTS: &str = "p u U W L c patch cc unified binary check full-index diff-merges word-diff \
    word-diff-regex color-words color-moved function-context";
/// The ones that make a diff show no text.
const QUIET: &str = "s q quiet no-patch name-only name-status stat shortstat numstat dirstat summary \
    compact-summary raw";
/// The ones that would get in the way of a list of names. Without them it only gets longer.
const LAYOUT: &str = "graph check s q quiet no-patch name-only name-status raw exit-code relative \
    diff-filter format pretty oneline color M C B find-renames find-copies find-copies-harder renames";
/// The ones that take the next word when nothing is glued to them.
const TAKES_NEXT: &str = "S G n U L author committer grep since until after before max-count skip date \
    glob exclude diff-filter diff-algorithm inter-hunk-context word-diff-regex unified";

/// The ones that name commits and files alike, for a tag can stand for a file.
const RANGES: &str = "all branches tags remotes glob";

fn lists(list: &str, flag: &str) -> bool {
    list.split_whitespace().any(|name| name == flag)
}

fn has(words: &Words, list: &str) -> bool {
    words.flags.iter().any(|(flag, _)| lists(list, flag))
}

/// The files, or why they cannot be told.
pub(super) fn printed(args: &[String], place: &Path) -> Result<Vec<PathBuf>, &'static str> {
    let mut place = place.to_path_buf();
    let mut rest = args;
    let mut known = true;
    let (sub, args) = loop {
        match rest {
            [] => return Ok(Vec::new()),
            [flag, after @ ..] if flag == "--no-pager" || flag == "-P" => rest = after,
            [flag, dir, after @ ..] if flag == "-C" => {
                place = shell::place(&place, dir);
                rest = after;
            }
            [flag, ..] if flag.starts_with('-') => {
                known = false;
                rest = after_option(rest);
            }
            [sub, after @ ..] => break (sub.as_str(), after),
        }
    };
    let real = real_path(&place);
    let top = repository(real.as_ref().unwrap_or(&place))?;
    let words = GIT.read(args.iter().filter(|a| *a != "--"));
    let start = question(sub, args, &words)?;
    if start.is_empty() {
        return Ok(Vec::new());
    }
    let Some(place) = real.as_ref().ok().filter(|_| known) else {
        return Err(UNKNOWN);
    };
    let Some(top) = top else {
        // Git has nothing to print here.
        return Ok(Vec::new());
    };
    let ask = |question: &[&str]| git::run_now(place, question, LIMIT).map_err(|_| UNKNOWN);

    let end = args.iter().position(|a| a == "--");
    let (before, files) = args.split_at(end.unwrap_or(args.len()));
    let named = match sub {
        "status" | "grep" => Named::default(),
        _ => named(before, end.is_some(), place)?,
    };
    let mut out = Vec::new();
    for (commit, path) in &named.files {
        // Of a folder's own id nobody can tell where its files are.
        ask(&["rev-parse", "--verify", &format!("{commit}^{{commit}}")])?;
        let whole = format!("{commit}:{path}");
        // Two folders are compared with all that is in them.
        if sub == "log" || (sub == "diff" && ask(&["cat-file", "-t", &whole])? != "blob") {
            return Err(UNKNOWN);
        }
        out.push(match path.strip_prefix("./") {
            Some(path) => place.join(path),
            None => top.join(path),
        });
    }
    if !out.is_empty() && !named.commits {
        return Ok(out);
    }

    let mut list = start;
    list.push("-z");
    if sub != "grep" {
        list.extend(["--no-renames", "--no-relative", "--name-only"]);
    }
    list.extend(named.words.iter().map(String::as_str));
    list.push("--");
    list.extend(files.iter().skip(1).map(String::as_str));
    list.extend(named.paths);
    let answer = ask(&list)?;
    // It had to be asked all the same: git refuses what is no commit.
    if sub != "show" || !has(&words, QUIET) || has(&words, PRINTS) {
        let files = answer.split('\0').map(|name| name.trim_start_matches('\n'));
        let files = files.filter(|name| !name.is_empty());
        out.extend(files.map(|name| top.join(name)));
    }
    Ok(out)
}

/// A private file that this `git add` would record, although git neither has it nor ignores it. An
/// error when that cannot be told.
pub(super) fn records(args: &[String], place: &Path) -> Result<Option<PathBuf>, &'static str> {
    let Some(("add" | "stage", args)) = git_command(args)
        .split_first()
        .map(|(sub, args)| (sub.as_str(), args))
    else {
        return Ok(None);
    };
    let words = GIT.read(args);
    // Git takes the start of a long name, too.
    let is_long = |flag: &&str, long: &str| flag.len() > 2 && long.starts_with(*flag);
    let has = |short: &str, long: &str| {
        words.flags.iter().any(|(flag, _)| *flag == short)
            || words.unknown.iter().any(|flag| is_long(flag, long))
    };
    if has("u", "--update") {
        return Ok(None);
    }
    let real = real_path(place).map_err(|_| UNKNOWN)?;
    let Some(top) = repository(&real)? else {
        return Ok(None);
    };
    let mut list = vec!["ls-files", "--others", "--full-name", "-z"];
    if !has("f", "--force") {
        list.push("--exclude-standard");
    }
    list.push("--");
    let all = words.operands.is_empty();
    list.extend(&words.operands);
    let answer = git::run_now(if all { top } else { &real }, &list, LIMIT).map_err(|_| UNKNOWN)?;
    let private = answer.split('\0').find(|name| is_secret(Path::new(name)));
    Ok(private.map(|name| top.join(name)))
}

/// Where git works, after its `-C`.
pub(super) fn place(args: &[String], place: &Path) -> PathBuf {
    let mut place = place.to_path_buf();
    let mut rest = args;
    while let Some(flag) = rest.first().filter(|flag| flag.starts_with('-')) {
        if let ("-C", Some(dir)) = (flag.as_str(), rest.get(1)) {
            place = shell::place(&place, dir);
        }
        rest = after_option(rest);
    }
    place
}

/// The folder around `place` that has the `.git`. On its way there git takes every folder with the right
/// files in it for a repository, and starts the programs that the `config` in it names.
pub(super) fn repository(place: &Path) -> Result<Option<&Path>, &'static str> {
    for dir in place.ancestors() {
        let has = |name: &str| dir.join(name).symlink_metadata().is_ok();
        if has(".git") {
            return Ok(Some(dir));
        }
        if has("HEAD") && (has("refs") || has("commondir")) {
            return Err(POSES);
        }
    }
    Ok(None)
}

/// The start of a git command that names the files whose text this one prints. Empty when it prints none.
/// shortcut: a list of the commands that print files, not of those that do not. All but the harmless ones
/// are a question until the user allows them; turn it round if one is missing here again.
fn question(sub: &str, args: &[String], words: &Words) -> Result<Vec<&'static str>, &'static str> {
    let prints = has(words, PRINTS);
    let odd = !words.unknown.is_empty();
    let hunks = args.iter().any(|a| a == "-p" || a == "--patch");
    let stash = args.first().is_some_and(|a| a == "show" || a == "list");
    Ok(match sub {
        "status" => match words.values(&["v", "verbose"]).count() {
            0 => Vec::new(),
            1 => vec!["diff", "--cached"],
            _ => return Err(UNKNOWN),
        },
        "log" | "show" | "diff" if odd => return Err(UNKNOWN),
        "show" | "diff" if has(words, RANGES) => return Err(UNKNOWN),
        "log" if prints => vec!["log", "--format="],
        "show" => vec!["show", "--format="],
        "diff" if prints || !has(words, QUIET) => vec!["diff"],
        "grep" => {
            // Anything else may be a commit to search, or files that git does not know.
            let before = args.iter().take_while(|a| *a != "--");
            let (flags, named): (Vec<_>, Vec<_>) = before.partition(|a| a.starts_with('-'));
            // `-etext` has the pattern in it.
            let glued = |a: &&String| {
                let letter = a.find(['e', 'f']);
                letter.is_some_and(|at| at + 1 < a.len())
            };
            let pattern = usize::from(!flags.iter().any(glued));
            if named.len() > pattern || flags.iter().any(|a| a.starts_with("--")) {
                return Err(UNKNOWN);
            }
            vec!["ls-files", "--full-name"]
        }
        "cat-file" | "archive" | "format-patch" | "range-diff" | "fast-export" | "bundle"
        | "difftool" => return Err(UNKNOWN),
        "whatchanged" | "diff-tree" | "diff-index" | "diff-files" | "reflog" if prints || odd => {
            return Err(UNKNOWN);
        }
        "stash" if stash && (prints || odd) => return Err(UNKNOWN),
        "add" | "checkout" | "commit" | "reset" | "restore" | "stash" if hunks => {
            return Err(UNKNOWN);
        }
        _ => Vec::new(),
    })
}

/// What the words before `--` name.
#[derive(Default)]
struct Named<'a> {
    /// Flags and commits, for a command that lists names.
    words: Vec<String>,
    commits: bool,
    /// `HEAD:src/a.rs`: a commit and a path in it.
    files: Vec<(&'a str, &'a str)>,
    paths: Vec<&'a str>,
}

fn named<'a>(words: &'a [String], no_paths: bool, place: &Path) -> Result<Named<'a>, &'static str> {
    let mut out = Named::default();
    let mut takes_next = false;
    for word in words {
        let flags = GIT.read([word]).flags;
        let layout = |(flag, _): &(&str, &str)| lists(LAYOUT, flag);
        let submodules = flags.iter().any(|(flag, _)| *flag == "submodule");
        if (takes_next && word.starts_with('-')) || submodules {
            return Err(UNKNOWN);
        }
        let is_value = std::mem::take(&mut takes_next);
        if flags.iter().any(layout) {
            if !flags.iter().all(layout) {
                return Err(UNKNOWN);
            }
            continue;
        }
        // Doing the merges again would start the merge drivers. What differs from that differs from a parent.
        if flags.iter().any(|(flag, _)| *flag == "diff-merges") {
            out.words.push("--diff-merges=separate".into());
            continue;
        }
        if is_value || word.starts_with('-') {
            let last = flags.last();
            takes_next =
                last.is_some_and(|(flag, value)| value.is_empty() && lists(TAKES_NEXT, flag));
            out.words.push(word.clone());
            continue;
        }
        // No commit is called like this. And git refuses a word that is a file as well as a commit.
        let pattern = word.contains(['*', '?', '[']) && !word.contains([':', '{']);
        let is_path = || pattern || place.join(word).symlink_metadata().is_ok();
        if !no_paths && !word.starts_with([':', '^']) && is_path() {
            out.paths.push(word);
        } else if let Some((commit, path)) = word.split_once(':') {
            let up = Path::new(path)
                .components()
                .any(|c| c == Component::ParentDir);
            // Without a commit it is the index, a search for a commit or a pattern for paths.
            if commit.is_empty() || word.contains('{') || path.starts_with('/') || up {
                return Err(UNKNOWN);
            }
            out.files.push((commit, path));
        } else {
            out.commits = true;
            out.words.push(commits(word)?);
        }
    }
    if takes_next {
        return Err(UNKNOWN);
    }
    Ok(out)
}

/// The commits that a word names, so that git refuses it when it stands for a file or a folder.
fn commits(word: &str) -> Result<String, &'static str> {
    let only = |name: &str| match name {
        "" => String::new(),
        name => format!("{name}^{{commit}}"),
    };
    // `HEAD^{tree}`, and all that `:/` finds.
    if word.contains("^{") {
        return Err(UNKNOWN);
    }
    let (not, name) = match word.strip_prefix('^') {
        Some(name) => ("^", name),
        None => ("", word),
    };
    Ok(match name.split_once("..") {
        Some((from, to)) => match to.strip_prefix('.') {
            Some(to) => format!("{not}{}...{}", only(from), only(to)),
            None => format!("{not}{}..{}", only(from), only(to)),
        },
        // Only a commit has parents.
        None if ["^!", "^@", "^-"].iter().any(|end| name.ends_with(end)) => word.into(),
        None => format!("{not}{}", only(name)),
    })
}
