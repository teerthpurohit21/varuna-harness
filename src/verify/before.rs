//! What the checks said about the files before a change, so that the change answers only for what it
//! broke. Nothing is run twice while all checks pass, nor for what is known from the turns before.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::copy::Setting;
use super::detect::Kind;
use super::findings::{Difference, Findings};
use super::history::{By, CHAT, Check, History, Noted, OTHERS, Point, Said, Trail};
use super::moved::Moved;
use super::run::{Job, Ran, trim};
use super::trial::Trial;
use super::untracked::{Beside, Untracked, Was};
use super::{Evidence, Rung, Status, history, shelf};
use crate::Result;
use crate::permissions::checkpoint::MAX_UNTRACKED;
use crate::permissions::held::Earlier;
use crate::permissions::{Place, State, checkpoint};
use crate::protocol::{LiveEvent, LiveSink};
use crate::workspace::{Workspace, slashed};

pub struct Before {
    workspace: Workspace,
    live: LiveSink,
    start: Option<Start>,
    /// What the checks said about earlier states of the files, by the snapshot of each.
    known: HashMap<(String, Check), Reading>,
    /// Checks that passed since the start. What breaks after that is new, whatever was wrong then.
    passed: HashSet<Check>,
    /// What the running checks on finished work say, which is kept for the next turns.
    said: Option<HashMap<Check, Said>>,
    /// The snapshot of the files that they ran on.
    checked: Option<String>,
    /// Failures that the last checks on finished work called old or unclear.
    left: Vec<Left>,
    /// Those of them that whoever made the change has taken on. They are its own now.
    taken: HashMap<Check, Findings>,
    /// Folders with earlier files that Python imports from, although a test runs in the copy.
    imports: Vec<PathBuf>,
    /// What no snapshot holds, when somebody looked last.
    beside: Beside,
}

/// How the files were at the start of the change, and in this chat before that.
#[derive(Clone)]
struct Start {
    past: Past,
    /// Who changes files since the last of those states.
    by: By,
    /// What no snapshot holds, as it was at the start. `None` when only the recorded files are meant
    /// to be compared.
    untracked: Option<Arc<Untracked>>,
}

#[derive(Clone)]
enum Past {
    /// Of the user's repository.
    Commit(String),
    Chat(History),
    /// The same, without the states in which nothing had changed.
    States(Arc<Vec<Point>>),
}

impl Past {
    fn has(&self, id: &str) -> bool {
        match self {
            Self::Commit(_) => false,
            Self::Chat(history) => history.ids().any(|one| one == id),
            Self::States(points) => points.iter().any(|point| point.id == id),
        }
    }

    fn replace(&mut self, old: &str, new: &str, noted: &Noted) {
        match self {
            Self::Commit(_) => {}
            Self::Chat(history) => history.became(old, new, noted),
            Self::States(points) => {
                let mut all = points.to_vec();
                history::became(&mut all, old, new, noted);
                *points = Arc::new(all);
            }
        }
    }
}

struct Left {
    /// Without targets: a later run may look at other files as well.
    check: Check,
    findings: Findings,
    /// As it came from the check.
    said: Evidence,
    /// With what is known of the files before.
    told: Evidence,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) enum Reading {
    Passed,
    Failed {
        findings: Box<Findings>,
        exit_code: Option<i32>,
        /// Why it may name something that was not wrong then.
        doubt: Option<String>,
    },
    /// It gave no result to compare with, for this reason.
    Unknown(String),
}

/// Whose failure it is.
enum Blame {
    /// The change's, all of it.
    Change,
    /// The problems at these places are the change's.
    Partly(Vec<usize>, Unclear),
    Before,
    Unknown(Unclear),
}

/// The places of those of which nobody knows whose they are, and why. The others are old.
type Unclear = BTreeMap<usize, String>;

impl Blame {
    fn of(trail: &Trail, now: &Findings) -> Self {
        let unclear = trail.unclear.clone();
        match trail.own.len() {
            0 if unclear.is_empty() => Self::Before,
            0 => Self::Unknown(unclear),
            all if all == now.places().len() => Self::Change,
            _ => {
                let mut own = trail.own.clone();
                own.sort_unstable();
                Self::Partly(own, unclear)
            }
        }
    }

    /// The same with those in `taken` blamed on the change as well.
    fn with(self, taken: &Findings, now: &Findings, moved: &Moved) -> Self {
        let (mut own, mut unclear) = match &self {
            Self::Change => return self,
            Self::Partly(some, unclear) => (some.clone(), unclear.clone()),
            Self::Before => Default::default(),
            Self::Unknown(unclear) => (Vec::new(), unclear.clone()),
        };
        own.extend(now.also_in(taken, moved));
        own.sort_unstable();
        own.dedup();
        match own.len() {
            // It names nothing one by one, or did not then, so it was taken on as a whole.
            _ if taken.count() == 0 => Self::Change,
            all if all == now.count() => Self::Change,
            0 => self,
            _ => {
                unclear.retain(|at, _| !own.contains(at));
                Self::Partly(own, unclear)
            }
        }
    }
}

