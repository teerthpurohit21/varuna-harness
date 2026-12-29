//! Which commands only read, and which files they read without naming them.
//!
//! A program that can also write or start something has a list of the flags that are harmless. Any
//! other flag, a new one or a shortened one, is a question to the user.

use std::path::{Path, PathBuf};

use globset::{GlobBuilder, GlobMatcher};
use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;
use ignore::types::TypesBuilder;
use regex::Regex;

use super::shell::{self, Link, Segment, program, unwrap};
use super::{git_files, is_secret, literal_brackets};
use crate::workspace::{Workspace, elsewhere, is_repository, real_path};

/// A search through more files than this is not looked at first.
const MAX_FOUND: usize = 300_000;

/// Why it cannot be told what a command reads, as the user gets to see it.
const TOO_MANY: &str = "which reads more files than can be checked for secrets first";
pub(super) const UNKNOWN: &str = "and it does not show beforehand which files that reads";

const ELSEWHERE: &str = "and a link on the way leads to another computer";

/// Flags as getopt writes them: `k:` takes a value, `u::` only one that is glued to it. Long ones
/// have `=` and `?` for the same.
pub(super) struct Flags {
    pub short: &'static str,
    pub long: &'static str,
}

const SORT: Flags = Flags {
    short: "bcCdfghiMmnRrsuVzk:t:",
    long: "ignore-leading-blanks dictionary-order ignore-case general-numeric-sort \
        human-numeric-sort month-sort numeric-sort random-sort reverse version-sort check? merge \
        key= field-separator= stable unique zero-terminated",
};
const UNIQ: Flags = Flags {
    short: "cdDiuzf:s:w:",
    long: "count repeated unique ignore-case zero-terminated skip-fields= skip-chars= check-chars=",
};
const FILE: Flags = Flags {
    short: "bhiIkLNr0",
    long: "brief mime mime-type mime-encoding extension keep-going dereference no-dereference \
        no-pad raw print0",
};
const TREE: Flags = Flags {
    short: "aACdDfFghinpqrsStuUvxXJL:I:P:",
    long: "dirsfirst filesfirst noreport prune gitignore ignore-case matchdirs du si",
};
const DIFF: Flags = Flags {
    short: "abBdEipqstTuwyZC:U:W:",
    long: "brief unified? context? side-by-side width= text minimal ignore-case ignore-all-space \
        ignore-space-change ignore-blank-lines ignore-trailing-space strip-trailing-cr \
        report-identical-files suppress-common-lines show-c-function color?",
};
const GREP: Flags = Flags {
    short: "0123456789abcEFGHhIiLlnoPqRrsvwxA:B:C:d:e:f:m:",
    long: "extended-regexp fixed-strings basic-regexp perl-regexp regexp= file= ignore-case \
        no-ignore-case invert-match word-regexp line-regexp count color? colour? \
        files-with-matches files-without-match max-count= only-matching quiet silent no-messages \
        byte-offset with-filename no-filename line-number initial-tab text binary-files= \
        after-context= before-context= context= recursive dereference-recursive directories= \
        include= exclude= exclude-dir=",
};
const RG: Flags = Flags {
    short: ".0abcFHhIiLlNnoPpqSsUuVvwxA:B:C:d:e:f:g:M:m:r:T:t:",
    long: "regexp= file= glob= type= type-not= after-context= before-context= context= max-count= \
        max-depth= max-columns= max-columns-preview replace= color= colors= sort= sortr= hidden \
        no-ignore no-ignore-vcs unrestricted follow files type-list count count-matches \
        files-with-matches files-without-match fixed-strings ignore-case smart-case \
        case-sensitive line-number no-line-number line-regexp word-regexp invert-match multiline \
        multiline-dotall only-matching heading no-heading with-filename no-filename column \
        no-column byte-offset trim vimgrep json stats passthru pcre2 pretty quiet text null \
        no-messages no-config version help",
};
/// git takes the values of its short flags in more than one way, so here none swallows the next word.
pub(super) const GIT: Flags = Flags {
    short: "0123456789abcdDeEfFgilmopPqRstvwWzB::C::G::L::M::n::S::u::U::",
    long: "short branch porcelain? long verbose untracked-files? ignored? show-stash ahead-behind \
        no-ahead-behind column? no-column patch no-patch raw stat? shortstat numstat dirstat? \
        summary compact-summary name-only name-status oneline graph no-graph decorate? \
        no-decorate pretty? format? abbrev-commit no-abbrev-commit abbrev? no-abbrev date? \
        relative-date author? committer? grep? all-match invert-grep regexp-ignore-case \
        extended-regexp fixed-strings perl-regexp since? until? after? before? max-count? skip? \
        reverse merges no-merges first-parent follow full-history full-diff \
        simplify-by-decoration ancestry-path? all branches? tags? remotes? glob? exclude? not \
        cherry cherry-pick cherry-mark left-right left-only right-only topo-order date-order \
        author-date-order parents children boundary source merge-base cached staged cc \
        diff-merges? unified? function-context inter-hunk-context? minimal patience histogram \
        diff-algorithm? color? no-color color-words? word-diff? word-diff-regex? color-moved? \
        ignore-all-space ignore-space-change ignore-space-at-eol ignore-blank-lines \
        ignore-cr-at-eol ignore-submodules? submodule? find-renames? find-copies? \
        find-copies-harder diff-filter? pickaxe-all pickaxe-regex full-index binary text check \
        exit-code quiet relative? no-relative renames no-renames no-prefix no-ext-diff \
        no-textconv walk-reflogs no-walk? no-notes root line-porcelain incremental show-name \
        show-number show-email show-stats verify short? abbrev-ref? symbolic symbolic-full-name \
        show-toplevel show-prefix show-cdup show-superproject-working-tree git-dir \
        git-common-dir absolute-git-dir is-inside-work-tree is-inside-git-dir is-bare-repository \
        is-shallow-repository path-format? deleted others modified stage unmerged directory \
        no-empty-directory exclude-standard error-unmatch full-name deduplicate eol \
        recurse-submodules",
};
const GIT_BRANCH: Flags = Flags {
    short: "aivr",
    long: "all remotes list verbose show-current contains? no-contains? merged? no-merged? \
        points-at? sort? format? abbrev? no-abbrev color? no-color column? no-column ignore-case",
};
const FIND: &str = "H L P E a amin and anewer atime cmin cnewer ctime daystart depth empty \
    executable false follow gid group ilname iname inum ipath iregex iwholename links lname ls \
    maxdepth mindepth mmin mount mtime name newer newermt nogroup not nouser o or path perm print \
    print0 printf prune quit readable regex regextype samefile size true type uid user wholename \
    writable xdev xtype";

