//! Why something fails, in the words of a check, so that two runs of it can be compared.

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::findings::{NAMELESS, TEST_AGAIN, TEST_ONCE, pattern};
use crate::workspace::{slashed, without_root};

/// A line of the output.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub(super) struct Line {
    /// Without what never tells two failures apart: how long it took, and on which line it is.
    pub text: String,
    /// Without what a run can make up anew: ids, moments, temporary paths, long numbers.
    pub shape: String,
}

/// The lines about one failure. Their order says nothing, and neither does a line that is there twice.
pub(super) type Reason = BTreeSet<Line>;

pattern!(
    DURATION,
    r"\b\d+m ?\d+(?:\.\d+)?s\b|\b\d+(?:\.\d+)? ?(?:ns|µs|us|ms|s|secs?|seconds?|mins?|minutes?)\b|\bduration(?:_ms)?:? \d+(?:\.\d+)?"
);
// `a.rs:3:5`, `a.ts(3,5)`, `line 3`, `node:internal/test:3:5` and the numbers beside code that is shown.
pattern!(
    LINE,
    r"(?P<file>\.[A-Za-z]\w*|\b(?:Make|Docker)file|\bnode:[\w/]+|>)(?::\d+(?::\d+)?|\(\d+,\d+\))|\b(?P<word>lines?) \d+(?:, col(?:umn)? \d+)?|^>? ?\d+ ?\|"
);
// `thread 'tests::old' (4711) panicked`
pattern!(THREAD, r"^(thread '.*') \(\d+\) panicked");
// How many problems there are is never made up, however many that is.
pattern!(
    MADE_UP,
    r#"(?P<count>\b\d+ (?:tests? )?(?:fail\w*|errors?|problems?|issues?|violations?|warnings?|offenses?)\b)|(?:/private)?/(?:tmp|var/tmp|var/folders)/[^\s'"`)\]:,]*|(?i:[a-z]:\\users\\[^\\]+\\appdata\\local\\temp\\[^\s'"`)]*)|0x[0-9a-fA-F]+|\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f-]{22}\b|\b[0-9a-f]{8,}\b|\b\d{4}-\d\d-\d\d(?:[T ]\d\d:\d\d(?::\d\d(?:\.\d+)?)?)?|\b\d\d?:\d\d(?::\d\d(?:\.\d+)?)?\b|(?i:\b(?:pid|process|port|thread|seed)[ =:#]+\d+)|\d{4,}"#
);
// Where the code of a runner or of a package is on the way to the failure: that depends on which
// tests ran before.
pattern!(
    OF_OTHERS,
    r"^(?:at |File )?.*(?:\bnode:|[/\\]node_modules[/\\]|[/\\]site-packages[/\\]|[/\\]rustc[/\\]).*:\d+:\d+\)?(?: \{)?$|\(<anonymous>\)(?: \{)?$"
);
/// A line that is drawn, such as `=====`, or marks a place in the line above it.
fn is_drawn(line: &str) -> bool {
    !line.is_empty() && !line.contains(char::is_alphanumeric)
}

/// Where the code of others was on the way to the failure.
pub(super) fn is_of_others(line: &str) -> bool {
    OF_OTHERS.is_match(line)
}

// What a runner says about the whole run or about a test that passed.
pattern!(
    NOT_ABOUT_IT,
    r"^\s*(?:[▶ℹ✔✓√○↓] ?|test .+ \.\.\. |ok \d|ok\s|PASS\b|FAIL$|FAILED \(|exit status|=== |--- (?:PASS|SKIP)|# (?:Subtest|tests|pass|fail)\b|running \d+ tests?|failures:$|successes:$|test result:|test at |Ran \d+ tests?|Tests?:\s|Test Suites:|Test Files |Snapshots:|Finished in |\d+ (?:passing|failing|pending|runs|examples?|tests?),?\b|\d+ (?:passed|failed)\b)"
);
pattern!(PASSED, r"^\s*(?:--- (?:PASS|SKIP)|[✔✓√] |ok \d)");
// How many failures a run counted: `2 failed`, `fail 2`, `failures=2`, `Found 2 errors`.
pattern!(
    COUNTED,
    r"(?im)(?:^|[^\d:.,])(\d+)[ \t]+(?:tests? |specs? |examples? )?(?:fail(?:ed|ures?|ing)?|errors?)\b|\b(?:fail(?:ed|ures?|s)?|errors)[ \t]*[:= ][ \t]*(\d+)\b"
);
// What is said of nothing: `0 errors`.
pattern!(
    NONE_OF_IT,
    r"(?i)\b(?:0|no) (?:errors?|warnings?|problems?|failures?|issues?|fail(?:ed)?)\b"
);
pattern!(
    COMPLAINT,
    r"(?i)error|fail|panic|fatal|exception|problem|wrong|invalid|expected|missing|mismatch|denied|violation|warning|not found|not ok|cannot|can't|could not|abort|assert|\bbad\b|broken|conflict|duplicate|forbidden|illegal|refused|unknown|unused|undefined|trouble|must|should|todo|fixme|[✖✗×]|\w:#"
);

// What is left without these is what is wrong. A command that only passes on that another one failed
// says no more than that.
pattern!(
    NO_CAUSE,
    r"(?i)^(?:\d+ )?(?:make(?:\[\d+\])?: \*\*\*|npm (?:err!|error|warn)|error: script |\W*elifecycle).*|\b(?:something|anything|everything|it|this|that|tests?|checks?|build) (?:is|are|was|were|went) \w+|\b(?:something|anything|some|any|it|this|that|there|the|an?|is|was|are|were|has|have|had|been|be|did|does|do|not|no|ok|went|goes|go|gone|wrong|error\w*|fail\w*|fatal|problem\w*|issue\w*|trouble|check\w*|tests?|run|runs|command|script|process|program|build|exit\w*|ended|status|code|with|of|in|on|and|or|for|to|by|see|above|below|found|please|fix|sorry|oops)\b"
);