impl Before {
    pub fn new(workspace: Workspace, live: LiveSink) -> Self {
        Self {
            workspace,
            live,
            start: None,
            known: HashMap::new(),
            passed: HashSet::new(),
            said: None,
            checked: None,
            left: Vec::new(),
            taken: HashMap::new(),
            imports: Vec::new(),
            beside: Beside::default(),
        }
    }

    /// For a change that is everything since a commit of the user's repository.
    pub fn commit(workspace: Workspace, live: LiveSink, id: &str) -> Self {
        let start = Start {
            past: Past::Commit(id.into()),
            by: By::Chat,
            untracked: None,
        };
        Self {
            start: Some(start),
            ..Self::new(workspace, live)
        }
    }

    /// A turn is about to change files, which are as in this checkpoint. `None` when no snapshot of
    /// them could be taken. `history` is what became of them in this chat before. Returns what the next
    /// turns have to know about this state.
    pub async fn start(&mut self, checkpoint: Option<&str>, history: History) -> Noted {
        let beside = match checkpoint {
            Some(id) => Beside::now(&self.workspace, id).await,
            None => Beside::default(),
        };
        let noted = beside.noted();
        self.start_with(checkpoint, beside, history).await;
        noted
    }

    /// The same for a change that has been made already, with what was beside the checkpoint before it.
    pub async fn start_with(
        &mut self,
        checkpoint: Option<&str>,
        beside: Beside,
        mut history: History,
    ) {
        self.passed.clear();
        (self.said, self.checked) = (None, None);
        // Said when a copy is needed and cannot be made. Nothing depends on it here.
        let _ = tokio::task::spawn_blocking(shelf::tidy).await;
        // Without the list nothing is known about the start of this turn.
        let by = match (checkpoint, &beside.0) {
            (Some(id), Some(_)) => {
                history.began(id, beside.noted());
                By::Chat
            }
            _ => By::Unknown("no snapshot could be taken before the change"),
        };
        self.beside = beside.clone();
        let ids: HashSet<&str> = history.ids().collect();
        self.known.retain(|(id, _), _| ids.contains(&**id));
        self.start = Some(Start {
            past: Past::Chat(history),
            by,
            untracked: beside.0,
        });
    }

    /// What the next turns have to know about the start when nobody has worked on the files since.
    pub fn untouched(&self) -> Noted {
        let start = self.start.as_ref();
        Beside(start.and_then(|start| start.untracked.clone())).noted()
    }

    /// The files are as in this checkpoint, and the change is over for now. Returns what the next
    /// turns have to know about that.
    pub async fn ended(&mut self, checkpoint: &str) -> Noted {
        self.beside = Beside::now(&self.workspace, checkpoint).await;
        let noted = self.beside.noted();
        let mut said = Vec::new();
        if let (Some(checked), Some(all)) = (self.checked.take(), self.said.take()) {
            let moved = checkpoint::changed(&self.workspace, &checked, checkpoint).await;
            // When that cannot be found out, the checks are run again.
            if moved.is_ok_and(|moved| moved.is_empty()) {
                said.extend(all.into_values());
            }
        }
        noted.with(self.passed.iter().cloned().collect(), said)
    }

    /// What no snapshot holds, as it was when somebody looked last.
    pub fn beside(&self) -> Beside {
        self.beside.clone()
    }

    /// What changed since then of all that no snapshot holds, relative to the project. `None` when
    /// nobody knows.
    pub async fn changed_beside(&self, then: &Beside) -> Option<Vec<PathBuf>> {
        let (now, then) = (self.beside.clone(), then.clone());
        let place = Place::of(&self.workspace).await;
        // Nobody knows either when that breaks off.
        let looked = tokio::task::spawn_blocking(move || now.changed_since(&then, &place)).await;
        looked.unwrap_or_default()
    }

    /// Those of these files, relative to the project, that were too large for a snapshot then.
    pub async fn too_large(&self, files: &BTreeSet<PathBuf>, then: &Beside) -> BTreeSet<PathBuf> {
        if files.is_empty() {
            return BTreeSet::new();
        }
        let place = Place::of(&self.workspace).await;
        let is_large = |file: &&PathBuf| {
            let size = then.size(&place, file);
            size.is_some_and(|size| size > MAX_UNTRACKED)
        };
        files.iter().filter(is_large).cloned().collect()
    }

