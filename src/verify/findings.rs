//! What a check complains about, one by one, so that two runs of it can be compared.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::path::Path;

use regex::Regex;
use serde::{Deserialize, Serialize};

use super::Rung;
use super::moved::{Moved, Spot};
use super::reason::{self, Line, Reason};
use super::stops::{self, Stop};

/// One complaint, without the line it is on: that moves when something above it is edited.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(super) struct Finding {
    /// From the folder that the check ran in. A test has none, its name says enough.
    pub file: Option<String>,
    pub message: String,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Seen {
    pub finding: Finding,
    warning: bool,
    /// The lines of code that it is about, or that a test failed on.
    pub at: BTreeSet<Spot>,
    /// The lines of the output that are about it.
    lines: Range<usize>,
    reason: Reason,
    /// What the runner printed about a failed test besides `lines`.
    #[serde(skip)]
    said: String,
    /// It fails because of others that are named too, or stands for a whole file of tests.
    pub is_group: bool,
}

/// What one run of a check said.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct Findings {
    seen: Vec<Seen>,
    /// Lines that speak of a failure and belong to none of `seen`.
    other: Reason,
    /// The lines of code in `other`, or in everything it said when `seen` is empty.
    beside: BTreeSet<Spot>,
    /// A test ends with the first thing that is wrong, and says nothing about the rest.
    stops_early: bool,
    /// Everything it said, for a check that names nothing one by one.
    text: String,
    /// The highest number of failures that it gives anywhere.
    counted: Option<u64>,
    /// Some of what it said was too much to keep.
    cut: bool,
    varying: Varying,
    /// What kept it from looking at everything, and the tests that passed all the same.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    stops: Vec<Stop>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    passed: BTreeSet<String>,
}

/// The lines in which another run on the same files says something else, each with the failure that it
/// is about. Everywhere else another value is another failure.
#[derive(Debug, Clone, Serialize, Deserialize)]
enum Varying {
    These(BTreeSet<(String, String)>),
    /// Not known yet.
    Any,
}

impl Default for Varying {
    fn default() -> Self {
        Self::These(BTreeSet::new())
    }
}

impl Varying {
    /// Whether another run on the same files is about another line of the file.
    fn is_anywhere(&self, spot: &Spot, failure: &str) -> bool {
        match self {
            Self::Any => true,
            Self::These(some) => some.contains(&(failure.to_owned(), shape_of(spot))),
        }
    }

    /// Whether one of `lines`, which are about `failure`, says the same as this one.
    fn is_in(&self, line: &Line, lines: &Reason, failure: &str) -> bool {
        lines.contains(line) || {
            let varies = match self {
                Self::Any => true,
                Self::These(some) => some.contains(&(failure.to_owned(), line.shape.clone())),
            };
            varies && lines.iter().any(|other| other.shape == line.shape)
        }
    }
}

fn shape_of(spot: &Spot) -> String {
    format!("at {}", spot.file)
}

/// Everything a check wrote.
pub(super) struct Output<'a> {
    pub text: &'a str,
    /// How many lines at the start of `text` went to the error output.
    pub errors: usize,
    pub cut: bool,
    /// More commands may follow the one that failed.
    pub is_chain: bool,
}

/// What is wrong now and was not before, by the places in `Findings`. The others were there.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Difference {
    pub new: Vec<usize>,
    /// What may have been there, and why nobody knows.
    pub unsure: BTreeMap<usize, &'static str>,
}

macro_rules! pattern {
    ($seen:vis $name:ident, $text:expr) => {
        $seen static $name: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new($text).expect("a pattern in this file")
        });
    };
}
pub(super) use pattern;

