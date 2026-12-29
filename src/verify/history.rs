//! What a chat and others did to the files before the present change, and from that whose a failure is
//! that was there already: the chat's until it was repaired once, or old. It is made anew from the
//! events of the session in each turn, so it is the same after the session was opened again.

use std::collections::{BTreeMap, HashMap};
use std::ops::BitOr;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::before::Reading;
use super::untracked::Unsaved;
use super::{Rung, Status};

/// More about one check is not kept. It then runs again on the earlier files.
const MAX_KEPT: usize = 256 << 10;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(super) struct Check {
    pub rung: Rung,
    pub dir: PathBuf,
    pub argv: Vec<String>,
    /// None stand for all that there are.
    pub targets: Vec<String>,
}

impl Check {
    pub fn whole(&self) -> Self {
        Self {
            targets: Vec::new(),
            ..self.clone()
        }
    }

    /// Whether this one says everything that `other` would.
    pub fn covers(&self, other: &Self) -> bool {
        let is_in = |target| self.targets.contains(target);
        (self.rung, &self.dir, &self.argv) == (other.rung, &other.dir, &other.argv)
            && (self.targets.is_empty()
                || !other.targets.is_empty() && other.targets.iter().all(is_in))
    }
}

/// What is known about a state of the files besides its snapshot. The events of a session keep it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Noted {
    unsaved: Option<Unsaved>,
    /// Checks that passed since the state before, at some moment.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    passed: Vec<Check>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    said: Vec<Said>,
}

impl Noted {
    /// About what no snapshot holds.
    pub(super) fn of(unsaved: Option<Unsaved>) -> Self {
        Self {
            unsaved,
            ..Self::default()
        }
    }

    /// And about the checks.
    pub(super) fn with(self, passed: Vec<Check>, mut said: Vec<Said>) -> Self {
        said.retain(|said| serde_json::to_string(said).is_ok_and(|text| text.len() <= MAX_KEPT));
        Self {
            passed,
            said,
            ..self
        }
    }
}

/// What a check on finished work said, and whose the failures are.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Said {
    pub check: Check,
    pub status: Status,
    pub reading: Reading,
    /// The places of the failures that are the chat's.
    pub own: Vec<usize>,
    /// Of those of which nobody knows whose they are, and why. All others are old.
    pub unclear: BTreeMap<usize, String>,
}

/// Who changed files between two states.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum By {
    Chat,
    Others,
    /// Nobody can say who changed what, for this reason.
    Unknown(&'static str),
}

const CUT_OFF: &str = "a turn before was cut off, and nobody knows what it changed";

/// A state that there is a snapshot of.
#[derive(Debug, Clone)]
pub(super) struct Point {
    pub id: String,
    /// Since the point before this one. For the first one, since ever.
    pub by: By,
    pub noted: Noted,
}

pub(super) fn became(points: &mut [Point], old: &str, new: &str, noted: &Noted) {
    let mut last = None;
    for point in points.iter_mut().rev().filter(|point| point.id == old) {
        // The turn before can have ended with the same files.
        let unsaved = last.get_or_insert_with(|| point.noted.unsaved.clone());
        if point.noted.unsaved != *unsaved {
            break;
        }
        point.id = new.into();
        point.noted.unsaved.clone_from(&noted.unsaved);
    }
}

impl Point {
    /// Whether this check passed on the way here.
    pub fn passed(&self, check: &Check) -> bool {
        self.noted.passed.iter().any(|passed| passed.covers(check))
    }

    pub fn said(&self, check: &Check) -> Option<&Said> {
        let mut said = self.noted.said.iter();
        said.find(|said| said.check.covers(check))
    }
}

/// The states of the files in one chat, from its first change on.
#[derive(Debug, Clone, Default)]
pub struct History {
    points: Vec<Point>,
    /// The chat is changing files since the last one.
    is_working: bool,
    lost: Option<&'static str>,
}

impl History {
    /// The chat begins to change files, which are like this.
    pub fn began(&mut self, id: &str, noted: Noted) {
        let goes_on = |last: &Point| last.id == id && noted.unsaved.is_none();
        let is_open = self.is_working || self.lost.is_some();
        if !is_open && self.points.last().is_some_and(goes_on) {
            self.is_working = true;
            return;
        }
        let by = match std::mem::replace(&mut self.is_working, true) {
            true => By::Unknown(self.lost.take().unwrap_or(CUT_OFF)),
            false => self.lost.take().map_or(By::Others, By::Unknown),
        };
        self.push(id, by, noted);
    }

