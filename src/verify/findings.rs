//! What a check complains about, one by one, so that two runs of it can be compared.

use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::Rung;
use crate::workspace::without_root;

/// One complaint, without the line it is on: that moves when something above it is edited.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct Finding {
    /// From the folder that the check ran in. A test has none, its name says enough.
    pub file: Option<String>,
    message: String,
}

impl Finding {
    fn name(&self) -> String {
        const LONG: usize = 200;
        let file = self.file.iter().flat_map(|file| [file, ": "]);
        let text: String = file.chain([self.message.as_str()]).collect();
        // A formatter's complaint is a piece of the file.
        text.lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(LONG)
            .collect()
    }
}

#[derive(Debug, Clone)]
struct Seen {
    finding: Finding,
    warning: bool,
    /// The lines of the output that are about it.
    lines: Range<usize>,
}

/// What one run of a check said.
#[derive(Debug, Clone, Default)]
pub(super) struct Findings {
    seen: Vec<Seen>,
    /// Lines that speak of a failure and belong to none of `seen`.
    other: BTreeSet<String>,
    /// Everything it said, for a check that names nothing one by one.
    text: String,
    /// Some of what it said was too much to keep.
    cut: bool,
}

/// Everything a check wrote.
pub(super) struct Output<'a> {
    pub text: &'a str,
    /// How many lines at the start of `text` went to the error output.
    pub errors: usize,
    pub cut: bool,
}

/// What is wrong now and was not before.
#[derive(Debug, PartialEq)]
pub(super) enum Difference {
    /// As many problems, which are the ones at these places in `Findings`.
    New(Vec<usize>),
    /// All of it was there.
    Nothing,
    /// The two cannot be told apart, for this reason.
    Unclear(&'static str),
}

macro_rules! pattern {
    ($name:ident, $text:expr) => {
        static $name: LazyLock<Regex> =
            LazyLock::new(|| Regex::new($text).expect("a pattern in this file"));
    };
}

// mypy, ruff, pyright, go, gcc and most others: `src/a.py:3:5: error: ...`.
pattern!(
    PLACE,
    r"^\s*([^\s:][^:]*?):\d+(?::\d+)?(?:-\d+(?::\d+)?)?(?::| -)?\s+(.+)$"
);
// tsc: `src/a.ts(3,5): error TS2322: ...`.
pattern!(BRACKETS, r"^\s*([^\s(][^(]*)\(\d+,\d+\): (.+)$");
// rustc and newer ruff, below the line that says what is wrong.
pattern!(ARROW, r"^\s*--> (.+?):\d+:\d+$");
// eslint and stylelint, below a line with the name of the file.
pattern!(LISTED, r"^\s+\d+:\d+\s+(error|warning|info|✖|×|⚠)\s+(.+)$");
pattern!(RUSTFMT, r"^Diff in (.+?)(?::\d+| at line \d+):$");
// ruff, black and prettier.
pattern!(
    UNFORMATTED,
    r"^(?:[Ww]ould reformat:?|\[warn\]|\[error\]) (.+)$"
);
// The names of failed tests, in the words of each runner. What a run says once and what it may
// repeat in a summary are told apart, because two tests can have the same name.
pattern!(
    TEST_ONCE,
    r"^(?:test (?P<cargo>.+?) \.\.\. FAILED|(?:FAILED|ERROR) (?P<pytest>\S*\.py.*?)(?: - .*)?|\s*--- FAIL: (?P<go>\S+).*|(?:FAIL|ERROR): (?P<unittest>.+))$"
);
pattern!(
    TEST_AGAIN,
    r"^\s*(?:FAIL\s+(?P<suite>\S.*?)|[●✖✕×✗]\s+(?P<marked>.+?)|not ok \d+ - (?P<tap>.+?)|\d+\) (?P<mocha>.+?))(?:\s+\[[^\]]*\]|\s+\(?[\d.]+\s?m?s\)?)?$"
);
pattern!(LINE_NUMBER, r"\bline \d+");
pattern!(CHANGING, r"0x[0-9a-fA-F]+|\b[0-9a-f]{8,}\b|\d+");
pattern!(PLURAL, r"\b(error|warning|problem|file|issue|test)s\b");
// Counts of what is named above them, or a runner that only repeats that its program failed.
pattern!(
    SUMMARY,
    r"(?i)could not compile|aborting due to|build failed, waiting|targets? failed|^\W*(?:found )?\d+ (?:error|problem|warning)|^found \d+|^\s*npm (?:err!|error)|elifecycle|command failed"
);

impl Findings {
    /// `folders` are taken out of the paths, one after the other. `list` is for a check whose output
    /// is a list of files.
    pub fn read(output: &Output, rung: Rung, folders: &[&Path], list: bool) -> Self {
        let text = folders.iter().fold(output.text.to_owned(), |text, folder| {
            without_root(&text, folder)
        });
        let lines: Vec<&str> = text.lines().collect();
        let mut reader = Reader {
            lines: &lines,
            seen: Vec::new(),
            taken: vec![false; lines.len()],
        };
        if rung == Rung::Test {
            reader.tests();
        }
        let named = !reader.seen.is_empty();
        reader.places(list, named);
        let failure = |line: &str| {
            let line = line.to_ascii_lowercase();
            ["error", "fail", "panic", "fatal", "exception"]
                .iter()
                .any(|word| line.contains(word))
        };
        // What a failed test printed is about that test, and may be different each time.
        let speaks = |(at, line): &(usize, &&str)| {
            !reader.taken[*at]
                && failure(line)
                && !SUMMARY.is_match(line)
                && (!named || (*at < output.errors && !line.starts_with(char::is_whitespace)))
        };
        let other = lines.iter().enumerate().filter(speaks);
        Self {
            other: other.map(|(_, line)| steady(line)).collect(),
            seen: reader.seen,
            cut: output.cut,
            text,
        }
    }