#[derive(Default)]
pub(super) struct Words<'a> {
    /// Each with its value, which is empty when it has none.
    pub flags: Vec<(&'a str, &'a str)>,
    pub operands: Vec<&'a str>,
    /// Flags that are not on the list.
    pub unknown: Vec<&'a str>,
}

impl Flags {
    pub(super) fn read<'a>(&self, args: impl IntoIterator<Item = &'a String>) -> Words<'a> {
        let mut out = Words::default();
        let mut args = args.into_iter().map(String::as_str);
        while let Some(word) = args.next() {
            if word == "--" {
                out.operands.extend(args.by_ref());
            } else if let Some(long) = word.strip_prefix("--") {
                let (name, glued) = match long.split_once('=') {
                    Some((name, value)) => (name, Some(value)),
                    None => (long, None),
                };
                let mut known = self.long.split_whitespace();
                let exact = known
                    .clone()
                    .find(|flag| flag.trim_end_matches(['=', '?']) == name);
                if exact.is_none() {
                    out.unknown.push(word);
                }
                // A shortened one is not on the list, but this is what it means.
                let Some(flag) = exact.or_else(|| known.find(|flag| flag.starts_with(name))) else {
                    continue;
                };
                let name = flag.trim_end_matches(['=', '?']);
                let value = match glued {
                    None if flag.ends_with('=') => out.value(name, args.next()),
                    glued => glued.unwrap_or_default(),
                };
                out.flags.push((name, value));
            } else if word.len() > 1 && word.starts_with('-') {
                let mut rest = &word[1..];
                while let Some(letter) = rest.chars().next() {
                    let (name, after) = rest.split_at(letter.len_utf8());
                    let known = self.short.split_once(letter).filter(|_| letter != ':');
                    let Some((_, takes)) = known else {
                        out.unknown.push(word);
                        break;
                    };
                    if !takes.starts_with(':') {
                        out.flags.push((name, ""));
                        rest = after;
                        continue;
                    }
                    let value = if after.is_empty() && !takes.starts_with("::") {
                        out.value(name, args.next())
                    } else {
                        after
                    };
                    out.flags.push((name, value));
                    break;
                }
            } else {
                out.operands.push(word);
            }
        }
        out
    }
}

