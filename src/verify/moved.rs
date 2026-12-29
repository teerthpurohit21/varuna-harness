//! Where the lines of earlier files are now. A change moves all lines below it, so the number of a line
//! says nothing about whether two complaints are about the same one.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use similar::{Algorithm, DiffOp, capture_diff_slices_deadline};

use super::findings::{Findings, pattern};
use crate::Result;
use crate::permissions::{Place, State};
use crate::workspace::{Workspace, slashed};

/// A line of code, as a check names it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub(super) struct Spot {
    /// With `/`. From the folder that the check ran in, from the top of the project, or only its end.
    pub file: String,
    pub line: usize,
}

// `a.rs:3:5`, `a.ts(3,5)`, `File "a b.py", line 3`, `a.sh: line 3`, `a.cs:line 3`.
pattern!(
    SPOT,
    r#""(?P<quoted>[^"]+)", line (?P<n1>\d+)|(?P<file>[^\s'"`()\[\]<>,;|=]*?(?:\.[A-Za-z]\w*|\b(?:Make|Docker)file))(?:(?::|: ?line |, line )(?P<n2>\d+)\b|\((?P<n3>\d+),\d+\))"#
);

impl Spot {
    pub fn new(file: &str, line: usize) -> Self {
        let file = file.trim().replace('\\', "/");
        let file = file.strip_prefix("file://").unwrap_or(&file);
        let file = file.strip_prefix("./").unwrap_or(file).to_owned();
        Self { file, line }
    }

    pub fn all_in(line: &str) -> impl Iterator<Item = Self> {
        SPOT.captures_iter(line).filter_map(|found| {
            let get = |names: &[&str]| names.iter().find_map(|name| found.name(name));
            let file = get(&["quoted", "file"])?.as_str();
            let line = get(&["n1", "n2", "n3"])?.as_str().parse().ok()?;
            let spot = Self::new(file, line);
            // An address on the net.
            (!spot.file.contains("://")).then_some(spot)
        })
    }
}

/// More files that a name can stand for say nothing.
const MAX_CALLED_SO: usize = 16;
/// Each renamed file is compared with each new one, so not more pairs than this.
const MAX_RENAMED: usize = 64;
/// For all files together. What is left then is compared less exactly.
const LIMIT: Duration = Duration::from_secs(2);

/// Without anything known, each line of a file can be any other.
#[derive(Default)]
pub(super) struct Moved {
    /// Where the check ran.
    dir: Option<PathBuf>,
    known: Option<Known>,
}

struct Known {
    /// The files that a name of the check stands for, from the top of the project.
    files: HashMap<String, Vec<String>>,
    lines: HashMap<(String, String), Lines>,
}

impl Moved {
    /// For complaints whose lines do not matter.
    pub fn anywhere(dir: &Path) -> Self {
        Self {
            dir: Some(dir.to_owned()),
            known: None,
        }
    }

    /// The same for complaints that are known by their names.
    pub fn by_name(&self) -> Self {
        Self {
            dir: self.dir.clone(),
            known: None,
        }
    }

    /// When the earlier files cannot be read.
    pub fn unknown(dir: &Path) -> Self {
        let known = Known {
            files: HashMap::new(),
            lines: HashMap::new(),
        };
        Self {
            dir: Some(dir.to_owned()),
            known: Some(known),
        }
    }