    /// It left them like this.
    pub fn ended(&mut self, id: &str, noted: Noted) {
        let by = match std::mem::replace(&mut self.is_working, false) {
            true => self.lost.take().map_or(By::Chat, By::Unknown),
            false => By::Unknown(self.lost.take().unwrap_or(CUT_OFF)),
        };
        self.push(id, by, noted);
    }

    /// Files were changed, and there is no snapshot from before or after that.
    pub fn lost(&mut self) {
        self.is_working = false;
        self.lost = Some("no snapshot could be taken when this chat changed files");
    }

    /// All files are as they were in this state again. False when it is none of these.
    pub fn back_to(&mut self, id: &str) -> bool {
        let at = self.points.iter().rposition(|point| point.id == id);
        if let Some(at) = at {
            self.points.truncate(at + 1);
            (self.is_working, self.lost) = (false, None);
        }
        at.is_some()
    }

    /// The state `old`, which was the last one, has another snapshot, which holds more of it.
    pub fn became(&mut self, old: &str, new: &str, noted: &Noted) {
        became(&mut self.points, old, new, noted);
    }

    fn push(&mut self, id: &str, by: By, noted: Noted) {
        let id = id.to_owned();
        self.points.push(Point { id, by, noted });
    }

    /// The states without those in which nothing had changed since the one before. `trees` has what
    /// each snapshot holds.
    pub(super) fn points(&self, trees: &HashMap<String, String>) -> Vec<Point> {
        let mut points: Vec<Point> = Vec::new();
        for point in &self.points {
            let is_same = |last: &Point| {
                let (one, other) = (trees.get(&last.id), trees.get(&point.id));
                let unsaved = &point.noted.unsaved;
                one.is_some() && one == other && unsaved.is_some() && *unsaved == last.noted.unsaved
            };
            let has_checks = !point.noted.passed.is_empty() || !point.noted.said.is_empty();
            if has_checks || !points.last().is_some_and(is_same) {
                points.push(point.clone());
            }
        }
        points
    }

    pub(super) fn ids(&self) -> impl Iterator<Item = &str> {
        self.points.iter().map(|point| point.id.as_str())
    }
}

impl Point {
    pub fn unsaved(&self) -> Option<&Unsaved> {
        self.noted.unsaved.as_ref()
    }
}

/// Who may have brought a failure.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct Whose {
    chat: bool,
    others: bool,
}

pub(super) const CHAT: Whose = Whose {
    chat: true,
    others: false,
};
pub(super) const OTHERS: Whose = Whose {
    chat: false,
    others: true,
};
pub(super) const UNCLEAR: Whose = Whose {
    chat: true,
    others: true,
};

impl BitOr for Whose {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        Self {
            chat: self.chat || other.chat,
            others: self.others || other.others,
        }
    }
}

/// Follows failures back through the states of the files, up to the first change of the chat.
#[derive(Debug, Default)]
pub(super) struct Trail {
    /// Those that are followed still.
    open: BTreeMap<usize, Way>,
    pub own: Vec<usize>,
    /// Those of which nobody knows whose they are, and why. All others are old.
    pub unclear: BTreeMap<usize, String>,
    /// How many of its own were there before the present change.
    pub earlier: usize,
    /// How many of those may have been, because nobody knows it of some state.
    pub undated: usize,
}

/// What is known about one of them so far.
#[derive(Debug, Default)]
struct Way {
    /// Whoever changed files since it was there for certain.
    since: Whose,
    /// Of those, whoever did after a state about which nothing is certain.
    unsure: Whose,
    /// Whoever may have brought it later on, because of such states.
    maybe: Whose,
    why: Option<String>,
    /// It was there for certain in one of the states.
    was_there: bool,
}

impl Trail {
    pub fn new(failures: Vec<usize>) -> Self {
        let open = failures.into_iter().map(|one| (one, Way::default()));
        Self {
            open: open.collect(),
            ..Self::default()
        }
    }

    pub fn open(&self) -> Vec<usize> {
        self.open.keys().copied().collect()
    }

    pub fn went(&mut self, by: By) {
        for way in self.open.values_mut() {
            let whose = match by {
                By::Chat => CHAT,
                By::Others => OTHERS,
                By::Unknown(why) => {
                    way.why.get_or_insert_with(|| why.into());
                    UNCLEAR
                }
            };
            way.since = way.since | whose;
        }
    }