    /// The files are as in this checkpoint, and work on them goes on.
    pub async fn look_beside(&mut self, checkpoint: &str) {
        self.beside = Beside::now(&self.workspace, checkpoint).await;
    }

    /// How this file, relative to the project, was when the turn began, or with `for_message` when the
    /// work for the last message did.
    pub async fn was(&self, file: &Path, for_message: bool) -> Was {
        let start = self
            .start
            .as_ref()
            .and_then(|start| start.untracked.as_ref());
        let then = match for_message {
            true => self.beside.0.as_ref(),
            false => start,
        };
        let Some((start, then)) = start.zip(then) else {
            return Was::Unknown;
        };
        let place = Place::of(&self.workspace).await;
        then.was(&place.top, &place.inside.join(file), start)
    }

    /// Those files that no snapshot has and that are as they were when the turn began: the one with
    /// this name, relative to the project, or as many as fit.
    pub async fn copies(&self, only: Option<&Path>) -> Vec<Earlier> {
        let Some(then) = self
            .start
            .as_ref()
            .and_then(|start| start.untracked.clone())
        else {
            return Vec::new();
        };
        let place = Place::of(&self.workspace).await;
        let only = only.map(Path::to_owned);
        let copying = tokio::task::spawn_blocking(move || then.copies(&place, only));
        // Without a copy undo says that it has none.
        copying.await.unwrap_or_default()
    }

    /// The snapshot `old` is `new` from here on, which holds these files as well, relative to the
    /// project. `for_message` when it is the one from before the last message. Returns what the next
    /// turns have to know about it.
    pub async fn held(
        &mut self,
        old: &str,
        new: &str,
        files: &[PathBuf],
        for_message: bool,
    ) -> Noted {
        let place = Place::of(&self.workspace).await;
        let files: Vec<PathBuf> = files.iter().map(|file| place.inside.join(file)).collect();
        let without = |then: &Arc<Untracked>| Arc::new(then.without(&files));
        let mut noted = Noted::default();
        if for_message {
            self.beside = Beside(self.beside.0.as_ref().map(without));
            noted = self.beside.noted();
        }
        if let Some(start) = &mut self.start
            && start.past.has(old)
        {
            start.untracked = start.untracked.as_ref().map(without);
            noted = Beside(start.untracked.clone()).noted();
            start.past.replace(old, new, &noted);
        }
        // They were made without these files.
        self.known.retain(|(id, _), _| id != old);
        noted
    }

    /// The next checks are the ones on finished work.
    pub fn finishing(&mut self) {
        self.said = Some(HashMap::new());
        self.left.clear();
    }

    /// The old and unclear failures of the last checks belong to the change from here on. Returns
    /// them as failures.
    pub fn take(&mut self) -> Vec<Evidence> {
        let left = std::mem::take(&mut self.left);
        let taken = left.into_iter().map(|left| {
            self.taken.insert(left.check, left.findings);
            left.said
        });
        taken.collect()
    }

    /// The failures of the last checks on finished work that are not known to be the change's.
    pub fn unclaimed(&self) -> Vec<Evidence> {
        self.left.iter().map(|left| left.told.clone()).collect()
    }

    /// A new turn, which has taken on nothing yet.
    pub fn release(&mut self) {
        self.left.clear();
        self.taken.clear();
    }

    /// The turn is over, and its last checks ran on the files as in this checkpoint. `None` when they
    /// moved during the checks.
    pub fn finished(&mut self, checkpoint: Option<&str>) {
        self.checked = checkpoint.map(Into::into);
    }