    pub fn count(&self) -> usize {
        self.counted().count()
    }

    /// Those that make the check fail: warnings do only when there is nothing else.
    fn counted(&self) -> impl Iterator<Item = (usize, &Seen)> {
        let errors = self.seen.iter().any(|seen| !seen.warning);
        let all = self.seen.iter().enumerate();
        all.filter(move |(_, seen)| !(errors && seen.warning))
    }

    /// Those that are about one of these files.
    pub fn in_files(&self, wanted: impl Fn(&str) -> bool) -> Vec<usize> {
        let about = |(_, seen): &(usize, &Seen)| {
            let file = seen.finding.file.as_deref();
            // pytest: `tests/test_a.py::test_x`.
            let file = file.or_else(|| Some(seen.finding.message.split_once("::")?.0));
            file.is_some_and(&wanted)
        };
        self.counted().filter(about).map(|(at, _)| at).collect()
    }

    /// The places of those that `before` has not, and how often each one there is missing here.
    /// `gone` says that a file is no longer there, so that its problems may be in a renamed one.
    fn compare<'a>(
        &self,
        before: &'a Self,
        gone: impl Fn(&str) -> bool,
    ) -> (Vec<usize>, HashMap<&'a Finding, usize>) {
        let mut old: HashMap<&Finding, usize> = HashMap::new();
        for seen in &before.seen {
            *old.entry(&seen.finding).or_default() += 1;
        }
        let mut new = Vec::new();
        for (at, seen) in self.counted() {
            match old.get_mut(&seen.finding).filter(|left| **left > 0) {
                Some(left) => *left -= 1,
                None => new.push(at),
            }
        }
        new.retain(|at| {
            let finding = &self.seen[*at].finding;
            let moved = old.iter_mut().find(|(was, left)| {
                **left > 0
                    && was.message == finding.message
                    && finding.file.is_some()
                    && was.file.as_deref().is_some_and(&gone)
            });
            moved.map(|(_, left)| *left -= 1).is_none()
        });
        (new, old)
    }

