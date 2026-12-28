//! Which files a git command prints the text of. Git is asked for their names.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::reads::{GIT, Words};
use super::{git_command, shell};
use crate::vcs::git;
use crate::workspace::real_path;

/// How long git may take to name them.
const LIMIT: Duration = Duration::from_secs(5);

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

fn lists(list: &str, flag: &str) -> bool {
    list.split_whitespace().any(|name| name == flag)
}

fn has(words: &Words, list: &str) -> bool {
    words.flags.iter().any(|(flag, _)| lists(list, flag))
}

/// The files. `None` when that cannot be told.
pub(super) fn printed(args: &[String], place: &Path) -> Option<Vec<PathBuf>> {
    let mut place = place.to_path_buf();
    let mut rest = args;
    let mut known = true;
    let (sub, args) = loop {
        match rest {
            [] => return Some(Vec::new()),
            [flag, after @ ..] if flag == "--no-pager" || flag == "-P" => rest = after,
            [flag, dir, after @ ..] if flag == "-C" => {
                place = shell::place(&place, dir);
                rest = after;
            }
            [flag, ..] if flag.starts_with('-') => {
                known = false;
                rest = git_command(rest);
            }
            [sub, after @ ..] => break (sub.as_str(), after),
        }
    };
    // `HEAD:file` has been judged by its name. `:/text` is a commit.
    let named = |a: &String| {
        ["show", "diff"].contains(&sub)
            && a.contains(':')
            && !a.starts_with([':', '-'])
            && !a.contains('{')
    };
    let (names, others): (Vec<_>, Vec<_>) = args.iter().cloned().partition(named);
    let flag = |a: &String| a.starts_with('-') && a != "--";
    if !names.is_empty() && others.iter().all(flag) {
        return Some(Vec::new());
    }
    let question = question(sub, &others)?;
    if question.is_empty() {
        return Some(Vec::new());
    }
    let place = real_path(place).ok().filter(|_| known)?;
    let Some(top) = place.ancestors().find(|dir| dir.join(".git").exists()) else {
        // Git has nothing to print here.
        return Some(Vec::new());
    };
    let question: Vec<&str> = question.iter().map(String::as_str).collect();
    let answer = git::run_now(&place, &question, LIMIT).ok()?;
    let files = answer.split('\0').map(|name| name.trim_start_matches('\n'));
    let files: Vec<PathBuf> = files
        .filter(|name| !name.is_empty())
        .map(|name| top.join(name))
        .collect();
    let words = GIT.read(args);
    match sub {
        // All of them are commits, or git would have refused.
        "show" if has(&words, QUIET) && !has(&words, PRINTS) => Some(Vec::new()),
        "show" if files.is_empty() => None,
        _ => Some(files),
    }
}

/// The git command that names the files whose text this one prints: no words when it prints none,
/// `None` when that cannot be told.
/// shortcut: `cat-file`, `stash show` and other rare ones are not looked at. They are a question
/// until the user allows them; look at them too if somebody allows all of git and has `read` rules.
fn question(sub: &str, args: &[String]) -> Option<Vec<String>> {
    let words = GIT.read(args.iter().filter(|a| *a != "--"));
    let prints = has(&words, PRINTS);
    let verbose = words.values(&["v", "verbose"]).count();
    let start: &[&str] = match sub {
        "status" if verbose > 1 => return None,
        "status" if verbose == 1 => &["diff", "--cached"],
        "log" if prints || !words.unknown.is_empty() => &["log", "--format="],
        // Merges too, and nothing at all when it is given the hash of a file.
        "show" => &["log", "--format=", "--no-walk", "-m"],
        "diff" if prints || !has(&words, QUIET) => &["diff"],
        "grep" => &["ls-files", "--full-name"],
        _ => return Some(Vec::new()),
    };
    let mut out: Vec<String> = start.iter().map(ToString::to_string).collect();
    out.push("-z".into());
    if sub != "grep" {
        let names = ["--no-renames", "--no-relative", "--name-only"];
        out.extend(names.map(String::from));
    }
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let (before, files) = args.split_at(end);
    match sub {
        "status" => return Some(out),
        "grep" => {
            // Anything else may be a commit to search, or files that git does not know.
            let named = before.iter().filter(|a| !a.starts_with('-')).count();
            if named > 1 || before.iter().any(|a| a.starts_with("--")) {
                return None;
            }
        }
        _ if !words.unknown.is_empty() => return None,
        _ => out.extend(revisions(before)?),
    }
    out.extend_from_slice(files);
    Some(out)
}

/// The words before `--` for a command that lists names.
fn revisions(words: &[String]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut takes_next = false;
    for word in words {
        let flags = GIT.read([word]).flags;
        let layout = |(flag, _): &(&str, &str)| lists(LAYOUT, flag);
        let submodules = flags.iter().any(|(flag, _)| *flag == "submodule");
        // `HEAD^{blob}` and the like can be a file without a name.
        if (takes_next && word.starts_with('-')) || submodules || word.contains("^{") {
            return None;
        }
        let is_value = std::mem::take(&mut takes_next);
        if flags.iter().any(layout) {
            if !flags.iter().all(layout) {
                return None;
            }
            continue;
        }
        let last = flags.last();
        takes_next = last.is_some_and(|(flag, value)| value.is_empty() && lists(TAKES_NEXT, flag));
        let hash = word.len() >= 4 && word.chars().all(|c| c.is_ascii_hexdigit());
        // Git refuses it then, when it is the hash of a file.
        out.push(if hash && !is_value {
            format!("{word}^{{commit}}")
        } else {
            word.clone()
        });
    }
    (!takes_next).then_some(out)
}