    /// The evidence of a check that ran on the files as they are now, with only that called a failure
    /// of the change which the change is known to have broken.
    pub(super) async fn judge(
        &mut self,
        job: &Job,
        ran: Ran,
        limit: Duration,
        cancel: &CancellationToken,
    ) -> Evidence {
        let check = self.check(job);
        if !ran.evidence.rejects() {
            if ran.evidence.status == Status::Passed {
                self.passed.insert(check.clone());
                self.say(Said {
                    check,
                    status: Status::Passed,
                    reading: Reading::Passed,
                    own: Vec::new(),
                    unclear: Unclear::new(),
                });
            }
            return ran.evidence;
        }
        let started = Instant::now();
        let place = Place::of(&self.workspace).await;
        let now = ran.findings(job, &[self.workspace.root(), &place.top]);
        let asked = Asked {
            check: &check,
            job,
            ran: &ran,
            now: &now,
            place: &place,
            limit,
            cancel,
        };
        let (trail, before) = self.trace(&asked).await;
        if cancel.is_cancelled() {
            return job.evidence(Status::Inconclusive, "cancelled");
        }
        let anywhere = Moved::anywhere(&job.dir);
        let mut blame = Blame::of(&trail, &now);
        let missing = match (&blame, &before) {
            (Blame::Before, Some(findings)) => now.missing(findings, &anywhere),
            _ => Vec::new(),
        };
        self.say(asked.said(&trail, before.as_ref()));
        let whole = check.whole();
        let taken = self.taken.get(&whole);
        if let Some(taken) = taken {
            blame = blame.with(taken, &now, &anywhere);
        }
        let mut evidence = ran.evidence;
        evidence.duration_ms += started.elapsed().as_millis() as u64;
        let is_new = trail.earlier + trail.undated == 0;
        let title = match taken {
            Some(_) => "Still to repair",
            None => trail.when(),
        };
        let mut told = told(&evidence, &now, &blame, &missing, title);
        if !is_new && taken.is_none() && matches!(blame, Blame::Change) {
            told.output = format!("{title}:\n{}", told.output);
        }
        if matches!(blame, Blame::Before | Blame::Unknown(_)) {
            self.left.push(Left {
                check: whole,
                findings: now,
                said: evidence,
                told: told.clone(),
            });
        }
        told
    }

    fn say(&mut self, said: Said) {
        if let Some(all) = &mut self.said {
            all.insert(said.check.clone(), said);
        }
    }

    fn check(&self, job: &Job) -> Check {
        let targets = match job.rung {
            // Its files are not on a command line.
            Rung::Syntax => {
                let files = job.scope.iter().map(|file| self.inside(file));
                files.map(|file| slashed(&file)).collect()
            }
            _ => job.targets.clone(),
        };
        Check {
            rung: job.rung,
            dir: self.inside(&job.dir),
            argv: job.argv.clone(),
            targets,
        }
    }

    fn inside(&self, path: &Path) -> PathBuf {
        path.strip_prefix(self.workspace.root())
            .unwrap_or(path)
            .to_path_buf()
    }

    /// Whose the failures are. Goes back from now to the first change of the chat, and runs the check on
    /// earlier files only where that decides something. Also returns what it said about the last of those.
    async fn trace(&mut self, asked: &Asked<'_>) -> (Trail, Option<Findings>) {
        let started = Instant::now();
        let points = self.points().await;
        let mut looks = 0;
        loop {
            let (trail, next) = self.follow(asked, &points).await;
            let next = next.and_then(|at| points.get(at));
            let Some(point) = next.filter(|_| !asked.cancel.is_cancelled()) else {
                let last = points.last().and_then(|point| {
                    let said = point.said(asked.check).map(|said| &said.reading);
                    said.or_else(|| self.reading(asked, point))
                });
                let findings = last.and_then(|reading| match reading {
                    Reading::Failed { findings, .. } => Some(Findings::clone(findings)),
                    _ => None,
                });
                return (trail, findings);
            };
            // The first look takes as long as it takes, like the check itself.
            let reading = if looks > 0 && started.elapsed() > asked.limit {
                Reading::Unknown("it would take too long to look at all states before".into())
            } else {
                let found = self.look_back(asked, point).await;
                found.unwrap_or_else(|error| {
                    Reading::Unknown(format!(
                        "the earlier files could not be laid out for it ({error})"
                    ))
                })
            };
            looks += 1;
            if !asked.cancel.is_cancelled() {
                let key = (point.id.clone(), asked.check.clone());
                self.known.insert(key, reading);
            }
        }
    }

    /// The same with what is known already. Also returns the state that has to be looked at next, if
    /// whose they are depends on one.
    async fn follow(&self, asked: &Asked<'_>, points: &[Point]) -> (Trail, Option<usize>) {
        let by = self.start.as_ref().map(|start| start.by);
        let end = End {
            // Without a start nobody has said that something changes.
            by: by.unwrap_or(By::Unknown("no snapshot could be taken before the change")),
            has_passed: self.passed.iter().any(|passed| passed.covers(asked.check)),
            failures: asked.now.places(),
        };
        self.walk(asked, points, end).await
    }