impl<'a> Words<'a> {
    /// The next word as the value of a flag. One that looks like a flag may be one: not every
    /// system gives this flag a value. A pattern always is one.
    fn value(&mut self, name: &str, word: Option<&'a str>) -> &'a str {
        let word = word.unwrap_or_default();
        if word.starts_with('-') && !["e", "regexp"].contains(&name) {
            self.unknown.push(word);
        }
        word
    }

    pub(super) fn values<'b>(&'b self, names: &'b [&str]) -> impl Iterator<Item = &'a str> + 'b {
        let named = self.flags.iter().filter(|(name, _)| names.contains(name));
        named.map(|(_, value)| *value)
    }

    fn has(&self, names: &[&str]) -> bool {
        self.values(names).next().is_some()
    }

    /// What `grep` or `rg` searches: the operands without the pattern.
    fn searched(&self) -> &[&'a str] {
        let pattern = !self.has(&["e", "regexp", "f", "file", "files"]);
        self.operands
            .get(usize::from(pattern)..)
            .unwrap_or_default()
    }
}

/// The words of a `grep` or `rg` command that name a file to read.
pub(super) fn searched<'a>(program: &str, args: &'a [String]) -> Vec<&'a str> {
    let words = if program == "rg" { &RG } else { &GREP }.read(args);
    let mut files = words.searched().to_vec();
    // An `--include` names what it is after.
    files.extend(words.values(&["f", "file", "include"]));
    files.extend(words.unknown);
    files
}

/// True only for commands that certainly change nothing and name nothing outside the workspace.
/// Whether they find something there that is not for them is up to `find`.
pub(super) fn is_read_only(command: &str, base: &Path, ws: &Workspace) -> bool {
    let parsed = shell::parse(command);
    !parsed.opaque
        && !parsed.segments.is_empty()
        && parsed
            .segments
            .iter()
            .all(|s| segment_read_only(s, base, ws))
}

pub(super) fn segment_read_only(segment: &Segment, base: &Path, ws: &Workspace) -> bool {
    let outside = |file: &String| file != "/dev/null" && !stays_inside(file, base, ws);
    if !segment.globs.is_empty()
        || segment.writes.iter().any(|w| w != "/dev/null")
        || segment.reads.iter().any(outside)
    {
        return false;
    }
    let Some((program, args)) = segment.words.split_first() else {
        return false;
    };
    let known = |flags: &Flags| flags.read(args).unknown.is_empty();
    let safe = match program.as_str() {
        "ls" | "cat" | "head" | "tail" | "wc" | "pwd" | "echo" | "which" | "stat" | "du"
        | "cut" | "true" => true,
        "sort" => known(&SORT),
        "file" => known(&FILE),
        "tree" => known(&TREE),
        "grep" => known(&GREP),
        "rg" => known(&RG),
        // The second one is written to.
        "uniq" => known(&UNIQ) && UNIQ.read(args).operands.len() <= 1,
        // Of two folders it compares all files.
        "diff" => {
            let words = DIFF.read(args);
            let folder = |word: &&str| shell::place(base, word).is_dir();
            words.unknown.is_empty() && !words.operands.iter().any(folder)
        }
        "find" => args.iter().filter_map(|a| a.strip_prefix('-')).all(|flag| {
            flag.starts_with(|c: char| c.is_ascii_digit())
                || FIND.split_whitespace().any(|known| known == flag)
        }),
        "sed" => prints_lines(args),
        "git" => git_read_only(args, base),
        _ => false,
    };
    let filter = |arg: &str| {
        ["--exclude", "--include", "--glob"]
            .iter()
            .any(|f| arg.starts_with(f))
    };
    let inside = |arg: &String| match program.as_str() {
        // `rev:path` names a path too.
        "git" => arg.split(':').all(|part| stays_inside(part, base, ws)),
        "grep" | "rg" if filter(arg) => true,
        _ => stays_inside(arg, base, ws),
    };
    safe && (program == "echo" || args.iter().all(inside))
}