    /// Between `state` and now. Nothing is known of files that the state does not hold.
    pub async fn since(
        state: &State,
        workspace: &Workspace,
        place: &Place,
        dir: &Path,
        (then, now): (&Findings, &Findings),
    ) -> Result<Self> {
        let had = state.files(workspace).await?;
        let root = workspace.root().to_owned();
        let inside = slashed(dir.strip_prefix(&root).unwrap_or(Path::new("")));
        let names = |findings: &Findings| -> BTreeSet<String> {
            findings.spots().map(|spot| spot.file.clone()).collect()
        };
        let (then, now) = (names(then), names(now));
        let called = Called {
            root: &root,
            inside: &inside,
            had: &had,
        };
        let files: HashMap<String, Vec<String>> = then
            .union(&now)
            .map(|name| (name.clone(), called.files(name)))
            .collect();
        let pairs = pairs(&files, &then, &now, &called);
        let olds: BTreeSet<&str> = pairs.iter().map(|(old, _)| old.as_str()).collect();
        let olds: Vec<&str> = olds.into_iter().collect();
        let mut texts = state.texts(workspace, place, &olds).await?;
        texts.retain(|_, text| !text.contains('\0'));
        let lines = tokio::task::spawn_blocking(move || {
            let ends = Instant::now() + LIMIT;
            let compare = |pair: (String, String)| {
                let old = texts.get(&pair.0)?;
                // One that cannot be read is as good as one that nobody has compared.
                let new = std::fs::read(root.join(&pair.1)).ok()?;
                let lines = Lines::between(old, &String::from_utf8_lossy(&new), ends);
                Some((pair, lines))
            };
            pairs.into_iter().filter_map(compare).collect()
        });
        let lines = lines.await.map_err(|error| {
            crate::Error::tool(format!("comparing the earlier files failed: {error}"))
        })?;
        Ok(Self {
            dir: Some(dir.to_owned()),
            known: Some(Known { files, lines }),
        })
    }

    /// Whether the file is no longer there, so that its problems may be in a renamed one.
    pub fn is_gone(&self, file: &str) -> bool {
        let dir = self.dir.as_ref();
        dir.is_some_and(|dir| !dir.join(file).exists())
    }

    /// Whether an earlier line of code is the one that is at `now`. `None` when nobody knows.
    pub fn is_same(&self, then: &Spot, now: &Spot) -> Option<bool> {
        let Some(known) = &self.known else {
            return Some(true);
        };
        let of = |spot: &Spot| known.files.get(&spot.file).map_or(&[][..], Vec::as_slice);
        let mut answers = pairs_of(of(then), of(now)).map(|(old, new)| {
            let lines = known.lines.get(&(old.to_owned(), new.to_owned()))?;
            Some(lines.is_same(then.line, now.line))
        });
        let first = answers.next().flatten();
        let all_say_so = first.is_some() && answers.all(|answer| answer == first);
        match first.filter(|_| all_say_so) {
            // Outside the project, or in no snapshot: the same number is the best that there is.
            None => (then == now).then_some(true),
            known => known,
        }
    }
}

/// Names that stand for the same files are about each of those. Otherwise one was renamed.
fn pairs_of<'a>(
    old: &'a [String],
    new: &'a [String],
) -> impl Iterator<Item = (&'a String, &'a String)> {
    let renamed = old
        .iter()
        .flat_map(move |one| new.iter().map(move |other| (one, other)));
    let is_same = old == new;
    renamed.filter(move |(one, other)| !is_same || one == other)
}

fn pairs(
    files: &HashMap<String, Vec<String>>,
    then: &BTreeSet<String>,
    now: &BTreeSet<String>,
    called: &Called,
) -> BTreeSet<(String, String)> {
    let of = |name: &String| files.get(name).map_or(&[][..], Vec::as_slice);
    let own = |(one, other): (&String, &String)| (one.clone(), other.clone());
    let mut pairs: BTreeSet<_> = then
        .intersection(now)
        .flat_map(|name| pairs_of(of(name), of(name)).map(own))
        .collect();
    let gone = then
        .iter()
        .flat_map(&of)
        .filter(|file| !called.is_there(file));
    let gone: BTreeSet<&String> = gone.collect();
    let came = now
        .iter()
        .flat_map(&of)
        .filter(|file| !called.had.contains(*file));
    let came: BTreeSet<&String> = came.collect();
    let renamed = gone
        .iter()
        .flat_map(|old| came.iter().map(|new| (*old, *new)));
    pairs.extend(renamed.take(MAX_RENAMED).map(own));
    pairs
}

/// Finds the files that a check means.
struct Called<'a> {
    root: &'a Path,
    /// Where it ran.
    inside: &'a str,
    had: &'a HashSet<String>,
}