    /// `gone` as in `compare`.
    pub fn since(&self, before: &Self, gone: impl Fn(&str) -> bool) -> Difference {
        let (new, _) = self.compare(before, gone);
        if !new.is_empty() && !before.cut {
            return Difference::New(new);
        }
        if self.cut || before.cut {
            return Difference::Unclear("it said more than Varuna keeps");
        }
        let unnamed = self.count() == 0 && self.other.is_empty();
        let same = !unnamed || steady(&self.text) == steady(&before.text);
        if same && self.other.is_subset(&before.other) {
            Difference::Nothing
        } else {
            Difference::Unclear("it failed then too, but in other words")
        }
    }

    /// The places of those that `asked` has too.
    pub fn also_in(&self, asked: &Self, gone: impl Fn(&str) -> bool) -> Vec<usize> {
        let (others, _) = self.compare(asked, gone);
        let places = self.counted().map(|(at, _)| at);
        places.filter(|at| !others.contains(at)).collect()
    }

    /// The names of those in `before` that are no longer here. None when some of the output was lost.
    pub fn missing(&self, before: &Self, gone: impl Fn(&str) -> bool) -> Vec<String> {
        if self.cut {
            return Vec::new();
        }
        let (_, mut left) = self.compare(before, gone);
        let mut names = Vec::new();
        for (_, seen) in before.counted() {
            if let Some(count) = left.get_mut(&seen.finding).filter(|count| **count > 0) {
                *count -= 1;
                names.push(seen.finding.name());
            }
        }
        names
    }

    /// The names of all but these.
    pub fn others(&self, some: &[usize]) -> Vec<String> {
        let others = self.counted().filter(|(at, _)| !some.contains(at));
        others.map(|(_, seen)| seen.finding.name()).collect()
    }

    /// The output about these complaints, without that about the others.
    pub fn about(&self, some: &[usize]) -> String {
        let lines: Vec<&str> = self.text.lines().collect();
        let mut out = String::new();
        for seen in some.iter().filter_map(|at| self.seen.get(*at)) {
            for line in lines.get(seen.lines.clone()).into_iter().flatten() {
                out.push_str(line);
                out.push('\n');
            }
            if seen.finding.file.is_none() {
                out.push_str(&details(&lines, &seen.finding.message));
            }
        }
        out
    }
}

/// What the runner printed about one failed test in a part of its own.
fn details(lines: &[&str], test: &str) -> String {
    // pytest writes `Class.test_x` over it, where the name of the test is `file.py::Class::test_x`.
    let name = test.split_once(".py::").map_or(test, |(_, name)| name);
    let name = name.replace("::", ".");
    let is_title = |line: &str| line.starts_with("---- ") || line.starts_with("____");
    let ends = |line: &str| is_title(line) || line.starts_with("====") || line == "failures:";
    let titled = |line: &&str| {
        let title = line.trim_matches(['-', '_', ' ']);
        let title = title.strip_suffix(" stdout").unwrap_or(title);
        is_title(line) && (title == name || title == test)
    };
    let Some(at) = lines.iter().position(titled) else {
        return String::new();
    };
    let part = lines[at + 1..].iter().take_while(|line| !ends(line));
    part.map(|line| format!("{line}\n")).collect()
}

/// A line without what is different in each run.
fn steady(text: &str) -> String {
    let text = CHANGING.replace_all(text.trim_end(), "#");
    PLURAL.replace_all(&text, "$1").into_owned()
}

struct Reader<'a> {
    lines: &'a [&'a str],
    seen: Vec<Seen>,
    /// The lines that are about one of `seen`, or a note beside it.
    taken: Vec<bool>,
}