impl Line {
    /// `None` for one that says nothing about a failure.
    pub fn of(line: &str) -> Option<Self> {
        let words: Vec<&str> = line.split_whitespace().collect();
        let line = words.join(" ");
        // Of code that is shown, only what is written under it counts.
        let is_code = line.split_once('|').is_some_and(|(before, code)| {
            let gutter = before.trim_matches(['>', ' ']);
            gutter.chars().all(char::is_numeric) && !code.contains('^')
        });
        // Rust says this once, for the first test that fails.
        let is_hint = line.starts_with("note: run with `RUST_BACKTRACE");
        if is_drawn(&line) || is_code || is_hint || OF_OTHERS.is_match(&line) {
            return None;
        }
        let text = DURATION.replace_all(line.trim_end_matches(" {"), "#");
        let text = THREAD.replace(&text, "$1 panicked");
        let text = LINE.replace_all(&text, "$file$word:#").into_owned();
        let shape = MADE_UP.replace_all(&text, |found: &regex::Captures| {
            let count = found.name("count");
            count.map_or("#", |count| count.as_str()).to_owned()
        });
        let shape = shape.into_owned();
        Some(Self { text, shape })
    }

    /// Whether it says that something is wrong.
    pub fn complains(&self) -> bool {
        COMPLAINT.is_match(&NONE_OF_IT.replace_all(&self.text, ""))
    }

    /// Whether it says what that is, and not only that there is something.
    pub fn gives_cause(&self) -> bool {
        let words = NO_CAUSE.replace_all(&self.text, "");
        words.contains(char::is_alphabetic)
    }
}

pub(super) fn of<'a>(lines: impl IntoIterator<Item = &'a str>) -> Reason {
    lines.into_iter().filter_map(Line::of).collect()
}

/// What a runner printed below the line at `at`, which names a failed test.
pub(super) fn below<'a>(lines: &'a [&str], at: usize) -> impl Iterator<Item = &'a str> {
    let depth = |line: &str| line.len() - line.trim_start().len();
    let own = lines.get(at).map_or(0, |line| depth(line));
    let mut rest = lines.get(at + 1..).unwrap_or_default();
    // unittest draws a line between the name and the reason.
    if let [first, more @ ..] = rest
        && first.len() > 3
        && is_drawn(first)
    {
        rest = more;
    }
    let first = rest.iter().find(|line| !line.trim().is_empty());
    let is_deeper = first.is_some_and(|line| depth(line) > own);
    let is_about_it = move |line: &&&str| {
        let is_rule = || {
            ["----", "====", "____", "⎯⎯"]
                .iter()
                .any(|rule| line.starts_with(rule))
        };
        line.trim().is_empty()
            || !names_a_test(line)
                && match is_deeper {
                    true => depth(line) > own,
                    false => !is_rule() && !NOT_ABOUT_IT.is_match(line),
                }
    };
    let part = rest.iter().take_while(is_about_it).copied();
    part.filter(|line| !PASSED.is_match(line))
}

fn names_a_test(line: &str) -> bool {
    TEST_ONCE.is_match(line) || TEST_AGAIN.is_match(line)
}

/// Whether the failed test at `at` only holds others, which are printed beside it and further in.
pub(super) fn is_group(lines: &[&str], at: usize) -> bool {
    let depth = |line: &str| line.len() - line.trim_start().len();
    let own = lines.get(at).map_or(0, |line| depth(line));
    let holds = |line: Option<&&str>| {
        line.is_some_and(|line| {
            let is_another = names_a_test(line) && !NAMELESS.is_match(line);
            depth(line) > own && (is_another || NOT_ABOUT_IT.is_match(line))
        })
    };
    let said = |line: &&&str| !line.trim().is_empty();
    holds(lines[..at].iter().rev().find(said)) || holds(lines[at + 1..].iter().find(said))
}

/// The highest number of failures that is given anywhere.
pub(super) fn counted(text: &str) -> Option<u64> {
    let counts = COUNTED.captures_iter(text).filter_map(|found| {
        let count = found.get(1).or_else(|| found.get(2))?;
        count.as_str().parse().ok()
    });
    counts.max()
}

/// Text in which the paths begin at this folder, also those in the address of a file.
pub(super) fn without_folder(text: &str, folder: &Path) -> String {
    let short = without_root(text, folder);
    let path = slashed(folder);
    let address = encoded(&path);
    let short = short.replace(&format!("{address}/"), "");
    // Named itself. What only begins with its name is another one.
    let ends = |text: &str| !text.starts_with(|c: char| c.is_alphanumeric() || "-_.%".contains(c));
    [path, address].iter().fold(short, |text, path| {
        let mut parts = text.split(path.as_str());
        let mut out = parts.next().unwrap_or_default().to_owned();
        for part in parts {
            out += if ends(part) { "." } else { path };
            out += part;
        }
        out
    })
}

/// As in `file:///home/me/My%20Projects`.
fn encoded(path: &str) -> String {
    let plain = |byte: &u8| byte.is_ascii_alphanumeric() || b"-_.~/!$&'()*+,;=:@".contains(byte);
    let one = |byte: u8| match plain(&byte) {
        true => char::from(byte).to_string(),
        false => format!("%{byte:02X}"),
    };
    path.bytes().map(one).collect()
}