    /// Goes back from a state in which these failures are there, through `points` before it.
    async fn walk(&self, asked: &Asked<'_>, points: &[Point], end: End) -> (Trail, Option<usize>) {
        let mut trail = Trail::new(end.failures);
        let (mut next, mut only_chat) = (None, true);
        let (mut by, mut has_passed) = (end.by, end.has_passed);
        for (at, point) in points.iter().enumerate().rev() {
            if has_passed || trail.open().is_empty() {
                break;
            }
            trail.went(by);
            only_chat &= by == By::Chat;
            (by, has_passed) = (point.by, point.passed(asked.check));
            let returned = if let Some(said) = point.said(asked.check) {
                self.recall(asked, point, said, &mut trail).await
            } else if let Some(reading) = self.reading(asked, point) {
                let moved = self.moved(asked, point, reading).await;
                let (fine, unsure) = self.compare(asked, point, reading, &moved).await;
                let returned = fine.into_iter().filter(|one| trail.is_not_there(*one));
                let returned = returned.collect();
                for one in trail.open() {
                    match unsure.get(&one) {
                        Some(why) => trail.is_unsure(one, why),
                        None => trail.is_there(one),
                    }
                }
                returned
            } else {
                if next.is_none() && trail.is_hopeless() {
                    break;
                }
                for one in trail.open() {
                    trail.is_unsure(one, "nobody has looked");
                }
                // Where only the chat changed files, one look at how that began can say enough.
                if only_chat || next.is_none() {
                    next = Some(at);
                }
                Vec::new()
            };
            if let ([.., without, with], false) =
                (points.get(..at + 2).unwrap_or(&[]), returned.is_empty())
            {
                let gap = Gap {
                    before: &points[..at],
                    without,
                    with,
                };
                let look = self.brought_back(asked, gap, returned, &mut trail).await;
                next = next.or(look);
            }
        }
        // When it passed at some moment since the last of them, only the chat was at work after that.
        trail.went(if has_passed { By::Chat } else { by });
        trail.end();
        let next = next.filter(|_| !trail.unclear.is_empty());
        (trail, next)
    }

    /// Others brought these failures over a gap in which they were not there. They are the chat's all
    /// the same when that only put back what the chat had left once. Returns the state that has to be
    /// looked at to know it.
    async fn brought_back(
        &self,
        asked: &Asked<'_>,
        gap: Gap<'_>,
        mut some: Vec<usize>,
        trail: &mut Trail,
    ) -> Option<usize> {
        for (at, point) in gap.before.iter().enumerate().rev() {
            // What others leave there is in the state that the chat makes of it too.
            if some.is_empty() || point.by == By::Others {
                continue;
            }
            let said = point.said(asked.check);
            let reading = said.map(|said| &said.reading);
            let Some(reading) = reading.or_else(|| self.reading(asked, point)) else {
                for one in some {
                    trail.is_unclear(one, "nobody has looked at all that this chat left before");
                }
                return Some(at);
            };
            let moved = self.moved(asked, point, reading).await;
            let (fine, unsure) = self.compare(asked, point, reading, &moved).await;
            let (rest, there) = some.into_iter().partition(|one| fine.contains(one));
            some = rest;
            let (doubtful, there): (Vec<_>, Vec<_>) =
                Vec::into_iter(there).partition(|one| unsure.contains_key(one));
            for one in doubtful {
                trail.is_unclear(one, &unsure[&one]);
            }
            if there.is_empty() {
                continue;
            }
            let (then, look) = match said {
                Some(said) => (said.whose(asked, &moved, there), None),
                None => {
                    let end = End {
                        by: point.by,
                        has_passed: point.passed(asked.check),
                        failures: there,
                    };
                    Box::pin(self.walk(asked, &gap.before[..at], end)).await
                }
            };
            for (one, why) in &then.unclear {
                trail.is_unclear(*one, why);
            }
            if look.is_some() {
                return look;
            }
            if then.own.is_empty() {
                continue;
            }
            let is_put_back = self.is_put_back(point, &gap).await;
            for one in then.own {
                match is_put_back {
                    true => trail.is_back(one),
                    false => trail.is_unclear(
                        one,
                        "this chat broke it before, and now it is back with other changes",
                    ),
                }
            }
        }
        None
    }

    /// Whether files that had been changed since `point` were made as they were in it again, and none of
    /// those was changed in another way.
    async fn is_put_back(&self, point: &Point, gap: &Gap<'_>) -> bool {
        let changed = |from: &Point, to: &Point| {
            let (from, to) = (from.id.clone(), to.id.clone());
            async move { checkpoint::changed(&self.workspace, &from, &to).await }
        };
        let taken = changed(point, gap.without).await;
        let brought = changed(gap.without, gap.with).await;
        let other = changed(point, gap.with).await;
        // What cannot be compared is not known to be the same.
        let (Ok(taken), Ok(brought), Ok(other)) = (taken, brought, other) else {
            return false;
        };
        let both: Vec<_> = taken.iter().filter(|file| brought.contains(file)).collect();
        !both.is_empty() && !both.into_iter().any(|file| other.contains(file))
    }