/// `sed -n 1,20p`: line numbers, and commands that print lines or leave them out.
fn prints_lines(args: &[String]) -> bool {
    let (flags, words): (Vec<&String>, Vec<&String>) =
        args.iter().partition(|a| a.starts_with('-'));
    flags
        .iter()
        .all(|flag| ["-n", "--quiet", "--silent"].contains(&flag.as_str()))
        && words.first().is_some_and(|script| {
            script
                .chars()
                .all(|c| c.is_ascii_digit() || " ,;$+~!pdq=".contains(c))
        })
}

fn git_read_only(args: &[String], base: &Path) -> bool {
    let args = match args {
        [first, rest @ ..] if first == "--no-pager" => rest,
        _ => args,
    };
    let Some((sub, args)) = args.split_first() else {
        return false;
    };
    let flags = match sub.as_str() {
        "status" | "diff" | "log" | "show" | "blame" | "rev-parse" | "ls-files" => &GIT,
        "branch" => &GIT_BRANCH,
        _ => return false,
    };
    // A flag can take even `--` for its value, so what comes after it may still be a flag.
    let words = flags.read(args.iter().filter(|a| *a != "--"));
    let lists = [
        "list",
        "contains",
        "no-contains",
        "merged",
        "no-merged",
        "points-at",
    ];
    words.unknown.is_empty()
        && match sub.as_str() {
            // A name alone makes a new branch.
            "branch" => words.operands.is_empty() || words.has(&lists),
            "diff" => !compares_files(&words.operands, base),
            _ => true,
        }
}

/// Outside of its repository `git diff a b` compares any two files or folders.
fn compares_files(operands: &[&str], base: &Path) -> bool {
    let top = base.ancestors().find(|dir| is_repository(dir));
    operands.iter().any(|word| {
        real_path(shell::place(base, word))
            .is_ok_and(|path| !top.is_some_and(|top| path.starts_with(top)))
    })
}

fn stays_inside(arg: &str, base: &Path, ws: &Workspace) -> bool {
    let value = match arg.strip_prefix('-') {
        None => arg,
        Some(_) => match arg.split_once('=') {
            Some((_, value)) => value,
            // A path glued to a short flag cannot be told apart, so refuse it.
            None => return !arg.contains(['/', '~']) && !arg.contains(".."),
        },
    };
    let path = ws.place(shell::place(base, value));
    !value.starts_with('~') && ws.has(&path) && !is_secret(&ws.relative(&path))
}

/// Whether the shell certainly is in the last folder that `cd` named: no command before this one ran
/// in a subshell, was skipped, or belongs to an `if` or a loop.
fn has_moved(before: &[Segment], this: &Segment) -> bool {
    let links = || before.iter().skip(1).chain([this]).map(|s| s.link);
    let plain = |segment: &Segment| {
        let words = segment.words.as_slice();
        unwrap(words).len() == words.len()
            && match words {
                [cd, dir] if cd == "cd" => !dir.starts_with('-') && !dir.contains(".."),
                [first, ..] => !["cd", "pushd", "popd"].contains(&first.as_str()),
                [] => true,
            }
    };
    (links().all(|l| l == Link::And) || links().all(|l| l == Link::Next))
        && before.iter().all(plain)
}

/// Shows `see` each file that the command reads without naming it, because it has a `*` in it, searches
/// folders or asks git, until `see` returns false. The reason when some of them cannot be told.
pub(super) fn find(
    command: &str,
    base: &Path,
    see: &mut dyn FnMut(PathBuf) -> bool,
) -> Result<(), &'static str> {
    let mut segments = Vec::new();
    let clear = shell::all_segments(command, 0, &mut segments);
    let mut left = MAX_FOUND;
    for (at, (segment, places)) in shell::places(&segments, base).into_iter().enumerate() {
        let words = unwrap(&segment.words);
        let Some((name, args)) = words.split_first() else {
            continue;
        };
        let program = program(name);
        let bare = words.len() == segment.words.len();
        let search: Option<Reader> = match program.as_str() {
            "grep" | "egrep" | "fgrep" => Some(grep),
            "rg" => Some(rg),
            "git" => None,
            _ if segment.globs.is_empty() => continue,
            _ => None,
        };
        let last = places
            .last()
            .filter(|dir| dir.is_dir() && clear && has_moved(&segments[..at], segment));
        for place in last.map_or(&places[..], std::slice::from_ref) {
            let first = segment.words.len() - args.len();
            let (args, inputs) = arguments(segment, first, place, &mut left)?;
            if !segment.globs.is_empty() {
                let files = match (program.as_str(), search) {
                    // They print the names only.
                    ("echo" | "printf", _) => Vec::new(),
                    (_, Some(_)) => searched(&program, &args),
                    _ => args.iter().map(String::as_str).collect(),
                };
                let mut files = files.into_iter().chain(inputs.iter().map(String::as_str));
                if !files.all(|file| see_named(&shell::place(place, file), see)) {
                    return Ok(());
                }
            }
            match search {
                // It reads the pipe instead.
                Some(_)
                    if program == "rg"
                        && segment.link == Link::Pipe
                        && bare
                        && !segment.own_input
                        && RG.read(&args).searched().is_empty() => {}
                Some(search) => search(&args, place).ok_or(UNKNOWN)?.run(&mut left, see)?,
                None if program == "git" => {
                    let _ = git_files::printed(&args, place)?.into_iter().all(&mut *see);
                }
                None => {}
            }
        }
    }
    Ok(())
}

