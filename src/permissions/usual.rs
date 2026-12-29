//! What a rule with a star covers. `cargo test*` is meant for the tests of this project however they are
//! called, and not for `cargo test --config` with a program of its own. So after a command known here the
//! star stands for the options below, and any other option is a question.

use std::path::{Path, PathBuf};

use super::reads::Flags;
use super::shell::{self, Segment};
use super::{is_protected, trust, wildcard, word_paths};
use crate::workspace::Workspace;

/// How the words after the command are read.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// As paths, which stay in the project and away from what starts programs.
    Build,
    /// The same, with options that have one dash or two.
    Go,
    /// As paths that are only recorded.
    Record,
    /// As targets: every word is one more, and `X=y` changes what it runs.
    Make,
}

struct Tool {
    kind: Kind,
    /// The commands, without what may follow.
    commands: &'static [&'static str],
    /// The options that do no more than the command itself. Left out are those that name a program or a
    /// file that names one, another project, or a way around a check.
    options: Flags,
    /// The ones whose value is a text and no path.
    texts: &'static [&'static str],
}

const CARGO: Tool = Tool {
    kind: Kind::Build,
    commands: &[
        "cargo test",
        "cargo build",
        "cargo check",
        "cargo clippy",
        "cargo fmt",
        "cargo doc",
        "cargo bench",
    ],
    options: Flags {
        short: "vqhrj:p:F:",
        long: "verbose quiet help version release all workspace package= exclude= lib bin? bins \
            example? examples test? tests bench? benches all-targets doc features= all-features \
            no-default-features profile= target= target-dir= jobs= keep-going locked offline frozen \
            no-run no-fail-fast no-deps document-private-items open check message-format= color= \
            timings? ignore-rust-version future-incompat-report",
    },
    texts: &[],
};
const GO: Tool = Tool {
    kind: Kind::Go,
    commands: &["go test", "go build", "go vet"],
    options: Flags {
        short: "",
        long: "a c i n v x json race msan asan cover covermode= coverpkg= coverprofile= count= run= \
            skip= bench= benchtime= benchmem cpu= parallel= p= short timeout= failfast list= shuffle= \
            fullpath tags= trimpath mod= buildvcs= buildmode= work vet= o=",
    },
    texts: &["run", "skip", "bench", "list"],
};
/// npm reads an option as its own also after the name of the script. After `--` it is the script's.
const NPM: Tool = Tool {
    kind: Kind::Build,
    commands: &["npm test", "pnpm test", "yarn test", "bun test"],
    options: Flags {
        short: "shvuw:t:F:",
        long: "silent verbose quiet help version if-present workspace= workspaces \
            include-workspace-root filter= recursive parallel stream loglevel= color? no-color colors? \
            json watch? watchAll? no-watch run ci coverage? bail? runInBand maxWorkers= \
            passWithNoTests testNamePattern= testPathPattern= testPathPatterns= testTimeout= timeout= \
            update updateSnapshot update-snapshots reporter= reporters= grep= project= headed? ui? \
            workers= retries= shard= max-failures= last-failed only todo rerun-each= no-cache",
    },
    texts: &["t", "testNamePattern", "grep"],
};
const PYTEST: Tool = Tool {
    kind: Kind::Build,
    commands: &["pytest", "python -m pytest", "uv run pytest"],
    options: Flags {
        short: "vqsxlhk:m:n:r:",
        long: "verbose quiet help version exitfirst maxfail= lf last-failed ff failed-first nf new-first \
            sw stepwise sw-skip stepwise-skip tb= durations= durations-min= co collect-only no-header \
            no-summary cov? cov-report= cov-branch no-cov cov-fail-under= timeout= numprocesses= dist= \
            color= capture= showlocals strict-markers strict-config runxfail disable-warnings \
            disable-pytest-warnings cache-clear ignore= ignore-glob= deselect= junitxml= junit-xml= \
            snapshot-update full-trace setup-show fixtures markers reruns= reruns-delay= \
            randomly-seed= benchmark-only benchmark-skip",
    },
    texts: &["k", "m"],
};
const GIT: Tool = Tool {
    kind: Kind::Record,
    commands: &["git add", "git commit"],
    options: Flags {
        short: "AuvqasoiNm:C:S::",
        long: "all update verbose quiet intent-to-add no-all ignore-removal refresh ignore-errors \
            renormalize sparse dry-run message= amend no-edit allow-empty allow-empty-message \
            signoff no-signoff author= date= trailer= fixup= squash= reuse-message= reset-author only \
            include short long porcelain status no-status gpg-sign? no-gpg-sign cleanup=",
    },
    texts: &["m", "message", "author", "date", "trailer"],
};
const GH: Tool = Tool {
    kind: Kind::Build,
    commands: &[
        "gh pr view",
        "gh pr list",
        "gh pr diff",
        "gh pr checks",
        "gh issue view",
        "gh issue list",
        "gh run view",
        "gh run list",
    ],
    options: Flags {
        short: "cdvwq:t:L:s:l:a:A:B:H:S:j:b:u:e:",
        long: "comments web json= jq= template= limit= state= label= author= assignee= app= base= head= \
            search= draft? milestone= mention= patch name-only color= exclude= watch interval= \
            required fail-fast log log-failed job= attempt= verbose exit-status branch= commit= \
            created= event= status= user= workflow= all",
    },
    texts: &["q", "jq", "t", "template", "S", "search"],
};
const TOOLS: [&Tool; 6] = [&CARGO, &GO, &NPM, &PYTEST, &GIT, &GH];

