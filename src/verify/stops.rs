//! What kept a run of a check from looking at everything. What a later run finds there may have been
//! wrong all the time.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::Rung;
use super::findings::{NOT_FORMATTED, Seen, clean, is_file, pattern, plain};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(super) enum Stop {
    /// Nobody knows how far it came with these failures.
    All(BTreeSet<String>),
    /// The tests in this file could not be loaded, or the file could not be parsed.
    File(String),
    /// Cargo runs one target after the other, up to the first with a failed test.
    Target(String),
    /// A compiler looks for the errors of a later stage when there are none of an earlier one. Without
    /// a part of the project it is all of it.
    Stage {
        reached: Stage,
        part: Option<String>,
    },
    /// What is built after this part of the project, which has an error.
    Part(String),
    /// The programs of a package, because its library has an error.
    Library,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(super) enum Stage {
    Syntax,
    Names,
    Types,
    Borrows,
    Lints,
}

// A run that ended before its last test: pytest, Go, and a program of tests that died.
pattern!(
    ENDED,
    r"^(?:!+ (?:Interrupted|stopping after|_pytest\.outcomes\.Exit).*|panic: .*|FAIL\s+\S+ \[(?:build|setup) failed\]|.*process didn't exit successfully: .*\(signal: .*|too many errors|.*: too many errors.*|make(?:\[\d+\])?: \*\*\* .*|Bail out!.*)$"
);
pattern!(LIBRARY, r"^error: could not compile `[^`]+` \(lib\)");
pattern!(TARGET, r"^error: test failed, to rerun pass `(.+)`");
// Vitest: ` FAIL  src/a.test.ts [ src/a.test.ts ]`.
pattern!(
    FILE_ALONE,
    r"^\s*FAIL\s+(?:\|[^|]+\|\s+)?(?P<file>\S+) \[ .+ \]$"
);
// Jest, above the reason why it could not load a file.
pattern!(
    SUITE,
    r"^\s*FAIL\s+(?:\S+ )?(?P<file>\S+)(?: \([\d.]+ m?s\))?$"
);
pattern!(NOT_LOADED, r"^\s*● Test suite failed to run$");
// unittest: `ERROR: tests.test_a (unittest.loader._FailedTest.tests.test_a)`.
pattern!(
    MODULE,
    r"^(?P<module>[\w.]+) \(unittest\.loader\._FailedTest"
);
pattern!(OF_MODULE, r"\((?P<path>\w+(?:\.\w+)+)\)$");
pattern!(
    UNPARSED,
    r"^(?:error\s+)?(?:Parsing error|(?:E999 )?SyntaxError|E999|invalid-syntax)\b"
);
pattern!(RUST_CODE, r"^error\[E(?P<code>\d{4})\]");
pattern!(TSC_CODE, r"^error TS(?P<code>\d+):");
// Rust gives these no number, and none to what a lint says either.
pattern!(
    RUST_SYNTAX,
    r"(?i)^error: (?:.*\b(?:un)?expected\b|.*\bun(?:closed|terminated|known start)\b|mismatched closing|missing|cannot find|no rules expected|invalid|incorrect|environment variable)"
);
pattern!(
    PASSED,
    r"^(?:test (?P<cargo>.+?) \.\.\. ok|\s*[✔✓√] (?P<marked>.+?)(?: \(?[\d.]+\s?m?s\)?)?|\s*--- PASS: (?P<go>\S+).*|\s*ok \d+ - (?P<tap>.+?)|(?P<pytest>\S+\.py::.+?) PASSED.*|(?P<unittest>\w+ \([\w.]+\)) \.\.\. ok)$"
);

/// What stopped the run that said `lines`. `is_chain` says that more commands may follow the one that
/// failed.
pub(super) fn all(rung: Rung, lines: &[&str], seen: &[Seen], is_chain: bool) -> Vec<Stop> {
    let mut stops = BTreeSet::new();
    let tests = || seen.iter().filter(|seen| seen.finding.file.is_none());
    if seen.is_empty() || rung == Rung::Test && tests().next().is_none() {
        // A program that could not even be built or started, or one that says nothing of its tests.
        stops.insert(Stop::All(BTreeSet::new()));
    }
    let named = || {
        Stop::All(
            seen.iter()
                .map(|seen| seen.finding.message.clone())
                .collect(),
        )
    };
    if is_chain {
        stops.insert(named());
    }
    let mut suite = None;
    for line in lines {
        let file = |found: regex::Captures| found.name("file").map(|file| clean(file.as_str()));
        if ENDED.is_match(line) {
            stops.insert(named());
        } else if LIBRARY.is_match(line) {
            stops.insert(Stop::Library);
        } else if let Some(found) = TARGET.captures(line) {
            stops.extend(found.get(1).map(|name| Stop::Target(name.as_str().into())));
        } else if let Some(file) = FILE_ALONE.captures(line).and_then(file) {
            stops.insert(Stop::File(file));
        } else if NOT_LOADED.is_match(line) {
            stops.extend(suite.take().map(Stop::File));
        } else if let Some(file) = SUITE.captures(line).and_then(file) {
            suite = Some(file);
        }
    }
    stops.extend(seen.iter().filter_map(of_failure));
    stops.extend(seen.iter().filter_map(of_part));
    stops.into_iter().collect()
}

/// What one failure keeps from being looked at.
fn of_failure(seen: &Seen) -> Option<Stop> {
    let message = seen.finding.message.as_str();
    let Some(file) = &seen.finding.file else {
        if let Some(found) = MODULE.captures(message) {
            return Some(Stop::File(found["module"].replace('.', "/") + ".py"));
        }
        // Node and pytest name the file when nothing in it could run.
        return (is_file(message) && !seen.is_group).then(|| Stop::File(message.to_owned()));
    };
    if UNPARSED.is_match(message) {
        return Some(Stop::File(file.clone()));
    }
    match stage(seen)? {
        reached @ (Stage::Syntax | Stage::Names) => Some(Stop::Stage {
            reached,
            part: None,
        }),
        // Rust looks at what is borrowed function by function.
        reached @ Stage::Types if file.ends_with(".rs") => Some(Stop::Stage {
            reached,
            part: Some(file.clone()),
        }),
        _ => None,
    }
}

fn of_part(seen: &Seen) -> Option<Stop> {
    let file = seen.finding.file.as_deref()?;
    let message = seen.finding.message.as_str();
    let stops_there = match file.ends_with(".rs") {
        true => message.starts_with("error"),
        // gofmt looks at each file.
        false => message != NOT_FORMATTED,
    };
    part(file).filter(|_| stops_there).map(Stop::Part)
}

/// The stage of a compiler that has such stages, and that found this.
fn stage(seen: &Seen) -> Option<Stage> {
    const BORROWS: [u16; 18] = [
        373, 381, 382, 384, 499, 502, 503, 505, 506, 507, 515, 521, 594, 596, 597, 621, 713, 716,
    ];
    const NAMES: [u16; 24] = [
        401, 403, 404, 405, 407, 408, 411, 412, 415, 416, 422, 423, 424, 425, 426, 428, 429, 430,
        431, 432, 433, 434, 435, 583,
    ];
    let message = seen.finding.message.as_str();
    let file = seen.finding.file.as_deref()?;
    let code = |found: regex::Captures| found["code"].parse::<u16>().ok();
    if let Some(code) = TSC_CODE.captures(message).and_then(code) {
        // Those from 1000 on are about the syntax.
        let is_syntax = (1000..2000).contains(&code);
        return Some(if is_syntax {
            Stage::Syntax
        } else {
            Stage::Types
        });
    }
    if file.ends_with(".rs") {
        return Some(match RUST_CODE.captures(message).and_then(code) {
            Some(code) if NAMES.contains(&code) => Stage::Names,
            Some(code) if BORROWS.contains(&code) => Stage::Borrows,
            Some(_) => Stage::Types,
            None if RUST_SYNTAX.is_match(message) => Stage::Syntax,
            None => Stage::Lints,
        });
    }
    let is_syntax = file.ends_with(".go") && message.starts_with("syntax error")
        || file.ends_with(".py") && message.ends_with("[syntax]");
    match is_syntax {
        true => Some(Stage::Syntax),
        // mypy and Go have only these two.
        false => (file.ends_with(".go") || file.ends_with(".py")).then_some(Stage::Types),
    }
}

/// The part of a project that a compiler builds as one, for those that then go on to what needs it.
fn part(file: &str) -> Option<String> {
    let folders = || file.split('/').rev().skip(1);
    if file.ends_with(".go") {
        let folders: Vec<&str> = folders().collect();
        return Some(folders.into_iter().rev().collect::<Vec<_>>().join("/"));
    }
    if !file.ends_with(".rs") {
        return None;
    }
    let targets = ["src", "tests", "benches", "examples"];
    let mut parts: Vec<&str> = file.split('/').collect();
    let at = parts.iter().position(|part| targets.contains(part));
    parts.truncate(at.map_or(0, |at| at + 1));
    Some(parts.join("/"))
}

impl Stop {
    /// Whether it stopped this later run as well. What that finds then was found in spite of it.
    pub fn is_in(&self, later: &[Self]) -> bool {
        later.iter().any(|stop| match (self, stop) {
            (Self::All(some), Self::All(more)) => some.is_subset(more),
            _ => self == stop,
        })
    }

    /// Whether it kept a run from finding this.
    pub fn hides(&self, seen: &Seen) -> bool {
        match self {
            Self::All(_) => true,
            Self::File(file) => is_in(seen, file).unwrap_or(true),
            Self::Target(_) => seen.finding.file.is_none(),
            Self::Stage { reached, part } => {
                let is_there = |part: &String| seen.finding.file.as_ref() == Some(part);
                part.as_ref().is_none_or(is_there)
                    && stage(seen).is_some_and(|found| found > *reached)
            }
            Self::Part(name) => {
                let other = seen.finding.file.as_deref().and_then(part);
                other.is_some_and(|other| {
                    // The tests of a package are built after its library.
                    let is_library = other.ends_with("src")
                        && name.rsplit_once('/').map_or("", |(package, _)| package)
                            == other.rsplit_once('/').map_or("", |(package, _)| package);
                    other != *name && !is_library
                })
            }
            Self::Library => {
                let file = seen.finding.file.as_deref().unwrap_or_default();
                file.ends_with("src/main.rs") || file.contains("src/bin/")
            }
        }
    }
}

/// Whether a failure is about something in this file. `None` when it does not say where it is.
fn is_in(seen: &Seen, file: &str) -> Option<bool> {
    let name = seen.finding.message.as_str();
    let module = OF_MODULE.captures(name).and_then(|found| {
        // The class and the test come after the module.
        let mut path: Vec<&str> = found["path"].split('.').collect();
        path.truncate(path.len().saturating_sub(2).max(1));
        Some(path.join("/") + ".py")
    });
    let first = name
        .split("::")
        .next()
        .and_then(|name| name.split(" > ").next());
    let first = first.filter(|first| is_file(first)).map(clean);
    let places = seen.at.iter().map(|spot| spot.file.clone());
    let mut files = places
        .chain(module)
        .chain(first)
        .chain(seen.finding.file.clone())
        .peekable();
    files.peek()?;
    let ends = |one: &str, other: &str| {
        one.strip_suffix(other)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('/'))
    };
    Some(files.any(|one| ends(&one, file) || ends(file, &one)))
}

/// The tests that are known to have passed.
pub(super) fn passed(lines: &[&str]) -> BTreeSet<String> {
    let name = |line: &&str| {
        let found = PASSED.captures(line)?;
        let name = found.iter().skip(1).flatten().next()?;
        Some(plain(name.as_str()))
    };
    lines.iter().filter_map(name).collect()
}