/// The first private file that a `git add` in the command would record.
pub(super) fn recorded(command: &str, base: &Path) -> Result<Option<PathBuf>, &'static str> {
    let mut segments = Vec::new();
    shell::all_segments(command, 0, &mut segments);
    let mut left = MAX_FOUND;
    for (segment, places) in shell::places(&segments, base) {
        let words = unwrap(&segment.words);
        let Some((name, args)) = words.split_first() else {
            continue;
        };
        if program(name) != "git" {
            continue;
        }
        let first = segment.words.len() - args.len();
        // After a `cd` it runs in the last one. The others are for when that failed.
        for place in places.iter().rev().filter(|place| place.is_dir()) {
            let (args, _) = arguments(segment, first, place, &mut left)?;
            let found = git_files::records(&args, &git_files::place(&args, place))?;
            if found.is_some() {
                return Ok(found);
            }
        }
    }
    Ok(None)
}

/// Shows `see` each file below a folder whose name fits one of the patterns, until `see` returns false.
/// They are read generously, because another program searches there and may take them in its own way.
pub(super) fn below(
    folder: &Path,
    only: &[String],
    ws: &Workspace,
    see: &mut dyn FnMut(PathBuf) -> bool,
) -> Result<(), &'static str> {
    let wanted = only.iter().filter(|pattern| !pattern.starts_with('!'));
    let wanted: Result<Vec<_>, _> = wanted
        .flat_map(|pattern| [pattern.clone(), literal_brackets(pattern)])
        .map(|pattern| GlobBuilder::new(pattern.trim_start_matches('/')).build())
        .map(|glob| glob.map(|glob| glob.compile_matcher()))
        .collect();
    // One that cannot be read here may stand for anything.
    let wanted = wanted.unwrap_or_default();
    let mut walk = WalkBuilder::new(folder);
    walk.standard_filters(false)
        .filter_entry(|entry| entry.file_name() != ".git");
    for (seen, entry) in walk.build().flatten().enumerate() {
        if seen == MAX_FOUND {
            return Err(TOO_MANY);
        }
        let path = entry.path();
        let name = Path::new(entry.file_name());
        let names = [
            path.strip_prefix(folder).unwrap_or(path),
            &ws.relative(path),
            name,
        ];
        let fits = |glob: &GlobMatcher| names.iter().any(|name| glob.is_match(name));
        if !entry.file_type().is_some_and(|kind| kind.is_dir())
            && (wanted.is_empty() || wanted.iter().any(fits))
            && !see(path.to_path_buf())
        {
            break;
        }
    }
    Ok(())
}

/// Shows `see` a file under the name it has here and where a link leads, or what is in a folder.
fn see_named(path: &Path, see: &mut dyn FnMut(PathBuf) -> bool) -> bool {
    let real = real_path(path).ok();
    let mut names = [Some(path.to_path_buf()), real].into_iter().flatten();
    names.all(|path| (!path.is_dir() || see(path.join("*"))) && see(path))
}