    /// Takes over what the check said when a turn was over. Returns the failures that others alone have
    /// brought since.
    async fn recall(
        &self,
        asked: &Asked<'_>,
        point: &Point,
        said: &Said,
        trail: &mut Trail,
    ) -> Vec<usize> {
        let moved = self.moved(asked, point, &said.reading).await;
        for one in said.still(&said.own, asked, &moved) {
            trail.is_known(one, CHAT);
        }
        let (fine, unsure) = self.compare(asked, point, &said.reading, &moved).await;
        let returned = fine.into_iter().filter(|one| trail.is_not_there(*one));
        let returned = returned.collect();
        for (one, why) in &unsure {
            trail.is_unsure(*one, why);
        }
        // Nobody asked whose these were.
        let beside = said.still(&said.no_failures(), asked, &moved);
        for one in &beside {
            trail.is_there(*one);
        }
        let mut rest = trail.open();
        rest.retain(|one| !unsure.contains_key(one) && !beside.contains(one));
        let then = said.whose(asked, &moved, rest);
        for (one, why) in &then.unclear {
            trail.is_unclear(*one, why);
        }
        for one in then.open() {
            trail.is_known(one, OTHERS);
        }
        returned
    }

    /// Which of the failures were not there by this reading, and of which nobody knows it, and why.
    async fn compare(
        &self,
        asked: &Asked<'_>,
        point: &Point,
        reading: &Reading,
        moved: &Moved,
    ) -> (Vec<usize>, Unclear) {
        let now = asked.now;
        let all = |why: &str| -> Unclear {
            let all = now.places().into_iter();
            all.map(|one| (one, why.to_owned())).collect()
        };
        let (then, exit_code, doubt) = match reading {
            Reading::Passed => return (now.places(), Unclear::new()),
            // Whatever is wrong in a file that came later came with it.
            Reading::Unknown(why) => return self.but_later(asked, point, all(why)).await,
            Reading::Failed {
                findings,
                exit_code,
                doubt,
            } => (findings, exit_code, doubt),
        };
        let evidence = &asked.ran.evidence;
        if evidence.status != Status::Failed {
            // It came to an end then, unless that was before it could hang or crash.
            return match then.is_complete() {
                true => (now.places(), Unclear::new()),
                false => (Vec::new(), all("it ended earlier then")),
            };
        }
        let Difference { new, unsure } = now.since(then, moved);
        // Some runners end with the number of failed tests.
        let ends_alike = *exit_code == evidence.exit_code || then.count() != now.count();
        let unsure = match (doubt, new.is_empty() && unsure.is_empty() && !ends_alike) {
            (_, true) => all("it failed then too, but ended in another way"),
            (Some(why), _) => {
                let mut unsure = all(why);
                unsure.retain(|one, _| !new.contains(one));
                unsure
            }
            (None, _) => unsure
                .into_iter()
                .map(|(one, why)| (one, why.into()))
                .collect(),
        };
        // Without a name for anything it says no more than one that could not start: a script that was
        // not there yet ends a shell with the one or the other.
        match new.is_empty() && then.count() == 0 {
            true => self.but_later(asked, point, unsure).await,
            false => (new, unsure),
        }
    }

    /// Takes those in files that came after this state out of `unsure`, because they came with them.
    async fn but_later(
        &self,
        asked: &Asked<'_>,
        point: &Point,
        mut unsure: Unclear,
    ) -> (Vec<usize>, Unclear) {
        let mut new = self.made_since(asked, point).await;
        new.retain(|one| unsure.remove(one).is_some());
        (new, unsure)
    }

    /// Where the lines of code that this reading names are now.
    async fn moved(&self, asked: &Asked<'_>, point: &Point, reading: &Reading) -> Moved {
        let dir = &asked.job.dir;
        let Reading::Failed { findings, .. } = reading else {
            return Moved::anywhere(dir);
        };
        let state = self.state(point);
        let both = (&**findings, asked.now);
        let moved = Moved::since(&state, &self.workspace, asked.place, dir, both).await;
        // Then only the same line in the same place is the same.
        moved.unwrap_or_else(|_| Moved::unknown(dir))
    }

    async fn made_since(&self, asked: &Asked<'_>, point: &Point) -> Vec<usize> {
        // Without the list nothing is certain, so nothing is blamed.
        let Ok(then) = self.state(point).files(&self.workspace).await else {
            return Vec::new();
        };
        let dir = self.inside(&asked.job.dir);
        let now = asked.now;
        now.in_files(|file| !then.contains(&slashed(&dir.join(file))))
    }