impl Called<'_> {
    fn is_there(&self, file: &str) -> bool {
        self.root.join(file).is_file()
    }

    fn files(&self, name: &str) -> Vec<String> {
        let here = Path::new(self.inside).join(name);
        for path in [here.as_path(), Path::new(name)] {
            let Some(path) = straight(path) else { continue };
            if self.had.contains(&path) || self.is_there(&path) {
                return vec![path];
            }
        }
        // Go and Java say only how a file is called.
        let name = name.trim_start_matches(['.', '/']);
        let end = format!("/{name}");
        let mut found: Vec<String> = self
            .had
            .iter()
            .filter(|file| *file == name || file.ends_with(&end))
            .take(MAX_CALLED_SO + 1)
            .cloned()
            .collect();
        found.sort();
        found.truncate(if found.len() > MAX_CALLED_SO {
            0
        } else {
            found.len()
        });
        found
    }
}

/// Without `..`, and `None` when it leads out of the project.
fn straight(path: &Path) -> Option<String> {
    use std::path::Component::{CurDir, Normal, ParentDir};
    let mut parts: Vec<&str> = Vec::new();
    for part in path.components() {
        match part {
            Normal(name) => parts.push(name.to_str()?),
            ParentDir => {
                parts.pop()?;
            }
            CurDir => {}
            _ => return None,
        }
    }
    Some(parts.join("/"))
}

enum Lines {
    AsBefore,
    Changed(Changed),
}

/// All lines are counted from 1.
#[derive(Default)]
struct Changed {
    /// Where each line went. Those that are not in it are gone.
    went: HashMap<usize, usize>,
    /// Lines that are gone, and those that came.
    gone: BTreeMap<usize, String>,
    came: BTreeMap<usize, String>,
    /// How many there were and are.
    ends: (usize, usize),
}

impl Lines {
    fn between(old: &str, new: &str, ends: Instant) -> Self {
        // One that is only further in or out is the same.
        let lines = |text: &str| -> Vec<String> {
            text.lines().map(|line| line.trim().to_owned()).collect()
        };
        let (old, new) = (lines(old), lines(new));
        if old == new {
            return Self::AsBefore;
        }
        let mut changed = Changed {
            ends: (old.len(), new.len()),
            ..Changed::default()
        };
        let some = |lines: &[String], from: usize, count: usize| -> Vec<(usize, String)> {
            let part = lines.iter().enumerate().skip(from).take(count);
            part.map(|(at, line)| (at + 1, line.clone())).collect()
        };
        let ops = capture_diff_slices_deadline(Algorithm::Myers, &old, &new, Some(ends));
        for op in ops {
            if let DiffOp::Equal {
                old_index,
                new_index,
                len,
            } = op
            {
                let went = (1..=len).map(|nth| (old_index + nth, new_index + nth));
                changed.went.extend(went);
                continue;
            }
            let (was, is) = (op.old_range(), op.new_range());
            changed.gone.extend(some(&old, was.start, was.len()));
            changed.came.extend(some(&new, is.start, is.len()));
        }
        Self::Changed(changed)
    }

    fn is_same(&self, then: usize, now: usize) -> bool {
        match self {
            Self::AsBefore => then == now,
            Self::Changed(changed) => changed.is_same(then, now),
        }
    }
}