/// The arguments from the word `first` on as the program gets them, and the files with a `*` in their name
/// that it gets for its input.
pub(super) fn arguments(
    segment: &Segment,
    first: usize,
    place: &Path,
    left: &mut usize,
) -> Result<(Vec<String>, Vec<String>), &'static str> {
    let words = segment.words[first..].iter();
    let mut args: Vec<Vec<String>> = words.map(|word| vec![word.clone()]).collect();
    let mut inputs = Vec::new();
    // Newer versions of bash leave these out, and then the word stays as it is.
    let dots = |path: &String| path.split('/').any(|part| part == "." || part == "..");
    for (at, pattern) in &segment.globs {
        let at = at.map(|at| at.checked_sub(first));
        if at == Some(None) {
            continue;
        }
        let fitting = expand(pattern, place, left)?;
        match at.flatten() {
            Some(at) if !fitting.iter().all(dots) => args[at] = fitting,
            Some(at) => args[at].extend(fitting),
            None => inputs.extend(fitting),
        }
    }
    Ok((args.concat(), inputs))
}

/// The paths that bash puts in place of a word from `Segment::globs`. Without any it leaves the word.
fn expand(pattern: &str, place: &Path, left: &mut usize) -> Result<Vec<String>, &'static str> {
    if pattern.starts_with('~') {
        return Err(UNKNOWN);
    }
    let mut found = vec![String::new()];
    for (at, part) in pattern.split('/').enumerate() {
        let starts = found.iter().map(|start| match at {
            0 => String::new(),
            _ => format!("{start}/"),
        });
        if let Some(name) = plain_name(part) {
            found = starts.map(|start| start + &name).collect();
            continue;
        }
        let glob = name_glob(part).ok_or(UNKNOWN)?;
        let hidden = part.starts_with('.') || part.starts_with("\\.");
        let mut next = Vec::new();
        for start in starts {
            let folder = shell::place(place, if start.is_empty() { "." } else { &start });
            if elsewhere(&folder, place).is_some() {
                return Err(ELSEWHERE);
            }
            let Ok(entries) = std::fs::read_dir(folder) else {
                continue;
            };
            let names = entries.flatten().map(|entry| entry.file_name());
            for name in names.chain([".".into(), "..".into()]) {
                *left = left.checked_sub(1).ok_or(TOO_MANY)?;
                let shown = name.to_string_lossy();
                if glob.is_match(&shown) && (hidden || !shown.starts_with('.')) {
                    next.push(start.clone() + name.to_str().ok_or(UNKNOWN)?);
                }
            }
        }
        found = next;
    }
    let paths = || found.iter().map(|path| shell::place(place, path));
    if paths().any(|path| elsewhere(&path, place).is_some()) {
        return Err(ELSEWHERE);
    }
    found.retain(|path| shell::place(place, path).symlink_metadata().is_ok());
    Ok(found)
}

/// A part of such a word that stands for itself.
fn plain_name(part: &str) -> Option<String> {
    let mut name = String::new();
    let mut chars = part.chars();
    while let Some(c) = chars.next() {
        match c {
            '*' | '?' => return None,
            '[' if chars.as_str().contains(']') => return None,
            '\\' => name.extend(chars.next()),
            c => name.push(c),
        }
    }
    Some(name)
}

/// `*`, `?` and `[ ]` for a file name, as bash and `grep` read them: `{a,b}` means nothing to them.
/// `None` for what cannot be read here.
fn name_glob(text: &str) -> Option<Regex> {
    let mut regex = String::from("(?s)^");
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' => regex.push_str(".*"),
            '?' => regex.push('.'),
            '[' => {
                let not = chars.next_if(|c| "!^".contains(*c)).is_some();
                regex.push_str(if not { "[^" } else { "[" });
                let mut first = true;
                loop {
                    match (chars.next()?, chars.peek()) {
                        (']', _) if !first => break,
                        // `[[:alpha:]]`
                        ('[', Some(':' | '.' | '=')) => return None,
                        ('-', Some(next)) if !first && *next != ']' => regex.push('-'),
                        ('\\', _) => regex.push_str(&escaped(chars.next()?)),
                        (c, _) => regex.push_str(&escaped(c)),
                    }
                    first = false;
                }
                regex.push(']');
            }
            '\\' => regex.push_str(&escaped(chars.next()?)),
            c => regex.push_str(&escaped(c)),
        }
    }
    regex.push('$');
    Regex::new(&regex).ok()
}

fn escaped(c: char) -> String {
    regex::escape(c.encode_utf8(&mut [0; 4]))
}

/// Works out what the arguments of a program make it search in a folder.
type Reader = fn(&[String], &Path) -> Option<Search>;