    /// It was there in this state.
    pub fn is_there(&mut self, one: usize) {
        if let Some(way) = self.open.get_mut(&one) {
            way.maybe = way.maybe | way.unsure;
            (way.since, way.unsure) = Default::default();
            way.was_there = true;
        }
    }

    /// Nobody can say whether it was.
    pub fn is_unsure(&mut self, one: usize, why: &str) {
        if let Some(way) = self.open.get_mut(&one) {
            way.unsure = way.since;
            way.why.get_or_insert_with(|| why.into());
        }
    }

    /// It was not. Returns whether others alone have brought it since.
    pub fn is_not_there(&mut self, one: usize) -> bool {
        let Some(way) = self.open.remove(&one) else {
            return false;
        };
        let whose = way.maybe | way.since;
        self.settle(one, way, whose);
        whose == OTHERS
    }

    /// It was there, and that is whose it was.
    pub fn is_known(&mut self, one: usize, whose: Whose) {
        if let Some(mut way) = self.open.remove(&one) {
            way.was_there = true;
            let whose = way.maybe | way.unsure | whose;
            self.settle(one, way, whose);
        }
    }

    /// Others brought it back, just as the chat had left it once.
    pub fn is_back(&mut self, one: usize) {
        self.earlier += 1;
        self.own.push(one);
    }

    /// Nobody knows whose it is, for this reason.
    pub fn is_unclear(&mut self, one: usize, why: &str) {
        self.open.remove(&one);
        self.unclear.entry(one).or_insert_with(|| why.into());
    }

    /// What the chat began with is not its own.
    pub fn end(&mut self) {
        for (one, way) in std::mem::take(&mut self.open) {
            let whose = way.maybe | way.since;
            self.settle(one, way, whose);
        }
    }

    /// Whether nothing further back can say whose they are.
    pub fn is_hopeless(&self) -> bool {
        self.open.values().all(|way| way.maybe == UNCLEAR)
    }

    fn settle(&mut self, one: usize, way: Way, whose: Whose) {
        if whose == CHAT {
            if way.was_there {
                self.earlier += 1;
            } else if way.maybe | way.unsure != Whose::default() {
                self.undated += 1;
            }
            self.own.push(one);
        } else if whose != OTHERS {
            let why = way.why.as_deref();
            self.is_unclear(one, why.unwrap_or("it is not known who changed what"));
        }
    }

    /// Which change of the chat brought its own failures.
    pub fn when(&self) -> &'static str {
        match (self.earlier, self.undated, self.own.len()) {
            (0, 0, _) => "New since this change",
            (earlier, _, all) if earlier == all => "From an earlier change in this chat",
            (_, 0, _) => "From this change and an earlier one in this chat",
            (0, undated, all) if undated == all => {
                "From a change in this chat, this one or an earlier one"
            }
            _ => "From changes in this chat, this one or earlier ones",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The states of a chat as words: who changed files up to there, and whether the failure was
    /// there, was not, or nobody knows. The last word is who changes files now.
    fn whose(words: &str) -> &'static str {
        let by = |letter: &str| match letter {
            "chat" => By::Chat,
            "user" => By::Others,
            _ => By::Unknown("nobody knows"),
        };
        let mut words: Vec<&str> = words.split(' ').collect();
        let mut trail = Trail::new(vec![0]);
        trail.went(by(words.pop().unwrap()));
        for state in words.iter().rev() {
            let (who, how) = state.split_once('-').unwrap();
            match how {
                "there" => trail.is_there(0),
                "fine" => drop(trail.is_not_there(0)),
                "own" => trail.is_known(0, CHAT),
                "old" => trail.is_known(0, OTHERS),
                _ => trail.is_unsure(0, "nobody knows"),
            }
            trail.went(by(who));
        }
        trail.end();
        match (trail.own.is_empty(), trail.unclear.is_empty()) {
            (false, true) => "chat",
            (true, true) => "old",
            _ => "unclear",
        }
    }