impl Changed {
    fn is_same(&self, then: usize, now: usize) -> bool {
        let went = self.went.get(&then);
        if went == Some(&now) {
            return true;
        }
        // What is wrong with a whole file is said of its first or its last line, whichever that is.
        let is_last = then >= self.ends.0 && now >= self.ends.1;
        let is_first = then <= 1 && now <= 1;
        if (is_first || is_last) && (went.is_some() || then > self.ends.0) {
            return true;
        }
        // It was put elsewhere.
        let (gone, came) = (self.gone.get(&then), self.came.get(&now));
        gone.is_some_and(|line| line.contains(char::is_alphanumeric) && came == Some(line))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_found_again_wherever_a_change_moved_it() {
        let lines = |text: &str| text.split(' ').collect::<Vec<_>>().join("\n");
        let is_same = |old: &str, new: &str, then, now| {
            let ends = Instant::now() + LIMIT;
            Lines::between(&lines(old), &lines(new), ends).is_same(then, now)
        };
        for (old, new, then, now, expected) in [
            ("a b c", "a b c", 2, 2, true),
            ("a b c", "a b c", 2, 3, false),
            ("a b c", "a x b c", 2, 3, true),
            ("a b c", "a x b c", 2, 2, false),
            // Changed, so it is another one.
            ("a b c", "a x c", 2, 2, false),
            // Put elsewhere, or written once more.
            ("a b c d", "a c d b", 2, 4, true),
            ("a b c d", "a b c d b", 2, 5, false),
            ("a } c d", "a c d } }", 2, 5, false),
            // About the whole file.
            ("a b c", "x a b c", 1, 1, true),
            ("a b c", "x b c", 1, 1, false),
            ("a b c", "a b c x", 3, 4, true),
            ("a b c", "a b x", 3, 3, false),
        ] {
            let said = is_same(old, new, then, now);
            assert_eq!(said, expected, "{old} -> {new}: {then} -> {now}");
        }
        let (old, new) = ("if a {\nb\n}", "\t  if a {\n\t\tb\n\t}");
        let lines = Lines::between(old, new, Instant::now() + LIMIT);
        assert!(lines.is_same(2, 2), "only further in");
    }

    #[test]
    fn a_file_is_found_by_the_name_that_a_check_gives_it() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("web/src")).unwrap();
        std::fs::write(root.path().join("web/src/new.ts"), "").unwrap();
        let had = [
            "web/a.ts",
            "a.ts",
            "go/one/x_test.go",
            "go/two/x_test.go",
            "go/two/y_test.go",
        ];
        let had: HashSet<String> = had.map(String::from).into();
        let called = Called {
            root: root.path(),
            inside: "web",
            had: &had,
        };
        for (name, expected) in [
            ("a.ts", &["web/a.ts"][..]),
            ("../a.ts", &["a.ts"]),
            ("web/a.ts", &["web/a.ts"]),
            ("src/new.ts", &["web/src/new.ts"]),
            ("y_test.go", &["go/two/y_test.go"]),
            ("x_test.go", &["go/one/x_test.go", "go/two/x_test.go"]),
            ("two/x_test.go", &["go/two/x_test.go"]),
            ("est.go", &[]),
            ("../../a.py", &[]),
            ("/usr/lib/python3/case.py", &[]),
        ] {
            assert_eq!(called.files(name), expected, "{name}");
        }
    }

    #[test]
    fn lines_of_code_are_read_in_the_words_of_each_program() {
        let spots = |line: &str| -> Vec<String> {
            let spots = Spot::all_in(line);
            spots
                .map(|spot| format!("{} {}", spot.file, spot.line))
                .collect()
        };
        for (line, expected) in [
            ("panicked at src/a.rs:5:9:", "src/a.rs 5"),
            (
                "    at TestContext.<anonymous> (a.test.js:2:40)",
                "a.test.js 2",
            ),
            ("at async file://a%20b.mjs:7:1", "a%20b.mjs 7"),
            (
                "  File \"my tests/test_a.py\", line 3, in test_old",
                "my tests/test_a.py 3",
            ),
            ("tests/test_a.py:5: AssertionError", "tests/test_a.py 5"),
            (
                "TestCart#test_old [test/cart_test.rb:6]:",
                "test/cart_test.rb 6",
            ),
            (
                "at shop.CartTest.total(CartTest.java:12)",
                "CartTest.java 12",
            ),
            ("in C:\\app\\Cart.cs:line 12", "C:/app/Cart.cs 12"),
            ("./check.sh: line 4: nope: command not found", "check.sh 4"),
            ("src/a.ts(3,5): error TS2322", "src/a.ts 3"),
            ("make: *** [Makefile:3: test] Error 1", "Makefile 3"),
        ] {
            assert_eq!(spots(line), [expected], "{line}");
        }
        for line in [
            "at 12:30:01",
            "127.0.0.1:8000",
            "http://localhost.test:3000",
            "2.5: 3",
        ] {
            assert!(spots(line).is_empty(), "{line}: {:?}", spots(line));
        }
    }
}