// mypy, ruff, pyright, go, gcc and most others: `src/a.py:3:5: error: ...`.
pattern!(
    PLACE,
    r"^\s*(?P<file>[^\s:][^:]*?):(?P<line>\d+)(?::\d+)?(?:-\d+(?::\d+)?)?(?::| -)?\s+(?P<what>.+)$"
);
// tsc: `src/a.ts(3,5): error TS2322: ...`.
pattern!(
    BRACKETS,
    r"^\s*(?P<file>[^\s(][^(]*)\((?P<line>\d+),\d+\): (?P<what>.+)$"
);
// rustc and newer ruff, below the line that says what is wrong.
pattern!(ARROW, r"^\s*--> (?P<file>.+?):(?P<line>\d+):\d+$");
// eslint and stylelint, below a line with the name of the file.
pattern!(
    LISTED,
    r"^\s+(?P<line>\d+):\d+\s+(?P<what>(?:error|warning|info|✖|×|⚠)\s+.+)$"
);
pattern!(RUSTFMT, r"^Diff in (?P<file>.+?)(?::\d+| at line \d+):$");
// ruff, black and prettier.
pattern!(
    UNFORMATTED,
    r"^(?:[Ww]ould reformat:?|\[warn\]|\[error\]) (?P<file>.+)$"
);
// The names of failed tests, in the words of each runner. What a run says once and what it may
// repeat in a summary are told apart, because two tests can have the same name.
pattern!(
    pub(super) TEST_ONCE,
    r"^(?:test (?P<cargo>.+?) \.\.\. FAILED|(?:FAILED|ERROR) (?P<pytest>\S*\.py.*?)(?: - .*)?|\s*--- FAIL: (?P<go>\S+).*|(?:FAIL|ERROR): (?P<unittest>.+))$"
);
pattern!(
    pub(super) TEST_AGAIN,
    r"^\s*(?:FAIL\s+(?P<suite>\S.*?)|[●✖✕×✗]\s+(?P<marked>.+?)|not ok \d+ - (?P<tap>.+?)|\d+\) (?P<mocha>.+?))(?:\s+\[[^\]]*\]|\s+\(?[\d.]+\s?m?s\)?)?$"
);
pattern!(LINE_NUMBER, r"\bline \d+");
// minitest writes this where others write the name, which is on the next line: `TestCart#test_sum [a.rb:6]:`.
pattern!(pub(super) NAMELESS, r"^\s*\d+\) (?:Failure|Error):$");
pattern!(BELOW, r"^(\S.*?)(?: \[[^\]]*\])?:$");
/// What Node writes over the failed tests, with the sign that it puts before each of them.
const HEADING: &str = "✖ failing tests:";
pub(super) const NOT_FORMATTED: &str = "not formatted";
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
            reason::without_folder(&text, folder)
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
        let other: Vec<&str> = other.map(|(_, line)| *line).collect();
        let beside = match reader.seen.is_empty() {
            true => spots(&lines),
            false => spots(&other),
        };
        let stops = stops::all(rung, &lines, &reader.seen, output.is_chain);
        let passed = match rung {
            Rung::Test if !stops.is_empty() => stops::passed(&lines),
            _ => BTreeSet::new(),
        };
        Self {
            other: reason::of(other),
            beside,
            stops_early: rung == Rung::Test,
            seen: reader.seen,
            cut: output.cut,
            counted: reason::counted(&text),
            text,
            varying: Varying::default(),
            stops,
            passed,
        }
    }

    pub fn count(&self) -> usize {
        self.failures().count()
    }

    /// The places of all failures. One that is named nowhere is at the first.
    pub fn places(&self) -> Vec<usize> {
        let named: Vec<usize> = self.failures().map(|(at, _)| at).collect();
        if named.is_empty() { vec![0] } else { named }
    }

    /// The places of what it says beside failures: warnings, when there are errors.
    pub fn no_failures(&self) -> Vec<usize> {
        let failures: HashSet<usize> = self.failures().map(|(at, _)| at).collect();
        let all = 0..self.seen.len();
        all.filter(|at| !failures.contains(at)).collect()
    }

    /// Those at these places alone.
    pub fn only(&self, some: &[usize]) -> Self {
        let seen = self.seen.iter().enumerate();
        let seen = seen.filter(|(at, _)| some.contains(at));
        Self {
            seen: seen.map(|(_, seen)| seen.clone()).collect(),
            ..self.clone()
        }
    }

    /// What it takes to compare a later run with this one.
    pub fn kept(mut self) -> Self {
        if self.count() > 0 {
            self.text.clear();
        }
        self
    }

    /// Those that make the check fail: warnings do only when there is nothing else.
    fn failures(&self) -> impl Iterator<Item = (usize, &Seen)> {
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
        self.failures().filter(about).map(|(at, _)| at).collect()
    }

    /// All lines of code that it names.
    pub fn spots(&self) -> impl Iterator<Item = &Spot> {
        let named = self.seen.iter().flat_map(|seen| &seen.at);
        named.chain(&self.beside)
    }

    /// Whether everything that `failure` is about at `now` was at `then`, in the lines of this run.
    /// `None` when nobody knows.
    fn is_at(
        &self,
        (then, now): (&BTreeSet<Spot>, &BTreeSet<Spot>),
        failure: &str,
        moved: &Moved,
    ) -> Option<bool> {
        let mut answers = now
            .iter()
            .filter(|spot| !self.varying.is_anywhere(spot, failure))
            .map(|spot| {
                let answers: Vec<_> = then.iter().map(|old| moved.is_same(old, spot)).collect();
                match answers.contains(&Some(true)) {
                    true => Some(true),
                    false if answers.is_empty() || answers.contains(&None) => None,
                    false => Some(false),
                }
            });
        let is_other = |answer: &Option<bool>| *answer != Some(true);
        answers.find(is_other).unwrap_or(Some(true))
    }

    fn compare<'a>(&self, before: &'a Self, moved: &Moved) -> Compared<'a> {
        let mut left: HashMap<&Finding, Vec<&Seen>> = HashMap::new();
        for seen in &before.seen {
            left.entry(&seen.finding).or_default().push(seen);
        }
        let is_at = |was: &Seen, seen: &Seen| {
            before.is_at((&was.at, &seen.at), &seen.finding.message, moved)
        };
        let is_renamed = |was: &Finding, finding: &Finding| {
            was.message == finding.message
                && finding.file.is_some()
                && was.file.as_deref().is_some_and(|file| moved.is_gone(file))
        };
        let take_same = |some: &mut Vec<&Seen>, seen: &Seen| {
            let at = some.iter().position(|was| is_at(was, seen) == Some(true));
            at.map(|at| some.swap_remove(at)).is_some()
        };
        let mut rest: Vec<(usize, &Seen)> = self.failures().collect();
        rest.retain(|(_, seen)| {
            let some = left.get_mut(&seen.finding);
            !some.is_some_and(|some| take_same(some, seen))
        });
        rest.retain(|(_, seen)| {
            let mut some = left
                .iter_mut()
                .filter(|(was, _)| is_renamed(was, &seen.finding));
            !some.any(|(_, some)| take_same(some, seen))
        });
        // What is left says the same about another line, or nothing did before.
        let mut compared = Compared::default();
        for (at, seen) in rest {
            let of_its_own = left.get_mut(&seen.finding).filter(|some| !some.is_empty());
            let some = match of_its_own {
                Some(some) => Some(some),
                None => left
                    .iter_mut()
                    .find(|(was, some)| !some.is_empty() && is_renamed(was, &seen.finding))
                    .map(|(_, some)| some),
            };
            let Some(some) = some else {
                compared.new.push(at);
                continue;
            };
            let unknown = some.iter().position(|was| is_at(was, seen).is_none());
            let why = match (unknown, self.stops_early) {
                (Some(_), _) => "it failed then too, but nobody knows whether on the same line",
                (None, true) => {
                    "it failed then too, but on another line, which may have hidden this"
                }
                (None, false) => {
                    compared.new.push(at);
                    continue;
                }
            };
            some.swap_remove(unknown.unwrap_or(0));
            compared.unsure.push((at, why));
        }
        let is_hidden = |at: &usize| {
            self.seen
                .get(*at)
                .is_some_and(|seen| before.hid(seen, self))
        };
        let (hidden, new) = compared.new.into_iter().partition(is_hidden);
        compared.new = new;
        let hidden: Vec<usize> = hidden;
        let why = match self.stops_early {
            true => "it could not run before, so it may have been broken then too",
            false => "the check could not come that far before, because of another problem",
        };
        compared
            .unsure
            .extend(hidden.into_iter().map(|at| (at, why)));
        compared.left = left;
        compared
    }

    /// Whether this run did not come far enough to find what the later one says here.
    fn hid(&self, seen: &Seen, later: &Self) -> bool {
        let mut stops = self.stops.iter().filter(|stop| !stop.is_in(&later.stops));
        !self.passed.contains(&seen.finding.message) && stops.any(|stop| stop.hides(seen))
    }

    /// Whether it looked at everything that there is.
    pub fn is_complete(&self) -> bool {
        self.stops.is_empty()
    }

    /// `moved` knows where the lines of the files that `before` is about are now.
    pub fn since(&self, before: &Self, moved: &Moved) -> Difference {
        let Compared { new, unsure, .. } = self.compare(before, moved);
        let all = |why| self.places().into_iter().map(move |at| (at, why));
        if before.cut || self.cut && new.is_empty() {
            return Difference {
                new: Vec::new(),
                unsure: all("it said more than Varuna keeps").collect(),
            };
        }
        let mut whys = unsure;
        whys.extend(self.unexplained(&new));
        whys.extend(self.for_another_reason(before, &new));
        // Something that has no name is wrong too, and that can be any of them.
        let beside = match new.is_empty() {
            true => self.unlike_beside(before, moved),
            false => None,
        };
        whys.extend(beside.into_iter().flat_map(all));
        let mut unsure = BTreeMap::new();
        for (at, why) in whys {
            unsure.entry(at).or_insert(why);
        }
        Difference { new, unsure }
    }

    /// Those that it does not tell from other failures, looking at all but those in `new`.
    fn unexplained(&self, new: &[usize]) -> Vec<(usize, &'static str)> {
        if self.count() == 0 {
            let whole = self.whole();
            let says_what =
                whole.iter().any(Line::complains) && whole.iter().any(Line::gives_cause);
            let why = "it does not say what is wrong";
            return (!says_what).then_some((0, why)).into_iter().collect();
        }
        let why = "the same test failed then, and it does not say why";
        let rest = self.failures().filter(|(at, _)| !new.contains(at));
        let silent = rest.filter(|(_, seen)| !self.explains(seen));
        silent.map(|(at, _)| (at, why)).collect()
    }

    /// Why there may be a difference although all that has a name is the same.
    fn unlike_beside(&self, before: &Self, moved: &Moved) -> Option<&'static str> {
        let unlike = match self.count() {
            0 => self.unlike_as_a_whole(before),
            _ => self.unlike_in_words(before),
        };
        unlike.or_else(|| {
            let is_at = before.is_at((&before.beside, &self.beside), "", moved);
            (is_at != Some(true)).then_some("it failed then too, but on another line")
        })
    }

    /// All but those in `new` that say something else than they did.
    fn for_another_reason(&self, before: &Self, new: &[usize]) -> Vec<(usize, &'static str)> {
        let mut old: HashMap<&str, Vec<&Reason>> = HashMap::new();
        for seen in &before.seen {
            let same = old.entry(&seen.finding.message).or_default();
            same.push(&seen.reason);
        }
        let mut others = Vec::new();
        for (at, seen) in self.failures().filter(|(at, _)| !new.contains(at)) {
            let name = seen.finding.message.as_str();
            let says_so = |reason: &&Reason| {
                let mut lines = seen.reason.iter();
                lines.all(|line| before.varying.is_in(line, reason, name))
            };
            let same = old.get_mut(name).and_then(|old| {
                let at = old.iter().position(says_so)?;
                Some(old.swap_remove(at))
            });
            if same.is_none() {
                others.push((at, "it failed then too, but for another reason"));
            }
        }
        others
    }

    /// Whether the reason is known. A checker's complaint is one itself. Many runners name a test twice, and
    /// give the reason under the longer name.
    fn explains(&self, seen: &Seen) -> bool {
        let name = seen.finding.message.as_str();
        let gives_it = |other: &&Seen| {
            let longer = other.finding.message.as_str();
            let names_it = |line: &Line| line.text.trim_end_matches(':').ends_with(name);
            !other.reason.is_empty()
                && (longer.ends_with(name)
                    || longer.starts_with(name)
                    || other.reason.iter().any(names_it))
        };
        seen.finding.file.is_some()
            || seen.is_group
            || !seen.reason.is_empty()
            || self.seen.iter().any(|other| gives_it(&other))
    }

    /// What else it says about failures.
    fn unlike_in_words(&self, before: &Self) -> Option<&'static str> {
        if self.counted > before.counted {
            return Some("it names the same failures, but counts more of them");
        }
        let mut lines = self.other.iter();
        let same = lines.all(|line| before.varying.is_in(line, &before.other, ""));
        (!same).then_some("it failed then too, but in other words")
    }

    /// For a check that names nothing one by one.
    fn unlike_as_a_whole(&self, before: &Self) -> Option<&'static str> {
        let (now, then) = (self.whole(), before.whole());
        let says = |one: &Reason, other: &Reason| {
            let mut lines = one.iter();
            lines.all(|line| before.varying.is_in(line, other, ""))
        };
        let same = says(&now, &then) && says(&then, &now);
        (!same).then_some("it failed then too, but in other words")
    }

    /// Everything it said. The number of times that it said something counts here.
    fn whole(&self) -> Reason {
        let mut times: BTreeMap<Line, usize> = BTreeMap::new();
        for line in self.text.lines().filter_map(Line::of) {
            *times.entry(line).or_default() += 1;
        }
        let counted = times.into_iter().map(|(line, times)| Line {
            text: format!("{times} {}", line.text),
            shape: format!("{times} {}", line.shape),
        });
        counted.collect()
    }

    /// The same, for a comparison in which another time or id is no difference.
    pub fn with_any_value(mut self) -> Self {
        self.varying = Varying::Any;
        self
    }

    /// Whether both name the same failures and nothing tells them apart, but for values that a run
    /// makes up.
    pub fn agrees_with(&self, other: &Self) -> bool {
        let all_in = |one: &Self, other: &Self| {
            // The files are the same, so what is on another line varies, and what one alone finds is
            // no less for having been out of reach of the other.
            let other = Self {
                stops: Vec::new(),
                ..other.clone().with_any_value()
            };
            let moved = Moved::default();
            let new = one.compare(&other, &moved).new;
            let is_like = one.unlike_beside(&other, &moved).is_none();
            new.is_empty() && !one.cut && one.for_another_reason(&other, &[]).is_empty() && is_like
        };
        all_in(self, other) && all_in(other, self)
    }

    /// Takes over in which lines two runs on the same files differ. Only there another value is no
    /// difference.
    pub fn learn_from(&mut self, one: &Self, other: &Self) {
        let other = other.lines();
        let varying = one.lines().into_iter().filter(|line| !other.contains(line));
        self.varying = Varying::These(varying.map(|(of, line)| (of, line.shape)).collect());
    }

    /// With what is known of another run about the lines that are never the same.
    pub fn varying_as(mut self, other: &Self) -> Self {
        self.varying = other.varying.clone();
        self
    }

    /// Every line with the failure that it is about.
    fn lines(&self) -> BTreeSet<(String, Line)> {
        let of = |name: &str, lines: &Reason| {
            let lines = lines.iter().cloned();
            lines
                .map(|line| (name.to_owned(), line))
                .collect::<Vec<_>>()
        };
        let named = self
            .seen
            .iter()
            .map(|seen| of(&seen.finding.message, &seen.reason));
        let beside = [of("", &self.other), of("", &self.whole())];
        let at = |name: &str, spots: &BTreeSet<Spot>| {
            let spots = spots.iter().map(|spot| {
                let shape = shape_of(spot);
                let text = format!("{shape}:{}", spot.line);
                (name.to_owned(), Line { text, shape })
            });
            spots.collect::<Vec<_>>()
        };
        let spots = self
            .seen
            .iter()
            .map(|seen| at(&seen.finding.message, &seen.at));
        let spots = spots.chain([at("", &self.beside)]);
        named.chain(beside).chain(spots).flatten().collect()
    }

    /// The places of those that `asked` has too.
    pub fn also_in(&self, asked: &Self, moved: &Moved) -> Vec<usize> {
        let Compared { new, unsure, .. } = self.compare(asked, moved);
        let unsure = unsure.into_iter().map(|(at, _)| at);
        let others: HashSet<usize> = new.into_iter().chain(unsure).collect();
        let places = self.failures().map(|(at, _)| at);
        places.filter(|at| !others.contains(at)).collect()
    }

    /// The places of those that `own` has too. A test that fails still is the same whatever it says.
    pub fn still(&self, own: &Self, moved: &Moved) -> Vec<usize> {
        if self.count() == 0 || own.count() == 0 {
            // Nothing tells it apart from another failure of the same check.
            let are_whole = self.count() == 0 && own.count() == 0;
            let is_same = are_whole && self.since(own, moved) == Difference::default();
            return if is_same { self.places() } else { Vec::new() };
        }
        match self.stops_early {
            true => self.also_in(own, &moved.by_name()),
            false => self.also_in(own, moved),
        }
    }

    /// The names of those in `before` that are no longer here. None when some of the output was lost.
    pub fn missing(&self, before: &Self, moved: &Moved) -> Vec<String> {
        if self.cut {
            return Vec::new();
        }
        let mut left = self.compare(before, moved).left;
        let is_left = |(_, seen): &(usize, &Seen)| {
            let some = left.get_mut(&seen.finding);
            some.is_some_and(|some| some.pop().is_some())
        };
        let missing = before.failures().filter(is_left);
        missing.map(|(_, seen)| seen.finding.name()).collect()
    }

    /// The names of those at these places.
    pub fn names(&self, some: &[usize]) -> Vec<String> {
        let seen = some.iter().filter_map(|at| self.seen.get(*at));
        seen.map(|seen| seen.finding.name()).collect()
    }

    /// The names of the failed tests. Groups only when nothing in them is named.
    pub fn tests(&self) -> Vec<&str> {
        let tests = || self.seen.iter().filter(|seen| seen.finding.file.is_none());
        let has_single = tests().any(|seen| !seen.is_group);
        let named = tests().filter(|seen| !(has_single && seen.is_group));
        named.map(|seen| &*seen.finding.message).collect()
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
            out.push_str(&seen.said);
        }
        out
    }
}