impl Reader<'_> {
    fn add(&mut self, file: Option<&str>, message: &str, lines: Range<usize>) {
        let message = LINE_NUMBER.replace_all(message.trim(), "line #");
        let words: Vec<&str> = message.split_whitespace().collect();
        let (file, message) = (file.map(clean), words.join(" "));
        self.taken[lines.clone()].fill(true);
        let start = message.trim_start_matches(['⚠', ' ']);
        let warning = start.starts_with("warning") || message.starts_with('⚠');
        let finding = Finding { file, message };
        self.seen.push(Seen {
            finding,
            warning,
            lines,
        });
    }

    fn tests(&mut self) {
        let mut repeated = BTreeSet::new();
        for at in 0..self.lines.len() {
            let line = self.lines[at];
            let name = |pattern: &Regex| {
                let found = pattern.captures(line)?;
                let group = found.iter().skip(1).flatten().next()?;
                Some(group.as_str().trim().to_owned())
            };
            if let Some(name) = name(&TEST_ONCE) {
                self.add(None, &name, at..at + 1);
            } else if let Some(name) = name(&TEST_AGAIN) {
                // TAP: a test that is known not to work yet.
                let expected = name.contains("# TODO") || name.contains("# SKIP");
                if !expected && repeated.insert(name.clone()) {
                    self.add(None, &name, at..at + 1);
                }
            }
        }
    }

    /// `named` says that the failed tests are known by name. What else is at a place is then a
    /// line of the test, unless a package of Go did not compile.
    fn places(&mut self, list: bool, named: bool) {
        let mut listed_in = None;
        let mut known = BTreeSet::new();
        let mut at = 0;
        while at < self.lines.len() {
            let line = self.lines[at];
            let mut end = at + 1;
            if self.taken[at] {
                at = end;
                continue;
            }
            let indented = line.starts_with(char::is_whitespace);
            let part = |pattern: &Regex| {
                let found = pattern.captures(line)?;
                let get = |at| found.get(at).map_or("", |part| part.as_str()).to_owned();
                Some((get(1), get(2)))
            };
            let found = if let Some((file, _)) = part(&RUSTFMT) {
                while self.lines.get(end).is_some_and(|l| !RUSTFMT.is_match(l)) {
                    end += 1;
                }
                let differs = |line: &&&str| line.starts_with(['+', '-']);
                let hunk = self.lines[at + 1..end].iter().filter(differs);
                Some((file, hunk.copied().collect::<Vec<_>>().join("\n"), at))
            } else if let Some((file, _)) = part(&ARROW) {
                let above = at.checked_sub(1).filter(|above| !self.taken[*above]);
                above.map(|above| (file, self.lines[above].to_owned(), above))
            } else if let Some((file, message)) = part(&BRACKETS).filter(|(f, _)| is_file(f)) {
                Some((file, message, at))
            } else if let Some((file, message)) = part(&PLACE).filter(|(f, _)| is_file(f)) {
                Some((file, message, at))
            } else if let Some((level, message)) = part(&LISTED) {
                let file: Option<String> = listed_in.clone();
                file.map(|file| (file, format!("{level} {message}"), at))
            } else if let Some((file, _)) = part(&UNFORMATTED).filter(|(f, _)| is_file(f)) {
                Some((file, "not formatted".to_owned(), at))
            } else if is_file(line.trim()) {
                listed_in = Some(line.trim().to_owned());
                list.then(|| (line.trim().to_owned(), "not formatted".to_owned(), at))
            } else {
                None
            };
            let Some((file, message, start)) = found else {
                at = end;
                continue;
            };
            while self.lines.get(end).is_some_and(|line| continues(line)) {
                end += 1;
            }
            let note = ["note", "help", "info", "= note"]
                .iter()
                .any(|word| message.trim_start().starts_with(word));
            let of_a_test = named && (indented || !file.ends_with(".go"));
            if note || of_a_test {
                self.taken[start..end].fill(true);
            } else if known.insert((line.to_owned(), message.clone())) {
                // The same at the same place: cargo says it for the library and again for its tests.
                self.add(Some(&file), &message, start..end);
            } else {
                self.taken[start..end].fill(true);
            }
            at = end;
        }
    }
}