/// What builds and tests a project under these names does not publish it.
pub(crate) const SCRIPTS: [&str; 8] = [
    "build",
    "test",
    "lint",
    "check",
    "typecheck",
    "type-check",
    "format",
    "fmt",
];
/// Only with `SCRIPTS`.
const MAKE: Tool = Tool {
    kind: Kind::Make,
    commands: &[],
    options: Flags {
        short: "BiknsSqj::l::O::",
        long: "jobs? keep-going silent quiet just-print dry-run always-make no-print-directory \
            output-sync? trace",
    },
    texts: &[],
};

/// Who runs the scripts that `package.json` names.
const RUNNERS: [&str; 4] = ["npm", "pnpm", "yarn", "bun"];

/// The words of a rule before its star, when what follows them is known here.
fn known(start: &str) -> Option<(&'static Tool, Vec<&str>)> {
    let words: Vec<&str> = start.split(' ').collect();
    let tool = match words[..] {
        [runner, "run", script] if RUNNERS.contains(&runner) && !script.is_empty() => &NPM,
        ["make", target] if SCRIPTS.contains(&target) => &MAKE,
        _ => TOOLS.into_iter().find(|t| t.commands.contains(&start))?,
    };
    Some((tool, words))
}

/// Whether the star of this rule stands for the usual options, and not for anything.
pub(crate) fn covers_usual(pattern: &str) -> bool {
    let start = pattern.strip_suffix('*').map(str::trim_end);
    start.and_then(known).is_some()
}

/// Whether an allow rule covers this part of a command, which may run in one of these places.
pub(super) fn covers(pattern: &str, part: &Segment, places: &[PathBuf], ws: &Workspace) -> bool {
    if !wildcard(pattern, &part.words.join(" ")) {
        return false;
    }
    let Some(start) = pattern.strip_suffix('*') else {
        return true;
    };
    let Some((tool, words)) = known(start.trim_end()) else {
        return true;
    };
    // `npm run test*` is also `npm run test:unit`, and `cargo test*` is no `cargo testx`.
    let open = !start.ends_with(' ') && !tool.commands.contains(&start);
    let same = |(at, word): (usize, &&str)| match part.words.get(at) {
        Some(have) if open && at + 1 == words.len() => have.starts_with(word),
        Some(have) => have == word,
        None => false,
    };
    words.iter().enumerate().all(same) && is_usual(tool, part, words.len(), places, ws)
}

/// The start of the command that "always" is for, when all that follows is usual.
pub(super) fn start_of(part: &Segment, places: &[PathBuf], ws: &Workspace) -> Option<&'static str> {
    let starts = |command: &&&str| {
        let mut words = part.words.iter();
        command
            .split(' ')
            .all(|word| words.next().is_some_and(|have| have == word))
    };
    let mut tools = TOOLS.into_iter();
    let (tool, command) =
        tools.find_map(|tool| Some((tool, *tool.commands.iter().find(starts)?)))?;
    is_usual(tool, part, command.split(' ').count(), places, ws).then_some(command)
}

/// The same for a script of the project: `npm run build`.
pub(super) fn is_usual_script(part: &Segment, places: &[PathBuf], ws: &Workspace) -> bool {
    is_usual(&NPM, part, 3, places, ws)
}

fn is_usual(tool: &Tool, part: &Segment, from: usize, places: &[PathBuf], ws: &Workspace) -> bool {
    let only_records = tool.kind == Kind::Record;
    // A file can be called like an option. Git only knows harmless ones.
    let hides_option =
        |(at, glob): &(Option<usize>, String)| at.is_some() && glob.starts_with(['*', '?', '[']);
    if !only_records && part.globs.iter().any(hides_option) {
        return false;
    }
    let mut args = part.words.get(from..).unwrap_or_default().to_vec();
    if tool.kind == Kind::Go {
        args.iter_mut().for_each(|word| *word = two_dashes(word));
    }
    let words = tool.options.read(&args);
    if !words.unknown.is_empty() {
        return false;
    }
    if tool.kind == Kind::Make {
        let is_number = |word: &str| word.chars().all(|c| c.is_ascii_digit());
        let mut targets = words.operands.iter();
        return targets.all(|word| SCRIPTS.contains(word) || is_number(word));
    }
    let values = words
        .flags
        .iter()
        .filter(|(name, _)| !tool.texts.contains(name))
        .map(|(_, value)| *value);
    let mut named = values
        .chain(words.operands.iter().copied())
        .flat_map(word_paths);
    named.all(|path| {
        // `./...` is go's word for all that is below.
        let path = path.strip_suffix("...").unwrap_or(path);
        let mut paths = places.iter().map(|place| shell::place(place, path));
        path == "/dev/null" || paths.all(|path| is_ordinary(&path, only_records, ws))
    })
}

fn two_dashes(word: &str) -> String {
    match word.trim_start_matches('-') {
        // All after it is for the test itself.
        "args" => "--".into(),
        name if word.starts_with('-') && !name.is_empty() => format!("--{name}"),
        _ => word.into(),
    }
}

/// In the project, and nothing that starts programs: a build can write where its option says.
fn is_ordinary(path: &Path, only_records: bool, ws: &Workspace) -> bool {
    ws.has(path)
        && (only_records || !(is_protected(&ws.relative(path)) || trust::starts_programs(path, ws)))
}