/// Two runs of a check, problem by problem.
#[derive(Default)]
struct Compared<'a> {
    /// The places of those that are only in the later one.
    new: Vec<usize>,
    /// Of those that may have been there before or not, and why nobody knows.
    unsure: Vec<(usize, &'static str)>,
    /// Those that are only in the earlier one.
    left: HashMap<&'a Finding, Vec<&'a Seen>>,
}

/// The lines of code that these lines name, but for those of others.
fn spots(lines: &[&str]) -> BTreeSet<Spot> {
    let own = lines
        .iter()
        .filter(|line| !reason::is_of_others(line.trim()));
    own.flat_map(|line| Spot::all_in(line)).collect()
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

struct Reader<'a> {
    lines: &'a [&'a str],
    seen: Vec<Seen>,
    /// The lines that are about one of `seen`, or a note beside it.
    taken: Vec<bool>,
}

impl Reader<'_> {
    fn add(&mut self, at: Option<(&str, Option<usize>)>, message: &str, lines: Range<usize>) {
        let (file, message) = (at.map(|(file, _)| clean(file)), plain(message));
        let spot = at.and_then(|(file, line)| Some(Spot::new(file, line?)));
        self.taken[lines.clone()].fill(true);
        let start = message.trim_start_matches(['⚠', ' ']);
        let warning = start.starts_with("warning") || message.starts_with('⚠');
        let below = self
            .lines
            .get(lines.start + 1..lines.end)
            .unwrap_or_default();
        let below = below.iter().filter(|line| !ARROW.is_match(line));
        let reason = reason::of(below.copied());
        let finding = Finding { file, message };
        self.seen.push(Seen {
            finding,
            warning,
            at: spot.into_iter().collect(),
            lines,
            reason,
            said: String::new(),
            is_group: false,
        });
    }

    /// A failed test, which is named at these places.
    fn add_test(&mut self, name: &str, places: &[usize]) {
        let lines = self.lines;
        let mut said: Vec<&str> = Vec::new();
        let mut beside: Vec<&str> = Vec::new();
        let mut is_group = false;
        for &at in places {
            said.extend(reason::below(lines, at));
            // pytest: `FAILED a.py::test_x - assert 1 == 2`.
            let why = lines[at].split_once(" - ").map(|(_, why)| why);
            beside.extend(why.filter(|_| lines[at].starts_with("FAILED ")));
            // `FAIL a.test.js` stands for all tests in the file.
            let suite = lines[at].trim_start().strip_prefix("FAIL");
            let whole_file = suite.is_some_and(|rest| rest.starts_with(char::is_whitespace))
                && !name.contains(['>', '›']);
            is_group |= whole_file || reason::is_group(lines, at);
        }
        let details = details(lines, name);
        said.extend(details.lines());
        let reason = reason::of(said.iter().copied().chain(beside));
        let shown = said.iter().filter(|line| !line.trim().is_empty());
        let shown = shown.map(|line| format!("{line}\n")).collect();
        let first = places.first().copied().unwrap_or_default();
        let above = first.checked_sub(1);
        let start = above.filter(|above| NAMELESS.is_match(lines[*above]));
        self.add(None, name, start.unwrap_or(first)..first + 1);
        if let Some(seen) = self.seen.last_mut() {
            (seen.reason, seen.said, seen.is_group) = (reason, shown, is_group);
            if !is_group {
                // minitest gives the line beside the name.
                let named = places.iter().map(|at| lines[*at]);
                let all: Vec<&str> = said.into_iter().chain(named).collect();
                seen.at = spots(&all);
            }
        }
    }

    fn tests(&mut self) {
        let mut found: Vec<(String, Vec<usize>)> = Vec::new();
        let mut repeated: HashMap<String, usize> = HashMap::new();
        for (at, line) in self.lines.iter().enumerate() {
            let name = |pattern: &Regex, line: &str| {
                let found = pattern.captures(line)?;
                let group = found.iter().skip(1).flatten().next()?;
                Some(group.as_str().trim().to_owned())
            };
            if let Some(name) = name(&TEST_ONCE, line) {
                found.push((name, vec![at]));
                continue;
            }
            let below = self.lines.get(at + 1).filter(|_| NAMELESS.is_match(line));
            let again = match below {
                Some(below) => name(&BELOW, below).map(|name| (name, at + 1)),
                None => name(&TEST_AGAIN, line).map(|name| (name, at)),
            };
            let Some((name, at)) = again else { continue };
            if line.trim() == HEADING {
                continue;
            }
            // TAP: a test that is known not to work yet.
            if name.contains("# TODO") || name.contains("# SKIP") {
                continue;
            }
            match repeated.get(&name) {
                Some(first) => found[*first].1.push(at),
                None => {
                    repeated.insert(name.clone(), found.len());
                    found.push((name, vec![at]));
                }
            }
        }
        for (name, places) in found {
            self.add_test(&name, &places);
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
                let get = |name| found.name(name).map_or("", |part| part.as_str());
                let number = get("line").parse::<usize>().ok();
                Some(((get("file").to_owned(), number), get("what").to_owned()))
            };
            let is_named = |((file, _), _): &((String, _), String)| is_file(file);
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
            } else if let Some((file, message)) = part(&BRACKETS).filter(is_named) {
                Some((file, message, at))
            } else if let Some((file, message)) = part(&PLACE).filter(is_named) {
                Some((file, message, at))
            } else if let Some(((_, number), message)) = part(&LISTED) {
                let file: Option<String> = listed_in.clone();
                file.map(|file| ((file, number), message, at))
            } else if let Some((file, _)) = part(&UNFORMATTED).filter(is_named) {
                Some((file, NOT_FORMATTED.to_owned(), at))
            } else if is_file(line.trim()) {
                listed_in = Some(line.trim().to_owned());
                let file = (line.trim().to_owned(), None);
                list.then(|| (file, NOT_FORMATTED.to_owned(), at))
            } else {
                None
            };
            let Some(((file, number), message, start)) = found else {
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
                self.add(Some((&file, number)), &message, start..end);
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

/// A complaint or the name of a test, without what an edit elsewhere changes.
pub(super) fn plain(message: &str) -> String {
    let message = LINE_NUMBER.replace_all(message.trim(), "line #");
    message.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn clean(file: &str) -> String {
    let file = file.trim();
    file.strip_prefix("./").unwrap_or(file).to_owned()
}

/// Whether this can be the name of a file: `12:30:01 started` is a time and `127.0.0.1:80` an address.
pub(super) fn is_file(name: &str) -> bool {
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
            is_chain: false,
        };
        Findings::read(&output, rung, &[Path::new("/work/app")], false)
    }

    /// What `after` has that `before` has not, as text.
    fn new(rung: Rung, before: &str, after: &str) -> String {
        let after = read(rung, after);
        let Difference { new, unsure } = after.since(&read(rung, before), &Moved::default());
        match (new.is_empty(), unsure.is_empty()) {
            (false, _) => after.about(&new),
            (true, true) => "Nothing".into(),
            (true, false) => format!("Unclear {unsure:?}"),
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
                [
                    "Found 1 error in 1 file (checked 3 source files)\n",
                    "Found 2 errors in 1 file (checked 2 source files)\n",
                ],
            ),
            (
                Rung::Diagnostics,
                "/work/app/a.py\n  /work/app/a.py:1:5 - error: \"x\" is not defined (reportUndefinedVariable)\n1 error, 0 warnings, 0 informations\n",
                "/work/app/a.py\n  /work/app/a.py:7:5 - error: \"x\" is not defined (reportUndefinedVariable)\n",
                "  /work/app/a.py:9:1 - error: \"y\" is not defined (reportUndefinedVariable)\n",
                [
                    "1 error, 0 warnings, 0 informations\n",
                    "2 errors, 0 warnings, 0 informations\n",
                ],
            ),
            (
                Rung::Diagnostics,
                "src/a.ts(3,5): error TS2322: Type 'string' is not assignable to type 'number'.\n  The error is in 'b'.\n",
                "src/a.ts(30,5): error TS2322: Type 'string' is not assignable to type 'number'.\n  The error is in 'b'.\n",
                "src/a.ts(40,5): error TS2304: Cannot find name 'z'.\n",
                ["", ""],
            ),
            (
                Rung::Diagnostics,
                "error[E0308]: mismatched types\n --> src/a.rs:2:18\n  |\n2 |     let a: i32 = \"\";\n  |                  ^^ expected `i32`, found `&str`\n\nerror: could not compile `app` (lib) due to 1 previous error\n",
                "error[E0308]: mismatched types\n  --> src/a.rs:12:18\n   |\n12 |     let a: i32 = \"\";\n   |                  ^^ expected `i32`, found `&str`\n\n",
                "error[E0425]: cannot find value `z` in this scope\n  --> src/b.rs:1:1\n   |\n1  | z\n   | ^ not found in this scope\n",
                [
                    "\nerror: could not compile `app` (lib test) due to 1 previous error; 1 warning emitted\n",
                    "\nerror: could not compile `app` (lib test) due to 2 previous errors; 1 warning emitted\n",
                ],
            ),
            (
                Rung::Lint,
                "F401 [*] `os` imported but unused\n --> a.py:1:8\n  |\n1 | import os\n  |        ^^\n\nFound 1 error.\n",
                "F401 [*] `os` imported but unused\n --> a.py:5:8\n  |\n5 | import os\n  |        ^^\n\n",
                "a.py:9:1: E711 Comparison to `None`\n",
                ["Found 1 error.\n", "Found 2 errors.\n"],
            ),
            (
                Rung::Lint,
                "\n/work/app/a.js\n  1:10  error  'x' is defined but never used  no-unused-vars\n\n✖ 1 problem (1 error, 0 warnings)\n",
                "\n/work/app/a.js\n  8:10  error  'x' is defined but never used  no-unused-vars\n",
                "  9:1  error  'y' is not defined  no-undef\n",
                [
                    "\n✖ 1 problem (1 error, 0 warnings)\n",
                    "\n✖ 2 problems (2 errors, 0 warnings)\n",
                ],
            ),
            (
                Rung::Format,
                "Diff in /work/app/src/a.rs:1:\n-fn  a() {}\n+fn a() {}\n",
                "Diff in /work/app/src/a.rs:9:\n-fn  a() {}\n+fn a() {}\n",
                "Diff in /work/app/src/a.rs:20:\n-fn  b() {}\n+fn b() {}\n",
                ["", ""],
            ),
            (
                Rung::Format,
                "Would reformat: a.py\n1 file would be reformatted\n",
                "Would reformat: a.py\n",
                "Would reformat: b.py\n",
                [
                    "1 file would be reformatted\n",
                    "2 files would be reformatted\n",
                ],
            ),
            (
                Rung::Test,
                "running 2 tests\ntest tests::old ... FAILED\ntest tests::fine ... ok\n\nfailures:\n\n---- tests::old stdout ----\n\nthread 'tests::old' (4711) panicked at src/a.rs:5:9:\nassertion `left == right` failed\n  left: 1\n right: 2\nnote: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n\n\nfailures:\n    tests::old\n\ntest result: FAILED. 1 passed; 1 failed; finished in 0.00s\n",
                "running 3 tests\ntest tests::added ... ok\ntest tests::old ... FAILED\n",
                "test tests::fresh ... FAILED\n",
                [
                    "\nfailures:\n\n---- tests::old stdout ----\n\nthread 'tests::old' (4910) panicked at src/a.rs:25:9:\nassertion `left == right` failed\n  left: 1\n right: 2\n\n\nfailures:\n    tests::old\n\ntest result: FAILED. 2 passed; 1 failed; finished in 0.02s\n",
                    "\nfailures:\n\n---- tests::old stdout ----\n\nthread 'tests::old' (4910) panicked at src/a.rs:25:9:\nassertion `left == right` failed\n  left: 1\n right: 2\n\n\nfailures:\n    tests::fresh\n    tests::old\n\ntest result: FAILED. 1 passed; 2 failed; finished in 0.02s\n",
                ],
            ),
            (
                Rung::Test,
                "____ test_old ____\n\n    def test_old():\n>       assert 1 == 2\nE       assert 1 == 2\n\ntests/test_a.py:5: AssertionError\n==== short test summary info ====\nFAILED tests/test_a.py::test_old - assert 1 == 2\n==== 1 failed in 0.02s ====\n",
                "____ test_old ____\n\n    def test_old():\n>       assert 1 == 2\nE       assert 1 == 2\n\ntests/test_a.py:7: AssertionError\n==== short test summary info ====\nFAILED tests/test_a.py::test_old - assert 1 == 2\n",
                "FAILED tests/test_a.py::test_fresh - assert 3 == 4\n",
                [
                    "==== 1 failed, 1 passed in 0.12s ====\n",
                    "==== 2 failed in 0.05s ====\n",
                ],
            ),
            (
                Rung::Test,
                "======================================================================\nFAIL: test_old (test_a.T.test_old)\n----------------------------------------------------------------------\nTraceback (most recent call last):\n  File \"/work/app/test_a.py\", line 3, in test_old\n    self.assertEqual(1, 2)\n    ~~~~~~~~~~~~~~~~^^^^^^\nAssertionError: 1 != 2\n\n----------------------------------------------------------------------\nRan 3 tests in 0.001s\n\nFAILED (failures=1)\n",
                "FAIL: test_old (test_a.T.test_old)\n----------------------------------------------------------------------\nTraceback (most recent call last):\n  File \"/work/app/test_a.py\", line 13, in test_old\n    self.assertEqual(1, 2)\nAssertionError: 1 != 2\n\n",
                "ERROR: test_fresh (test_a.T.test_fresh)\n",
                [
                    "----------------------------------------------------------------------\nRan 4 tests in 0.004s\n\nFAILED (failures=1)\n",
                    "----------------------------------------------------------------------\nRan 4 tests in 0.004s\n\nFAILED (failures=1, errors=1)\n",
                ],
            ),
            (
                Rung::Test,
                "--- FAIL: TestOld (0.00s)\n    a_test.go:9: got 1\nFAIL\nFAIL\texample.com/a\t0.002s\n",
                "--- FAIL: TestOld (0.01s)\n    a_test.go:19: got 1\n",
                "--- FAIL: TestFresh (0.00s)\n",
                [
                    "FAIL\nFAIL\texample.com/a\t0.004s\n",
                    "FAIL\nFAIL\texample.com/a\t0.004s\n",
                ],
            ),
            (
                Rung::Test,
                " ❯ src/a.test.ts (1 test | 1 failed) 5ms\n   × sum > old 4ms\n     → expected 1 to be 2 // Object.is equality\n\n⎯⎯⎯ Failed Tests 1 ⎯⎯⎯\n\n FAIL  src/a.test.ts > sum > old\nAssertionError: expected 1 to be 2 // Object.is equality\n\n- Expected\n+ Received\n\n- 2\n+ 1\n\n ❯ src/a.test.ts:5:13\n      4| it('old', () => {\n      5|   expect(1).toBe(2)\n       |             ^\n\n⎯⎯⎯[1/1]⎯\n\n Test Files  1 failed (1)\n      Tests  1 failed (1)\n",
                " FAIL  src/a.test.ts > sum > old\nAssertionError: expected 1 to be 2 // Object.is equality\n\n- Expected\n+ Received\n\n- 2\n+ 1\n\n ❯ src/a.test.ts:15:13\n\n",
                " FAIL  src/a.test.ts > sum > fresh\n",
                [
                    "\n Test Files  1 failed (1)\n      Tests  1 failed | 1 passed (2)\n",
                    "\n Test Files  1 failed (1)\n      Tests  2 failed (2)\n",
                ],
            ),
            (
                Rung::Test,
                "FAIL ./a.test.js\n  sum\n    ✕ old (2 ms)\n\n  ● sum › old\n\n    expect(received).toBe(expected) // Object.is equality\n\n    Expected: 4\n    Received: 3\n\n    > 2 |   expect(sum(1, 2)).toBe(4);\n        |                     ^\n\n      at Object.toBe (a.test.js:2:21)\n\nTests:       1 failed, 1 total\n",
                "FAIL ./a.test.js\n  sum\n    ✓ added (1 ms)\n    ✕ old (3 ms)\n\n  ● sum › old\n\n    expect(received).toBe(expected) // Object.is equality\n\n    Expected: 4\n    Received: 3\n\n    > 9 |   expect(sum(1, 2)).toBe(4);\n        |                     ^\n\n      at Object.toBe (a.test.js:9:21)\n\n",
                "  ● sum › fresh\n",
                [
                    "\nTests:       1 failed, 1 passed, 2 total\n",
                    "\nTests:       2 failed, 1 passed, 3 total\n",
                ],
            ),
            (
                Rung::Test,
                "  sum\n    1) old\n\n  0 passing (3ms)\n  1 failing\n\n  1) sum\n       old:\n\n      AssertionError: 3 == 4\n      + expected - actual\n\n      -3\n      +4\n\n      at Context.<anonymous> (a.js:4:10)\n",
                "  sum\n    ✔ added\n    1) old\n\n  1 passing (4ms)\n  1 failing\n\n  1) sum\n       old:\n\n      AssertionError: 3 == 4\n      + expected - actual\n\n      -3\n      +4\n\n      at Context.<anonymous> (a.js:14:10)\n\n",
                "    2) fresh\n",
                ["", ""],
            ),
            (
                Rung::Test,
                "✖ old (0.58ms)\n▶ group\n  ✖ inner (0.77ms)\n✖ group (0.96ms)\nℹ tests 2\nℹ pass 0\nℹ fail 2\nℹ duration_ms 61.1\n\n✖ failing tests:\n\ntest at a.test.js:2:22\n✖ old (0.58ms)\n  AssertionError [ERR_ASSERTION]: 1 == 2\n      at TestContext.<anonymous> (/work/app/a.test.js:2:40)\n      at Test.start (node:internal/test_runner/test:1307:17)\n      at new Promise (<anonymous>) {\n    generatedMessage: true,\n    actual: 1,\n    expected: 2\n  }\n\ntest at a.test.js:3:29\n✖ inner (0.77ms)\n  Error: boom\n      at TestContext.<anonymous> (/work/app/a.test.js:3:50) {\n    code: 'X'\n  }\n",
                "✔ added (0.2ms)\n✖ old (1.6ms)\n▶ group\n  ✖ inner (0.7ms)\n✖ group (0.9ms)\n",
                "✖ fresh (0.2ms)\n",
                [
                    "ℹ tests 3\nℹ pass 1\nℹ fail 2\nℹ duration_ms 55.1\n\n✖ failing tests:\n\ntest at a.test.js:12:22\n✖ old (1.6ms)\n  AssertionError [ERR_ASSERTION]: 1 == 2\n      at TestContext.<anonymous> (/work/app/a.test.js:12:40)\n      at async Test.processPendingSubtests (node:internal/test_runner/test:1019:18) {\n    generatedMessage: true,\n    actual: 1,\n    expected: 2\n  }\n\ntest at a.test.js:13:29\n✖ inner (0.7ms)\n  Error: boom\n      at TestContext.<anonymous> (/work/app/a.test.js:13:50) {\n    code: 'X'\n  }\n",
                    "ℹ tests 3\nℹ pass 0\nℹ fail 3\n",
                ],
            ),
            (
                Rung::Test,
                "  1) Failure:\nTestCart#test_old [test/cart_test.rb:6]:\nExpected: 3\n  Actual: 2\n\n2 runs, 2 assertions, 1 failures, 0 errors, 0 skips\n",
                "  1) Failure:\nTestCart#test_old [test/cart_test.rb:16]:\nExpected: 3\n  Actual: 2\n\n",
                "  2) Error:\nTestCart#test_fresh:\n",
                [
                    "4 runs, 4 assertions, 1 failures, 0 errors, 0 skips\n",
                    "4 runs, 4 assertions, 1 failures, 1 errors, 0 skips\n",
                ],
            ),
        ];
        for (rung, before, moved, fresh, [quiet, more]) in same {
            let quiet = new(rung, before, &format!("{moved}{quiet}"));
            assert_eq!(quiet, "Nothing", "{before}");
            let more = new(rung, before, &format!("{moved}{fresh}{more}"));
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
        assert_eq!(new(Rung::Lint, "a.py:9: warning: Old\n", only), only);
    }

    #[test]
    fn a_problem_goes_with_its_file_when_that_is_renamed() {
        let before = read(Rung::Lint, "old.py:1: error: Bad\n");
        let after = read(Rung::Lint, "new.py:1: error: Bad\n");
        let dir = tempfile::tempdir().unwrap();
        let moved = Moved::anywhere(dir.path());
        assert_eq!(after.since(&before, &moved), Difference::default());
        std::fs::write(dir.path().join("old.py"), "").unwrap();
        let said = after.since(&before, &moved);
        assert_eq!(said.new, [0], "the old file is still there");
    }

    #[test]
    fn what_is_not_understood_is_not_called_old() {
        let lint = |before, after| new(Rung::Lint, before, after);
        let old = "a.py:1: error: Bad\n";
        let crash = "a.py:1: error: Bad\nfatal: the plugin could not be loaded\n";
        assert!(lint(old, crash).starts_with("Unclear"));
        assert_eq!(
            lint("3 things wrong in 0.1s\n", "3 things wrong in 0.2s\n"),
            "Nothing"
        );
        assert!(lint("1 problems found\n", "4 problems found\n").starts_with("Unclear"));
        assert!(lint("wrong\n", "wrong\nwrong\n").starts_with("Unclear"));
        assert!(lint("something is wrong\n", "another thing is wrong\n").starts_with("Unclear"));

        let mut cut = read(Rung::Lint, old);
        cut.cut = true;
        let whole = read(Rung::Lint, old);
        assert_eq!(cut.since(&whole, &Moved::default()).unsure.len(), 1);
        let more = read(Rung::Lint, "a.py:1: error: Bad\nb.py:1: error: Bad\n");
        assert_eq!(more.since(&cut, &Moved::default()).unsure.len(), 2);
    }

    #[test]
    fn what_says_nothing_about_a_failure_proves_nothing() {
        for silent in ["", "checking\n", "3 files\n0 errors, 0 warnings\n"] {
            assert!(
                new(Rung::Lint, silent, silent).starts_with("Unclear"),
                "{silent}"
            );
        }
        for unexplained in ["test a::old ... FAILED\n", "FAILED test_a.py::old\n"] {
            let said = new(Rung::Test, unexplained, unexplained);
            assert!(said.contains("does not say why"), "{said}");
        }
    }

    #[test]
    fn what_is_unclear_about_one_failure_is_no_doubt_about_the_others() {
        let run = |why: &str| {
            let text = format!("FAILED t.py::one - {why}\nFAILED t.py::two - boom\n");
            read(Rung::Test, &text)
        };
        let said = run("left: 3").since(&run("left: 1"), &Moved::default());
        assert!(said.new.is_empty());
        assert_eq!(said.unsure.keys().collect::<Vec<_>>(), [&0]);
    }

    #[test]
    fn the_same_test_that_fails_for_another_reason_is_not_called_old() {
        let node = |why: &str| {
            format!(
                "✖ cart (0.5ms)\nℹ fail 1\n\n✖ failing tests:\n\n✖ cart (0.5ms)\n  AssertionError: {why}\n"
            )
        };
        let cargo = |why: &str| {
            format!(
                "test cart ... FAILED\n\nfailures:\n\n---- cart stdout ----\n\n{why}\n\nfailures:\n    cart\n"
            )
        };
        let pytest = |why: &str| format!("FAILED test_a.py::cart - {why}\n");
        let python = |why: &str| {
            format!(
                "FAIL: cart (a.T.cart)\n----------\nTraceback:\nAssertionError: {why}\n\n----------\n"
            )
        };
        let go = |why: &str| format!("--- FAIL: TestCart (0.00s)\n    a_test.go:9: {why}\nFAIL\n");
        let runners: [&dyn Fn(&str) -> String; 5] = [&node, &cargo, &pytest, &python, &go];
        for runner in runners {
            let run = |before: &str, after: &str| new(Rung::Test, &runner(before), &runner(after));
            for (before, after) in [
                ("old: f gives 1", "g is broken"),
                ("left: 1, right: 2", "left: 3, right: 2"),
                (
                    "expected 2026-01-01T10:00:00Z",
                    "expected 2026-01-05T10:00:00Z",
                ),
            ] {
                let said = run(before, after);
                assert!(said.contains("another reason"), "{}: {said}", runner(after));
            }
            for same in ["took 3.5ms", "at /tmp/a1/b in a.rs:7:3"] {
                let other = same.replace("3.5", "8.1").replace("7:3", "17:5");
                assert_eq!(run(same, &other), "Nothing", "{}", runner(&other));
            }
        }
    }

    #[test]
    fn another_value_is_no_difference_only_where_it_is_another_one_in_each_run() {
        let run = |id: &str, count: &str| {
            let text =
                format!("FAIL: cart (a.T.cart)\nError: order {id}\nexpected {count} items\n");
            read(Rung::Test, &text)
        };
        let moved = Moved::default();
        let (now, again) = (run("4f0c11aa", "3"), run("99e1d0bb", "3"));
        assert!(now.agrees_with(&again));
        for (count, expected) in [("3", true), ("5", false)] {
            let mut before = run("1234abcd", count);
            assert_eq!(now.since(&before, &moved).unsure.len(), 1);
            before.learn_from(&now, &again);
            let same = now.since(&before, &moved) == Difference::default();
            assert_eq!(same, expected, "{count}");
        }
    }

    #[test]
    fn another_line_is_no_difference_only_where_it_is_another_one_in_each_run() {
        let run = |line: usize| {
            let text =
                format!("test cart ... FAILED\n---- cart stdout ----\nboom at a.rs:{line}:3\n");
            read(Rung::Test, &text)
        };
        let moved = Moved::unknown(Path::new("."));
        let (now, again) = (run(3), run(9));
        assert!(now.agrees_with(&again));
        let mut before = run(5);
        let said = now.since(&before, &moved);
        assert!(said.unsure[&0].contains("nobody knows"), "{said:?}");
        before.learn_from(&now, &now);
        assert_eq!(now.since(&before, &moved).unsure.len(), 1);
        before.learn_from(&now, &again);
        assert_eq!(now.since(&before, &moved), Difference::default());
    }

    #[test]
    fn a_runner_that_counts_more_than_it_names_is_not_believed() {
        let run = |count: usize| format!("FAILED test_a.py::cart - boom\n{count} failed in 0.1s\n");
        assert_eq!(new(Rung::Test, &run(1), &run(1)), "Nothing");
        let said = new(Rung::Test, &run(1), &run(2));
        assert!(said.contains("counts more"), "{said}");
    }

    /// What a run did not get to is not proved to have been fine.
    #[test]
    fn what_could_not_run_or_be_seen_before_is_unclear_afterwards() {
        const NODE: &str = "✖ vat (1ms)\n  AssertionError: 20 is not 19\n      at TestContext.<anonymous> (sum.test.js:9:3)\n";
        const VAT: &str = "test vat ... FAILED\n";
        const START: &str = "error: test failed, to rerun pass `--test start`\n";
        for (rung, before, after) in [
            (
                Rung::Test,
                "✖ sum.test.js (4ms)\n  SyntaxError: no export\n",
                NODE,
            ),
            (
                Rung::Test,
                "FAIL sum.test.js\n  ● Test suite failed to run\n\n    Cannot find module './x'\n",
                "FAIL sum.test.js\n  ● vat\n\n    expected 19\n\n      at Object.<anonymous> (sum.test.js:9:3)\n",
            ),
            (
                Rung::Test,
                " FAIL  src/sum.test.ts [ src/sum.test.ts ]\nError: Failed to resolve import\n",
                " FAIL  src/sum.test.ts > vat\nAssertionError: expected 20 to be 19\n",
            ),
            (
                Rung::Test,
                "ERROR test_a.py - ImportError: no x\n!!!! Interrupted: 1 error during collection !!!!\n",
                "FAILED test_b.py::test_vat - assert 20 == 19\n",
            ),
            (
                Rung::Test,
                "ERROR: test_a (unittest.loader._FailedTest.test_a)\nImportError: no x\n",
                "FAIL: test_vat (test_a.T.test_vat)\nAssertionError: 20 != 19\n",
            ),
            (
                Rung::Test,
                "error[E0432]: unresolved import `x`\n --> src/a.rs:1:5\nerror: could not compile `app` (lib test) due to 1 previous error\n",
                VAT,
            ),
            (
                Rung::Test,
                "test old ... FAILED\nerror: test failed, to rerun pass `--lib`\n",
                "test vat ... FAILED\nerror: test failed, to rerun pass `--test start`\n",
            ),
            (
                Rung::Test,
                "--- FAIL: TestOld (0.00s)\npanic: boom [recovered]\nFAIL\tx.org/a\t0.1s\n",
                "--- FAIL: TestVat (0.00s)\n    a_test.go:9: got 20\nFAIL\nFAIL\tx.org/a\t0.1s\n",
            ),
            (Rung::Test, "Error: the database is not there\n", VAT),
            (
                Rung::Diagnostics,
                "error: expected one of `;`, found `x`\n --> src/a.rs:1:5\n",
                "error[E0432]: unresolved import `y`\n --> src/b.rs:2:5\n",
            ),
            (
                Rung::Diagnostics,
                "error[E0432]: unresolved import `x`\n --> src/a.rs:1:5\n",
                "error[E0308]: mismatched types\n --> src/b.rs:2:18\n",
            ),
            (
                Rung::Diagnostics,
                "error[E0308]: mismatched types\n --> src/a.rs:1:5\n",
                "error[E0382]: use of moved value: `x`\n --> src/a.rs:9:5\n",
            ),
            (
                Rung::Diagnostics,
                "src/a.ts(3,5): error TS1005: ';' expected.\n",
                "src/b.ts(3,5): error TS2322: Type 'string' is not assignable to type 'number'.\n",
            ),
            (
                Rung::Diagnostics,
                "a.py:1: error: Invalid syntax  [syntax]\n",
                "b.py:4: error: Name \"x\" is not defined  [name-defined]\n",
            ),
            (
                Rung::Lint,
                "\n/work/app/a.js\n  1:10  error  Parsing error: Unexpected token\n",
                "\n/work/app/a.js\n  4:10  error  'x' is defined but never used  no-unused-vars\n",
            ),
        ] {
            let why = new(rung, before, after);
            assert!(
                why.starts_with("Unclear") && why.contains("could not"),
                "{why}\n{before}"
            );
        }

        // It was as far then, or what kept it from that is known to be about something else.
        let far = format!("test vat ... ok\ntest old ... FAILED\n{START}");
        for (rung, before, after) in [
            (
                Rung::Test,
                "✖ other.test.js (4ms)\n  SyntaxError: no export\n",
                NODE,
            ),
            (
                Rung::Test,
                &*far,
                "test vat ... FAILED\nerror: test failed, to rerun pass `--lib`\n",
            ),
            (
                Rung::Test,
                "test old ... FAILED\nerror: test failed, to rerun pass `--lib`\n",
                "test vat ... FAILED\nerror: test failed, to rerun pass `--lib`\n",
            ),
            (
                Rung::Lint,
                "\n/work/app/b.js\n  1:10  error  Parsing error: Unexpected token\n",
                "\n/work/app/a.js\n  4:10  error  'x' is defined but never used  no-unused-vars\n",
            ),
            (
                Rung::Diagnostics,
                "error[E0382]: use of moved value: `x`\n --> src/a.rs:9:5\n",
                "error[E0308]: mismatched types\n --> src/a.rs:1:5\n",
            ),
        ] {
            let found = new(rung, before, after);
            assert!(
                !found.starts_with("Unclear") && found != "Nothing",
                "{found}\n{before}"
            );
        }
    }

    #[test]
    fn words_without_a_cause_do_not_make_two_failures_the_same() {
        for words in [
            "something is wrong",
            "Error: the check failed",
            "2 errors found",
            "make: *** [Makefile:3: test] Error 1",
            "npm error command failed\nnpm error code 1",
            "FAILED",
            "Something is broken!",
        ] {
            assert!(
                new(Rung::Test, words, words).starts_with("Unclear"),
                "{words}"
            );
        }
        for words in [
            "error: the lamp is broken",
            "expected 3, got 4",
            "Error: cannot read config.json",
            "error: broken",
        ] {
            assert_eq!(new(Rung::Test, words, words), "Nothing", "{words}");
        }
    }

    #[test]
    fn a_heading_over_the_failed_tests_is_none_of_them() {
        let said = read(
            Rung::Test,
            "✖ cart (0.5ms)\nℹ fail 1\n\n✖ failing tests:\n\ntest at a.js:2:1\n✖ cart (0.5ms)\n  Error: no\n",
        );
        assert_eq!(
            (said.count(), said.names(&said.places())),
            (1, vec!["cart".to_owned()])
        );
    }

    #[test]
    fn a_folder_is_taken_out_of_every_way_to_write_it() {
        let folder = Path::new("/work/My App");
        let text = "at file:///work/My%20App/a.js:3\nin /work/My App/b.js\ncwd /work/My App\n/work/My Apples/c\n";
        assert_eq!(
            reason::without_folder(text, folder),
            "at file://a.js:3\nin b.js\ncwd .\n/work/My Apples/c\n"
        );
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
        let before = "FAILED t/test_b.py::test_old - assert 0\n";
        assert!(new(Rung::Test, before, after).contains("E   assert 1 == 2"));
    }
}