/// The rest of a complaint: what a compiler shows of the code, or a longer explanation.
fn continues(line: &str) -> bool {
    let frame = line.trim_start().trim_start_matches(char::is_numeric);
    let own = PLACE.is_match(line) || BRACKETS.is_match(line) || LISTED.is_match(line);
    let indented = line.starts_with(char::is_whitespace) && !line.trim().is_empty();
    frame.trim_start().starts_with('|') || (indented && !own && !ARROW.is_match(line))
}

fn clean(file: &str) -> String {
    let file = file.trim();
    file.strip_prefix("./").unwrap_or(file).to_owned()
}

/// Whether this can be the name of a file: `12:30:01 started` is a time and `127.0.0.1:80` an address.
fn is_file(name: &str) -> bool {
    let last = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let ending = last.rsplit_once('.').map(|(_, ending)| ending);
    let usual = ending.is_some_and(|ending| {
        ending.starts_with(|c: char| c.is_ascii_alphabetic())
            && ending.chars().all(|c| c.is_ascii_alphanumeric())
    });
    !name.contains("://") && (usual || matches!(last, "Makefile" | "Dockerfile"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(rung: Rung, text: &str) -> Findings {
        let output = Output {
            text,
            errors: 0,
            cut: false,
        };
        Findings::read(&output, rung, &[Path::new("/work/app")], false)
    }

    /// What `after` has that `before` has not, as text.
    fn new(rung: Rung, before: &str, after: &str) -> String {
        let after = read(rung, after);
        match after.since(&read(rung, before), |_| false) {
            Difference::New(some) => after.about(&some),
            other => format!("{other:?}"),
        }
    }

    /// Two runs of each checker. In the second one the old problem is on another line, and there is
    /// one more. Without that one, nothing is new.
    #[test]
    fn each_checker_is_read_problem_by_problem() {
        let same = [
            (
                Rung::Diagnostics,
                "app/a.py:1: error: Incompatible types  [assignment]\napp/a.py:1: note: See the docs\nFound 1 error in 1 file (checked 2 source files)\n",
                "app/a.py:9: error: Incompatible types  [assignment]\napp/a.py:9: note: See the docs\n",
                "app/a.py:4: error: Name \"x\" is not defined  [name-defined]\n",
                "Found 2 errors in 1 file (checked 2 source files)\n",
            ),
            (
                Rung::Diagnostics,
                "/work/app/a.py\n  /work/app/a.py:1:5 - error: \"x\" is not defined (reportUndefinedVariable)\n1 error, 0 warnings, 0 informations\n",
                "/work/app/a.py\n  /work/app/a.py:7:5 - error: \"x\" is not defined (reportUndefinedVariable)\n",
                "  /work/app/a.py:9:1 - error: \"y\" is not defined (reportUndefinedVariable)\n",
                "2 errors, 0 warnings, 0 informations\n",
            ),
            (
                Rung::Diagnostics,
                "src/a.ts(3,5): error TS2322: Type 'string' is not assignable to type 'number'.\n  The error is in 'b'.\n",
                "src/a.ts(30,5): error TS2322: Type 'string' is not assignable to type 'number'.\n  The error is in 'b'.\n",
                "src/a.ts(40,5): error TS2304: Cannot find name 'z'.\n",
                "",
            ),
            (
                Rung::Diagnostics,
                "error[E0308]: mismatched types\n --> src/a.rs:2:18\n  |\n2 |     let a: i32 = \"\";\n  |                  ^^ expected `i32`, found `&str`\n\nerror: could not compile `app` (lib) due to 1 previous error\n",
                "error[E0308]: mismatched types\n  --> src/a.rs:12:18\n   |\n12 |     let a: i32 = \"\";\n   |                  ^^ expected `i32`, found `&str`\n\n",
                "error[E0425]: cannot find value `z` in this scope\n  --> src/b.rs:1:1\n   |\n1  | z\n   | ^ not found in this scope\n",
                "\nerror: could not compile `app` (lib test) due to 2 previous errors; 1 warning emitted\n",
            ),
            (
                Rung::Lint,
                "F401 [*] `os` imported but unused\n --> a.py:1:8\n  |\n1 | import os\n  |        ^^\n\nFound 1 error.\n",
                "F401 [*] `os` imported but unused\n --> a.py:5:8\n  |\n5 | import os\n  |        ^^\n\n",
                "a.py:9:1: E711 Comparison to `None`\n",
                "Found 2 errors.\n",
            ),
            (
                Rung::Lint,
                "\n/work/app/a.js\n  1:10  error  'x' is defined but never used  no-unused-vars\n\n✖ 1 problem (1 error, 0 warnings)\n",
                "\n/work/app/a.js\n  8:10  error  'x' is defined but never used  no-unused-vars\n",
                "  9:1  error  'y' is not defined  no-undef\n",
                "\n✖ 2 problems (2 errors, 0 warnings)\n",
            ),
            (
                Rung::Format,
                "Diff in /work/app/src/a.rs:1:\n-fn  a() {}\n+fn a() {}\n",
                "Diff in /work/app/src/a.rs:9:\n-fn  a() {}\n+fn a() {}\n",
                "Diff in /work/app/src/a.rs:20:\n-fn  b() {}\n+fn b() {}\n",
                "",
            ),
            (
                Rung::Format,
                "Would reformat: a.py\n1 file would be reformatted\n",
                "Would reformat: a.py\n",
                "Would reformat: b.py\n",
                "2 files would be reformatted\n",
            ),
            (
                Rung::Test,
                "running 2 tests\ntest tests::old ... FAILED\ntest tests::fine ... ok\n\n---- tests::old stdout ----\nassertion failed at 0x7f01\n\nfailures:\n    tests::old\n",
                "running 3 tests\ntest tests::old ... FAILED\n",
                "test tests::fresh ... FAILED\n",
                "\nfailures:\n    tests::old\n",
            ),
            (
                Rung::Test,
                "tests/test_a.py:5: AssertionError\nFAILED tests/test_a.py::test_old - assert 1 == 2\n1 failed in 0.02s\n",
                "tests/test_a.py:7: TypeError\nFAILED tests/test_a.py::test_old - TypeError\n",
                "FAILED tests/test_a.py::test_fresh - assert 3 == 4\n",
                "2 failed in 0.05s\n",
            ),
            (
                Rung::Test,
                "--- FAIL: TestOld (0.00s)\n    a_test.go:9: got 1\nFAIL\nFAIL\texample.com/a\t0.002s\n",
                "--- FAIL: TestOld (0.01s)\n    a_test.go:19: got 1\n",
                "--- FAIL: TestFresh (0.00s)\n",
                "FAIL\nFAIL\texample.com/a\t0.004s\n",
            ),
            (
                Rung::Test,
                " FAIL  src/a.test.ts > sum > old\nAssertionError: expected 1 to be 2\n",
                " FAIL  src/a.test.ts > sum > old\nAssertionError: expected 5 to be 2\n",
                " FAIL  src/a.test.ts > sum > fresh\n",
                "",
            ),
            (
                Rung::Test,
                "✔ fine (0.4ms)\n✖ old (0.6ms)\n✖ failing tests:\n✖ old (0.6ms)\n",
                "✖ old (1.6ms)\n",
                "✖ fresh (0.2ms)\n",
                "✖ failing tests:\n✖ old (1.6ms)\n",
            ),
        ];
        for (rung, before, moved, fresh, end) in same {
            let quiet = new(rung, before, &format!("{moved}{end}"));
            assert_eq!(quiet, "Nothing", "{before}");
            let more = new(rung, before, &format!("{moved}{fresh}{end}"));
            let fresh = fresh.replace("/work/app/", "");
            assert_eq!(more.trim_end(), fresh.trim_end(), "{before}");
        }
    }

    #[test]
    fn a_second_problem_like_the_first_is_new() {
        let one = "a.py:1: error: Bad  [x]\n";
        let two = "a.py:1: error: Bad  [x]\na.py:5: error: Bad  [x]\n";
        assert_eq!(
            new(Rung::Diagnostics, one, two),
            "a.py:5: error: Bad  [x]\n"
        );
        assert_eq!(new(Rung::Diagnostics, two, one), "Nothing");
    }

    #[test]
    fn a_warning_is_not_why_a_check_with_errors_fails() {
        let old = "a.py:1: error: Bad\n";
        let warned = "a.py:1: error: Bad\na.py:2: warning: Odd\n";
        assert_eq!(new(Rung::Lint, old, warned), "Nothing");
        let only = "a.py:2: warning: Odd\n";
        assert_eq!(new(Rung::Lint, "", only), only);
    }

    #[test]
    fn a_problem_goes_with_its_file_when_that_is_renamed() {
        let before = read(Rung::Lint, "old.py:1: error: Bad\n");
        let after = read(Rung::Lint, "new.py:1: error: Bad\n");
        assert_eq!(
            after.since(&before, |file| file == "old.py"),
            Difference::Nothing
        );
        assert_eq!(
            after.since(&before, |_| false),
            Difference::New(vec![0]),
            "the old file is still there"
        );
    }

    #[test]
    fn what_is_not_understood_is_not_called_old() {
        let lint = |before, after| new(Rung::Lint, before, after);
        let old = "a.py:1: error: Bad\n";
        let crash = "a.py:1: error: Bad\nfatal: the plugin could not be loaded\n";
        assert!(lint(old, crash).starts_with("Unclear"));
        assert_eq!(
            lint("3 things wrong in 0.1s\n", "4 things wrong in 0.2s\n"),
            "Nothing"
        );
        assert!(lint("something is wrong\n", "another thing is wrong\n").starts_with("Unclear"));

        let mut cut = read(Rung::Lint, old);
        cut.cut = true;
        let whole = read(Rung::Lint, old);
        assert!(matches!(
            cut.since(&whole, |_| false),
            Difference::Unclear(_)
        ));
        let more = read(Rung::Lint, "a.py:1: error: Bad\nb.py:1: error: Bad\n");
        assert!(matches!(
            more.since(&cut, |_| false),
            Difference::Unclear(_)
        ));
    }

    #[test]
    fn times_and_addresses_are_no_files() {
        for line in [
            "12:30:01 started",
            "127.0.0.1:8000 failed to answer",
            "http://localhost:3000 failed",
        ] {
            assert!(read(Rung::Lint, line).seen.is_empty(), "{line}");
        }
    }

    #[test]
    fn a_new_failure_comes_with_what_its_test_printed() {
        let after = "test a::old ... FAILED\ntest a::fresh ... FAILED\n\n---- a::old stdout ----\nold words\n\n---- a::fresh stdout ----\nleft: 1\nright: 2\n\nfailures:\n    a::old\n    a::fresh\n";
        let shown = new(Rung::Test, "test a::old ... FAILED\n", after);
        assert_eq!(
            shown.trim_end(),
            "test a::fresh ... FAILED\nleft: 1\nright: 2"
        );
        let after = "____ TestA.test_fresh ____\nE   assert 1 == 2\n==== short test summary info ====\nFAILED t/test_a.py::TestA::test_fresh - assert 1 == 2\n";
        assert!(new(Rung::Test, "", after).contains("E   assert 1 == 2"));
    }
}