struct Search {
    walks: Vec<WalkBuilder>,
    /// It goes where links lead.
    follows: bool,
    /// By the name of the file.
    reads: Box<dyn Fn(&Path) -> bool>,
}

impl Search {
    fn run(
        self,
        left: &mut usize,
        see: &mut dyn FnMut(PathBuf) -> bool,
    ) -> Result<(), &'static str> {
        for entry in self.walks.iter().flat_map(WalkBuilder::build).flatten() {
            let Some(kind) = entry.file_type() else {
                continue;
            };
            *left = left.saturating_sub(1);
            if *left == 0 || (self.follows && kind.is_symlink()) {
                return Err(TOO_MANY);
            }
            if kind.is_file()
                && (self.reads)(Path::new(entry.file_name()))
                && !see(entry.into_path())
            {
                break;
            }
        }
        Ok(())
    }
}

/// One walk for each folder that is searched. A file has been judged by its name.
fn walks(words: &Words, place: &Path) -> Vec<WalkBuilder> {
    let named = words.searched();
    let named = if named.is_empty() { &["."][..] } else { named };
    let folders = named.iter().filter_map(|word| {
        let folder = real_path(shell::place(place, word)).ok()?;
        folder.is_dir().then_some(folder)
    });
    folders.map(WalkBuilder::new).collect()
}

/// `None` when it cannot be told what the command reads.
fn grep(args: &[String], place: &Path) -> Option<Search> {
    let words = GREP.read(args);
    let follows = words.has(&["R", "dereference-recursive"]);
    let folders = follows
        || words.has(&["r", "recursive"])
        || words.values(&["d", "directories"]).any(|v| v == "recurse");
    let globs = |names: &[&str]| -> Option<Vec<_>> { words.values(names).map(name_glob).collect() };
    let left_out = globs(&["exclude-dir"])?;
    let mut walks = if folders {
        walks(&words, place)
    } else {
        Vec::new()
    };
    for walk in &mut walks {
        let left_out = left_out.clone();
        walk.standard_filters(false).filter_entry(move |entry| {
            entry.depth() == 0
                || !entry.file_type().is_some_and(|kind| kind.is_dir())
                || !left_out
                    .iter()
                    .any(|glob| glob.is_match(&entry.file_name().to_string_lossy()))
        });
    }
    // The last one that fits decides. Without any, a file counts unless the first is an `--include`.
    let mut chosen = Vec::new();
    for (name, value) in &words.flags {
        if ["include", "exclude"].contains(name) {
            chosen.push((*name == "include", name_glob(value)?));
        }
    }
    let reads = move |name: &Path| {
        let name = name.to_string_lossy();
        let last = chosen.iter().rev().find(|(_, glob)| glob.is_match(&name));
        last.map_or_else(
            || !chosen.first().is_some_and(|(include, _)| *include),
            |(include, _)| *include,
        )
    };
    Some(Search {
        walks,
        follows,
        reads: Box::new(reads),
    })
}

/// The same library that `rg` is made of, set up as `rg` does it.
fn rg(args: &[String], place: &Path) -> Option<Search> {
    let words = RG.read(args);
    let only_names = words.has(&["files", "type-list", "V", "version", "h", "help"]);
    let unrestricted = words.values(&["u", "unrestricted"]).count();
    let everything = unrestricted > 0 || words.has(&["no-ignore", "no-ignore-vcs"]);
    let hidden = unrestricted > 1 || words.has(&[".", "hidden"]);
    let mut globs = OverrideBuilder::new(place);
    for glob in words.values(&["g", "glob"]) {
        globs.add(glob).ok()?;
    }
    let mut types = TypesBuilder::new();
    types.add_defaults();
    for name in words.values(&["t", "type"]) {
        types.select(name);
    }
    for name in words.values(&["T", "type-not"]) {
        types.negate(name);
    }
    let (globs, types) = (globs.build().ok()?, types.build().ok()?);
    let mut walks = if only_names {
        Vec::new()
    } else {
        walks(&words, place)
    };
    for walk in &mut walks {
        walk.standard_filters(!everything)
            .hidden(!hidden)
            .overrides(globs.clone())
            .types(types.clone());
        if !everything {
            walk.add_custom_ignore_filename(".rgignore");
        }
    }
    Some(Search {
        walks,
        follows: words.has(&["L", "follow"]),
        reads: Box::new(|_| true),
    })
}