    /// The states of the files up to the start of the change.
    async fn points(&mut self) -> Arc<Vec<Point>> {
        let Some(start) = &mut self.start else {
            return Arc::default();
        };
        let points = match &start.past {
            Past::States(points) => return points.clone(),
            Past::Commit(id) => vec![Point {
                id: id.clone(),
                by: By::Others,
                noted: Noted::default(),
            }],
            Past::Chat(history) => {
                let ids: Vec<&str> = history.ids().collect();
                // Without them each state is looked at on its own.
                let trees = checkpoint::trees(&self.workspace, &ids).await;
                history.points(&trees.unwrap_or_default())
            }
        };
        let points = Arc::new(points);
        // A commit stays one, because its files are in another repository.
        if !matches!(start.past, Past::Commit(_)) {
            start.past = Past::States(points.clone());
        }
        points
    }

    fn state(&self, point: &Point) -> State {
        let id = point.id.clone();
        match &self.start {
            Some(Start {
                past: Past::Commit(_),
                ..
            }) => State::Commit(id),
            _ => State::Checkpoint(id),
        }
    }

    /// What the check said about this state when it ran on it.
    fn reading(&self, asked: &Asked<'_>, point: &Point) -> Option<&Reading> {
        let mut checks = [asked.check.whole(), asked.check.clone()].into_iter();
        checks.find_map(|check| self.known.get(&(point.id.clone(), check)))
    }

    /// Runs the check on a copy of the files as they were.
    async fn look_back(&mut self, asked: &Asked<'_>, point: &Point) -> Result<Reading> {
        let job = asked.job;
        let what = "checking whether that failed before the change";
        self.live.send(LiveEvent::Checking { what: what.into() });
        let dir = self.inside(&job.dir);
        let state = self.state(point);
        let files = state.files(&self.workspace).await?;
        if !concerned(&files, &dir, job.kind) {
            return Ok(Reading::Passed);
        }
        let mut trial = Trial {
            setting: Setting {
                workspace: &self.workspace,
                place: asked.place,
                state: &state,
                untracked: self.untracked_at(point),
                dir: &dir,
                command: job.command_anywhere(),
                cancel: asked.cancel,
            },
            job,
            limit: asked.limit,
            cancel: asked.cancel,
            imports: &mut self.imports,
        };
        if job.rung == Rung::Syntax {
            return trial.parse().await;
        }
        trial.read(&asked.ran.evidence, asked.now).await
    }

    /// What no snapshot holds, as it was in this state. `None` when nobody noted that.
    fn untracked_at(&self, point: &Point) -> Option<Arc<Untracked>> {
        let now = self.start.as_ref()?.untracked.as_ref()?;
        let then = point.unsaved()?;
        match now.short().as_ref() == Some(then) {
            true => Some(now.clone()),
            false => Some(Arc::new(now.at(then))),
        }
    }
}

/// A check that failed, and all that is needed to find out whose that is.
struct Asked<'a> {
    check: &'a Check,
    job: &'a Job,
    ran: &'a Ran,
    now: &'a Findings,
    place: &'a Place,
    limit: Duration,
    cancel: &'a CancellationToken,
}

/// A state in which failures are there.
struct End {
    /// Who changed files since the state before it.
    by: By,
    /// The check passed at some moment since then.
    has_passed: bool,
    failures: Vec<usize>,
}

/// Failures were not there in one state, and are in the next one.
struct Gap<'a> {
    before: &'a [Point],
    without: &'a Point,
    with: &'a Point,
}

impl Said {
    /// Which of the present failures were at these places then.
    fn still(&self, some: &[usize], asked: &Asked<'_>, moved: &Moved) -> Vec<usize> {
        let now = asked.now;
        match &self.reading {
            _ if some.is_empty() => Vec::new(),
            Reading::Failed { findings, .. } => now.still(&findings.only(some), moved),
            // It hangs or crashes still.
            _ if self.status == asked.ran.evidence.status => now.places(),
            _ => Vec::new(),
        }
    }

    /// The places of what it said beside failures.
    fn no_failures(&self) -> Vec<usize> {
        match &self.reading {
            Reading::Failed { findings, .. } => findings.no_failures(),
            _ => Vec::new(),
        }
    }

    /// Whose these failures were then. Those that stay open were old.
    fn whose(&self, asked: &Asked<'_>, moved: &Moved, failures: Vec<usize>) -> Trail {
        let mut trail = Trail::new(failures);
        for one in self.still(&self.own, asked, moved) {
            trail.is_known(one, CHAT);
        }
        for (why, some) in by_reason(&self.unclear) {
            let open = trail.open();
            let mut some = self.still(&some, asked, moved);
            some.retain(|one| open.contains(one));
            for one in some {
                trail.is_unclear(one, why);
            }
        }
        trail
    }
}

fn by_reason(unclear: &Unclear) -> BTreeMap<&str, Vec<usize>> {
    let mut reasons: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (one, why) in unclear {
        reasons.entry(why).or_default().push(*one);
    }
    reasons
}

