//! What the checks said about the files before a change, so that the change answers only for what it
//! broke. Nothing is run twice while all checks pass, nor for what is known from the turns before.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::copy::Setting;
use super::detect::Kind;
use super::findings::{Difference, Findings};
use super::history::{By, CHAT, Check, History, Noted, OTHERS, Own, Point, Said, Trail, UNCLEAR};
use super::moved::Moved;
use super::run::{Job, Ran, trim};
use super::trial::Trial;
use super::untracked::{Beside, Untracked};
use super::{Evidence, Rung, Status, shelf};
use crate::Result;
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
        findings: Findings,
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
    /// The problems at these places are the change's. The others are old, unless there is a reason
    /// why nobody knows.
    Partly(Vec<usize>, Option<String>),
    Before,
    Unknown(String),
}

impl Blame {
    fn of(trail: &Trail, now: &Findings) -> Self {
        match (trail.own.len(), &trail.doubt) {
            (0, None) => Self::Before,
            (0, Some(why)) => Self::Unknown(why.clone()),
            (all, _) if all == now.places().len() => Self::Change,
            (_, doubt) => {
                let mut own = trail.own.clone();
                own.sort_unstable();
                Self::Partly(own, doubt.clone())
            }
        }
    }

    /// The same with those in `taken` blamed on the change as well.
    fn with(self, taken: &Findings, now: &Findings, moved: &Moved) -> Self {
        let (mut own, doubt) = match &self {
            Self::Change => return self,
            Self::Partly(some, doubt) => (some.clone(), doubt.clone()),
            Self::Before => (Vec::new(), None),
            Self::Unknown(why) => (Vec::new(), Some(why.clone())),
        };
        own.extend(now.also_in(taken, moved));
        own.sort_unstable();
        own.dedup();
        match own.len() {
            // It names nothing one by one, or did not then, so it was taken on as a whole.
            _ if taken.count() == 0 => Self::Change,
            all if all == now.count() => Self::Change,
            0 => self,
            _ => Self::Partly(own, doubt),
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
        let noted = Beside::now(&self.workspace, checkpoint).await.noted();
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
                    own: Own::All,
                    doubt: None,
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
        let is_earlier = trail.earlier > 0 && taken.is_none();
        let title = match (taken, is_earlier) {
            (Some(_), _) => "Still to repair",
            (None, false) => "New since this change",
            (None, true) if trail.earlier == trail.own.len() => {
                "From an earlier change in this chat"
            }
            (None, true) => "From this change and an earlier one in this chat",
        };
        let mut told = told(&evidence, &now, &blame, &missing, title);
        if is_earlier && matches!(blame, Blame::Change) {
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
                    Reading::Failed { findings, .. } => Some(findings.clone()),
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
        let mut trail = Trail::new(asked.now.places());
        let mut next = None;
        let mut only_chat = true;
        if self.passed.iter().any(|passed| passed.covers(asked.check)) {
            trail.went(By::Chat);
            trail.end();
            return (trail, None);
        }
        let by = self.start.as_ref().map(|start| start.by);
        // Without a start nobody has said that something changes.
        let mut by = by.unwrap_or(By::Unknown("no snapshot could be taken before the change"));
        for (at, point) in points.iter().enumerate().rev() {
            trail.went(by);
            only_chat &= by == By::Chat;
            by = point.by;
            if let Some(said) = point.said(asked.check) {
                self.recall(asked, point, said, &mut trail).await;
            } else if let Some(reading) = self.reading(asked, point) {
                let moved = self.moved(asked, point, reading).await;
                let (fine, unsure) = self.compare(asked, point, reading, &moved).await;
                trail.is_not_there(&fine);
                match unsure {
                    Some(why) => trail.is_unsure(&why),
                    None => trail.is_there(),
                }
            } else {
                if next.is_none() && trail.is_hopeless() {
                    break;
                }
                trail.is_unsure("nobody has looked");
                // Where only the chat changed files, one look at how that began can say enough.
                if only_chat || next.is_none() {
                    next = Some(at);
                }
            }
            if point.passed(asked.check) {
                trail.went(By::Chat);
                trail.end();
            }
            if trail.open.is_empty() {
                break;
            }
        }
        trail.went(by);
        trail.end();
        let next = next.filter(|_| trail.doubt.is_some());
        (trail, next)
    }

    /// Takes over what the check said when a turn was over.
    async fn recall(&self, asked: &Asked<'_>, point: &Point, said: &Said, trail: &mut Trail) {
        let now = asked.now;
        let moved = self.moved(asked, point, &said.reading).await;
        let own = match &said.own {
            // It hangs or crashes still.
            Own::All if said.status == asked.ran.evidence.status && !said.names_it() => {
                now.places()
            }
            Own::All => match &said.reading {
                Reading::Failed { findings, .. } => now.still(findings, &moved),
                _ => Vec::new(),
            },
            Own::These(findings) => now.still(findings, &moved),
            Own::Nothing => Vec::new(),
        };
        trail.is_known(&own, CHAT);
        let (fine, unsure) = self.compare(asked, point, &said.reading, &moved).await;
        trail.is_not_there(&fine);
        let open = trail.open.clone();
        match (unsure, &said.doubt) {
            (Some(why), _) => trail.is_unsure(&why),
            (None, Some(why)) => {
                trail.is_unsure(why);
                trail.is_known(&open, UNCLEAR);
            }
            (None, None) => trail.is_known(&open, OTHERS),
        }
    }

    /// Which of the failures were not there by this reading, and why nobody knows about the others.
    async fn compare(
        &self,
        asked: &Asked<'_>,
        point: &Point,
        reading: &Reading,
        moved: &Moved,
    ) -> (Vec<usize>, Option<String>) {
        let now = asked.now;
        let (then, exit_code, doubt) = match reading {
            Reading::Passed => return (now.places(), None),
            // Whatever is wrong in a file that came later came with it.
            Reading::Unknown(why) => {
                return (self.made_since(asked, point).await, Some(why.clone()));
            }
            Reading::Failed {
                findings,
                exit_code,
                doubt,
            } => (findings, exit_code, doubt),
        };
        let evidence = &asked.ran.evidence;
        if evidence.status != Status::Failed {
            // It came to an end then.
            return (now.places(), None);
        }
        match now.since(then, moved) {
            Difference::New(some) => {
                let unsure = || now.unsure_besides(then, &some, moved).map(str::to_owned);
                let doubt = doubt.clone().or_else(unsure);
                (some, doubt)
            }
            Difference::Unclear(why) => (Vec::new(), Some(why.into())),
            // Some runners end with the number of failed tests.
            Difference::Nothing
                if *exit_code != evidence.exit_code && then.count() == now.count() =>
            {
                let why = "it failed then too, but ended in another way";
                (Vec::new(), Some(why.into()))
            }
            Difference::Nothing => (Vec::new(), doubt.clone()),
        }
    }

    /// Where the lines of code that this reading names are now.
    async fn moved(&self, asked: &Asked<'_>, point: &Point, reading: &Reading) -> Moved {
        let dir = &asked.job.dir;
        let Reading::Failed { findings, .. } = reading else {
            return Moved::anywhere(dir);
        };
        let state = self.state(point);
        let both = (findings, asked.now);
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

impl Asked<'_> {
    /// For the next turns. `before` is what it had said about the start of this one.
    fn said(&self, trail: &Trail, before: Option<&Findings>) -> Said {
        let evidence = &self.ran.evidence;
        let findings = match before {
            Some(before) => self.now.clone().varying_as(before),
            None => self.now.clone(),
        };
        let findings = findings.kept();
        let own = match trail.own.len() {
            0 => Own::Nothing,
            all if all == self.now.places().len() => Own::All,
            _ => Own::These(findings.only(&trail.own)),
        };
        Said {
            check: self.check.clone(),
            status: evidence.status,
            reading: match evidence.status {
                Status::Failed => Reading::Failed {
                    findings,
                    exit_code: evidence.exit_code,
                    doubt: None,
                },
                status => Reading::Unknown(stopped(status).into()),
            },
            own,
            doubt: trail.doubt.clone(),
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
            findings: ran.findings(
                job,
                &folders.iter().map(PathBuf::as_path).collect::<Vec<_>>(),
            ),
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
        Blame::Partly(some, doubt) => {
            let own = trim(&now.about(some), evidence.status);
            let names = now.others(some);
            let (count, others) = (names.len(), listed(&names, "\n- "));
            let rest = match doubt {
                None => format!("Not new, {count}:"),
                Some(why) => {
                    format!("{count} more, and nobody knows whether they are new ({why}):")
                }
            };
            let text = format!("{title}:\n{own}{rest}\n- {others}\n{gone}");
            (evidence.status, text)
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
        Blame::Unknown(why) => {
            let what =
                format!("It fails, and nobody knows whether it did before this change: {why}.");
            (Status::Inconclusive, format!("{what}\n{said}"))
        }
    };
    Evidence {
        status,
        output,
        ..evidence.clone()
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