    #[test]
    fn a_failure_is_whose_who_brought_it_last() {
        for (states, expected) in [
            ("user-fine chat", "chat"),
            ("user-there chat", "old"),
            ("user-unsure chat", "unclear"),
            // Two turns, and nothing in between.
            ("user-fine chat-there chat", "chat"),
            ("user-there chat-there chat", "old"),
            // The user changed something in between.
            ("user-fine chat-there user-there chat", "chat"),
            ("user-fine chat-fine user-there chat", "old"),
            ("user-there chat-fine user-there chat", "old"),
            ("user-there chat-there user-fine chat", "chat"),
            // Repaired by the chat and brought back by it.
            ("user-there chat-fine chat-there chat", "chat"),
            // What a check said when a turn was over holds as long as it is there.
            ("user-unsure chat-own user-there chat", "chat"),
            ("user-unsure chat-old user-there chat", "old"),
            ("user-fine chat-own user-unsure chat", "chat"),
            ("user-fine chat-old user-unsure chat", "unclear"),
            // Unsure states matter only when somebody else could have brought it there.
            ("user-fine chat-unsure user-there chat", "unclear"),
            ("user-fine chat-unsure chat-there chat", "chat"),
            ("user-there chat-unsure user-there chat", "old"),
            ("user-there chat-unsure chat-there chat", "unclear"),
            // Nobody knows who changed what.
            ("user-fine nobody-there chat", "unclear"),
            ("user-there nobody-there chat", "old"),
            ("nobody-there chat", "unclear"),
            ("nobody-fine chat", "chat"),
        ] {
            assert_eq!(whose(states), expected, "{states}");
        }
    }

    #[test]
    fn of_several_failures_each_has_its_own_past() {
        let mut trail = Trail::new(vec![0, 1, 2, 3]);
        trail.went(By::Chat);
        // The first was the chat's already, and the second came with the present change.
        trail.is_known(0, CHAT);
        assert!(!trail.is_not_there(1));
        assert_eq!((trail.own.len(), trail.earlier, trail.undated), (2, 1, 0));
        // Of the others, one was there and nobody knows about the last one.
        trail.is_unsure(2, "nobody knows");
        trail.is_there(3);
        trail.went(By::Others);
        trail.end();
        assert_eq!(trail.own, [0, 1]);
        assert_eq!(trail.unclear.keys().collect::<Vec<_>>(), [&2]);

        let mut trail = Trail::new(vec![0]);
        trail.went(By::Chat);
        trail.is_unsure(0, "nobody has looked");
        trail.went(By::Chat);
        trail.is_not_there(0);
        assert_eq!((trail.own.len(), trail.earlier, trail.undated), (1, 0, 1));
    }

    fn named(names: &[&str]) -> Noted {
        let unsaved = names.iter().map(|name| ((*name).into(), "1".into()));
        Noted::of(Some(Unsaved(unsaved.collect())))
    }

    fn told(history: &History, trees: &[(&str, &str)]) -> String {
        let trees = trees
            .iter()
            .map(|(id, tree)| ((*id).into(), (*tree).into()));
        let points = history.points(&trees.collect());
        let words = points.iter().map(|point| {
            let who = match point.by {
                By::Chat => "chat",
                By::Others => "user",
                By::Unknown(_) => "nobody",
            };
            format!("{who}-{}", point.id)
        });
        words.collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn a_state_in_which_nothing_had_changed_is_none_of_its_own() {
        let mut history = History::default();
        history.began("1", named(&["a"]));
        history.ended("2", named(&["a"]));
        history.began("3", named(&["a"]));
        history.ended("4", named(&["a"]));
        history.began("5", named(&["b"]));
        let trees = [("1", "x"), ("2", "y"), ("3", "y"), ("4", "z"), ("5", "z")];
        assert_eq!(told(&history, &trees), "user-1 chat-2 chat-4 user-5");
        // Without the snapshots nobody knows whether something had.
        assert_eq!(told(&history, &[]), "user-1 chat-2 user-3 chat-4 user-5");
    }

    #[test]
    fn a_turn_that_did_not_end_leaves_a_gap() {
        let mut history = History::default();
        history.began("1", named(&[]));
        history.began("2", named(&[]));
        history.ended("3", named(&[]));
        history.lost();
        history.began("4", named(&[]));
        assert_eq!(told(&history, &[]), "user-1 nobody-2 chat-3 nobody-4");
        assert!(!history.back_to("7") && history.back_to("3"));
        history.began("5", named(&[]));
        assert_eq!(told(&history, &[]), "user-1 nobody-2 chat-3 user-5");
    }

    #[test]
    fn a_message_during_work_leaves_none() {
        let mut history = History::default();
        history.began("1", named(&[]));
        history.ended("2", named(&[]));
        history.began("2", Noted::default());
        history.ended("3", named(&[]));
        assert_eq!(told(&history, &[]), "user-1 chat-2 chat-3");
    }
}