impl Asked<'_> {
    /// For the next turns. `before` is what it had said about the start of this one.
    fn said(&self, trail: &Trail, before: Option<&Findings>) -> Said {
        let evidence = &self.ran.evidence;
        let findings = match before {
            Some(before) => self.now.clone().varying_as(before),
            None => self.now.clone(),
        };
        let findings = findings.kept();
        let mut own = trail.own.clone();
        if own.len() == self.now.places().len() {
            own.extend(self.now.no_failures());
        } else if evidence.status != Status::Failed {
            // The names are not kept then.
            own.clear();
        }
        Said {
            check: self.check.clone(),
            status: evidence.status,
            own,
            unclear: trail.unclear.clone(),
            reading: match evidence.status {
                Status::Failed => Reading::Failed {
                    findings: Box::new(findings),
                    exit_code: evidence.exit_code,
                    doubt: None,
                },
                status => Reading::Unknown(stopped(status).into()),
            },
        }
    }
}

/// Whether there was anything that a check of this kind could have been wrong about.
fn concerned(files: &HashSet<String>, dir: &Path, kind: Option<Kind>) -> bool {
    files.iter().map(Path::new).any(|file| {
        file.starts_with(dir) && kind.is_none_or(|kind| Kind::of_source(file) == Some(kind))
    })
}

pub(super) fn read(ran: &Ran, job: &Job, folders: &[PathBuf], doubt: Option<String>) -> Reading {
    let unknown = |why: &str| Reading::Unknown(why.into());
    match ran.evidence.status {
        // Nothing to run is nothing that failed.
        Status::Passed | Status::Skipped => Reading::Passed,
        Status::Failed | Status::FailedBefore => Reading::Failed {
            findings: Box::new(ran.findings(
                job,
                &folders.iter().map(PathBuf::as_path).collect::<Vec<_>>(),
            )),
            exit_code: ran.evidence.exit_code,
            doubt,
        },
        Status::Unavailable => unknown("it could not be started for the earlier files"),
        status => unknown(stopped(status)),
    }
}

/// Why nobody knows more of a check that did not come to its end.
fn stopped(status: Status) -> &'static str {
    match status {
        Status::TimedOut => "it took too long then as well",
        Status::Signalled => "it crashed then as well",
        _ => "it had no clear result for the earlier files",
    }
}

fn told(
    evidence: &Evidence,
    now: &Findings,
    blame: &Blame,
    missing: &[String],
    title: &str,
) -> Evidence {
    let gone = match missing {
        [] => String::new(),
        some => format!("No longer there: {}", listed(some, ", ")),
    };
    let said = &evidence.output;
    let (status, output) = match blame {
        Blame::Change if gone.is_empty() => (evidence.status, said.clone()),
        Blame::Change => (evidence.status, format!("{said}\n{gone}")),
        Blame::Partly(some, unclear) => {
            let own = trim(&now.about(some), evidence.status);
            let mut text = format!("{title}:\n{own}");
            for (why, some) in by_reason(unclear) {
                let what = format!("more, and nobody knows whether they are new ({why})");
                text += &format!(
                    "{} {what}:\n- {}\n",
                    some.len(),
                    listed(&now.names(&some), "\n- ")
                );
            }
            text += &old(now, some, unclear);
            (evidence.status, text + &gone)
        }
        Blame::Before => {
            let what = match now.count() {
                0 => "It failed in the same way before this change.".to_owned(),
                1 => "1 problem, which was there before this change.".to_owned(),
                count => format!("{count} problems, all there before this change."),
            };
            let first = format!("{what} {gone}");
            let output = format!("{}\n{said}", first.trim_end());
            (Status::FailedBefore, output)
        }
        Blame::Unknown(unclear) => {
            let whys: Vec<&str> = by_reason(unclear).into_keys().collect();
            let what = format!(
                "It fails, and nobody knows whether it did before this change: {}.",
                whys.join("; ")
            );
            let old = old(now, &[], unclear);
            (Status::Inconclusive, format!("{what}\n{old}{said}"))
        }
    };
    Evidence {
        status,
        output,
        ..evidence.clone()
    }
}

/// All but these.
fn old(now: &Findings, own: &[usize], unclear: &Unclear) -> String {
    let mut old = now.places();
    old.retain(|one| !own.contains(one) && !unclear.contains_key(one));
    match old.len() {
        0 => String::new(),
        count => format!(
            "Not new, {count}:\n- {}\n",
            listed(&now.names(&old), "\n- ")
        ),
    }
}

fn listed(names: &[String], separator: &str) -> String {
    const SHOWN: usize = 20;
    let mut text = names[..names.len().min(SHOWN)].join(separator);
    if names.len() > SHOWN {
        text += &format!("{separator}{} more", names.len() - SHOWN);
    }
    text
}
