//! What the checks said about the files before a change, so that the change answers only for what it
//! broke. Nothing is run twice while all checks pass.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use super::copy::Setting;
use super::detect::Kind;
use super::findings::{Difference, Findings};
use super::run::{Job, Ran, trim};
use super::trial::Trial;
use super::untracked::Untracked;
use super::{Evidence, Rung, Status, shelf};
use crate::Result;
use crate::permissions::{Place, State, checkpoint};
use crate::protocol::{LiveEvent, LiveSink};
use crate::workspace::{Workspace, slashed};

pub struct Before {
    workspace: Workspace,
    live: LiveSink,
    start: Option<Start>,
    /// What the checks said about the files at the start.
    known: HashMap<Check, Reading>,
    /// Checks that passed since. What breaks after that is new, whatever was wrong at the start.
    passed: HashSet<Check>,
    /// What the running checks on finished work say, which is what the next turn starts from.
    said: Option<HashMap<Check, Reading>>,
    last: Option<Last>,
    /// Folders with earlier files that Python imports from, although a test runs in the copy.
    imports: Vec<PathBuf>,
}

struct Start {
    state: State,
    /// What no snapshot holds. `None` when only the recorded files are meant to be compared.
    untracked: Option<Arc<Untracked>>,
}

/// The state in which a turn left the files, and what the checks said about it.
struct Last {
    checkpoint: String,
    said: HashMap<Check, Reading>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Check {
    rung: Rung,
    dir: PathBuf,
    argv: Vec<String>,
    targets: Vec<String>,
}

#[derive(Debug, Clone)]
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

impl Before {
    pub fn new(workspace: Workspace, live: LiveSink) -> Self {
        Self {
            workspace,
            live,
            start: None,
            known: HashMap::new(),
            passed: HashSet::new(),
            said: None,
            last: None,
            imports: Vec::new(),
        }
    }

    /// For a change that is everything since a commit of the user's repository.
    pub fn commit(workspace: Workspace, live: LiveSink, id: &str) -> Self {
        let start = Start {
            state: State::Commit(id.into()),
            untracked: None,
        };
        Self {
            start: Some(start),
            ..Self::new(workspace, live)
        }
    }

    /// A turn is about to change files. `None` when no snapshot of them could be taken.
    pub async fn start(&mut self, checkpoint: Option<&str>) {
        let known = std::mem::take(&mut self.known);
        // A turn that ended without checks may have left everything as it was.
        let last = self.last.take().or_else(|| match self.start.take()?.state {
            State::Checkpoint(checkpoint) => Some(Last {
                checkpoint,
                said: known,
            }),
            State::Commit(_) => None,
        });
        self.passed.clear();
        self.said = None;
        // Said when a copy is needed and cannot be made. Nothing depends on it here.
        let _ = tokio::task::spawn_blocking(shelf::tidy).await;
        self.start = None;
        if let Some(id) = checkpoint {
            let state = State::Checkpoint(id.into());
            // Without it nothing is known about the start of this turn.
            let untracked = Untracked::note(&self.workspace, &state).await.ok();
            self.start = untracked.map(|untracked| Start {
                state,
                untracked: Some(Arc::new(untracked)),
            });
        }
        if let (Some(last), Some(now)) = (last, checkpoint) {
            let moved = checkpoint::changed(&self.workspace, &last.checkpoint, now).await;
            // When that cannot be found out, the checks are run again.
            if moved.is_ok_and(|moved| moved.is_empty()) {
                self.known = last.said;
            }
        }
    }

    /// The next checks are the ones on finished work.
    pub fn finishing(&mut self) {
        self.said = Some(HashMap::new());
    }

    /// The turn is over, with the files as in this checkpoint. `None` when they moved during the checks.
    pub fn finished(&mut self, checkpoint: Option<&str>) {
        let said = self.said.take();
        self.last = checkpoint.zip(said).map(|(id, said)| Last {
            checkpoint: id.into(),
            said,
        });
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
                self.say(check, Reading::Passed);
            }
            return ran.evidence;
        }
        let started = Instant::now();
        let place = Place::of(&self.workspace).await;
        let before = self.reading(&check, job, &ran, &place, limit, cancel).await;
        if cancel.is_cancelled() {
            return job.evidence(Status::Inconclusive, "cancelled");
        }
        let now = ran.findings(job, &[self.workspace.root(), &place.top]);
        let blame = self.blame(job, &ran.evidence, &now, &before).await;
        // A failure that a turn leaves behind stays its own in the next one, which is there to repair it.
        let next = match blame {
            Blame::Change | Blame::Partly(..) => before,
            Blame::Before | Blame::Unknown(_) => Reading::Failed {
                findings: match &before {
                    Reading::Failed { findings, .. } => now.clone().varying_as(findings),
                    _ => now.clone(),
                },
                exit_code: ran.evidence.exit_code,
                doubt: None,
            },
        };
        self.say(check, next);
        let mut evidence = ran.evidence;
        evidence.duration_ms += started.elapsed().as_millis() as u64;
        told(evidence, &now, blame)
    }

    fn say(&mut self, check: Check, reading: Reading) {
        if let Some(said) = &mut self.said {
            said.insert(check, reading);
        }
    }

    fn check(&self, job: &Job) -> Check {
        Check {
            rung: job.rung,
            dir: self.inside(&job.dir),
            argv: job.argv.clone(),
            targets: job.targets.clone(),
        }
    }

    fn inside(&self, path: &Path) -> PathBuf {
        path.strip_prefix(self.workspace.root())
            .unwrap_or(path)
            .to_path_buf()
    }

    async fn blame(
        &self,
        job: &Job,
        evidence: &Evidence,
        now: &Findings,
        before: &Reading,
    ) -> Blame {
        let (then, exit_code, doubt) = match before {
            Reading::Passed => return Blame::Change,
            Reading::Unknown(why) => {
                // Whatever is wrong in a file that came with the change came with it too.
                let made = self.made_since(job, now).await;
                return match made.is_empty() {
                    true => Blame::Unknown(why.clone()),
                    false if made.len() == now.count() => Blame::Change,
                    false => Blame::Partly(made, Some(why.clone())),
                };
            }
            Reading::Failed {
                findings,
                exit_code,
                doubt,
            } => (findings, exit_code, doubt),
        };
        if evidence.status != Status::Failed {
            // It came to an end then.
            return Blame::Change;
        }
        let gone = |file: &str| !job.dir.join(file).exists();
        match now.since(then, gone) {
            Difference::New(some) if some.len() == now.count() => Blame::Change,
            Difference::New(some) => {
                let unsure = || now.unsure_besides(then, &some).map(str::to_owned);
                let doubt = doubt.clone().or_else(unsure);
                Blame::Partly(some, doubt)
            }
            Difference::Unclear(why) => Blame::Unknown(why.into()),
            Difference::Nothing if *exit_code != evidence.exit_code => {
                Blame::Unknown("it failed then too, but ended in another way".into())
            }
            Difference::Nothing => match doubt {
                Some(why) => Blame::Unknown(why.clone()),
                None => Blame::Before,
            },
        }
    }

    async fn made_since(&self, job: &Job, now: &Findings) -> Vec<usize> {
        let Some(start) = &self.start else {
            return Vec::new();
        };
        // Without the list nothing is certain, so nothing is blamed.
        let Ok(then) = start.state.files(&self.workspace).await else {
            return Vec::new();
        };
        let dir = self.inside(&job.dir);
        now.in_files(|file| !then.contains(&slashed(&dir.join(file))))
    }

    async fn reading(
        &mut self,
        check: &Check,
        job: &Job,
        ran: &Ran,
        place: &Place,
        limit: Duration,
        cancel: &CancellationToken,
    ) -> Reading {
        let whole = Check {
            targets: Vec::new(),
            ..check.clone()
        };
        for check in [&whole, check] {
            if self.passed.contains(check) {
                return Reading::Passed;
            }
            if let Some(known) = self.known.get(check) {
                return known.clone();
            }
        }
        let reading = match self.look_back(job, ran, place, limit, cancel).await {
            Ok(reading) => reading,
            Err(error) => Reading::Unknown(format!(
                "the earlier files could not be laid out for it ({error})"
            )),
        };
        if !cancel.is_cancelled() {
            self.known.insert(check.clone(), reading.clone());
        }
        reading
    }

    /// Runs the check on a copy of the files as they were. `ran` is how it ended in the project.
    async fn look_back(
        &mut self,
        job: &Job,
        ran: &Ran,
        place: &Place,
        limit: Duration,
        cancel: &CancellationToken,
    ) -> Result<Reading> {
        let Some(start) = &self.start else {
            let why = "no snapshot could be taken before the change";
            return Ok(Reading::Unknown(why.into()));
        };
        let what = "checking whether that failed before the change";
        self.live.send(LiveEvent::Checking { what: what.into() });
        let dir = self.inside(&job.dir);
        let files = start.state.files(&self.workspace).await?;
        if !concerned(&files, &dir, job.kind) {
            return Ok(Reading::Passed);
        }
        let mut trial = Trial {
            setting: Setting {
                workspace: &self.workspace,
                place,
                state: &start.state,
                untracked: start.untracked.clone(),
                dir: &dir,
                command: job.command_anywhere(),
                cancel,
            },
            job,
            limit,
            cancel,
            imports: &mut self.imports,
        };
        if job.rung == Rung::Syntax {
            return trial.parse().await;
        }
        let now = ran.findings(job, &[self.workspace.root(), &place.top]);
        trial.read(&ran.evidence, &now).await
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
        Status::TimedOut => unknown("it took too long then as well"),
        Status::Signalled => unknown("it crashed then as well"),
        Status::Inconclusive => unknown("it had no clear result for the earlier files"),
    }
}

fn told(evidence: Evidence, now: &Findings, blame: Blame) -> Evidence {
    let (status, output) = match blame {
        Blame::Change => return evidence,
        Blame::Partly(some, doubt) => {
            let rest = now.count() - some.len();
            let new = now.about(&some);
            let known = doubt.map_or("not new".to_owned(), |why| {
                format!("and nobody knows whether they are new: {why}")
            });
            let text = format!("New since this change:\n{new}({rest} more, {known})\n");
            (evidence.status, trim(&text, evidence.status))
        }
        Blame::Before => {
            let what = match now.count() {
                0 => "It failed in the same way before this change.".to_owned(),
                1 => "1 problem, which was there before this change.".to_owned(),
                count => format!("{count} problems, all there before this change."),
            };
            let output = format!("{what}\n{}", evidence.output);
            (Status::FailedBefore, output)
        }
        Blame::Unknown(why) => {
            let what =
                format!("It fails, and nobody knows whether it did before this change: {why}.");
            let output = format!("{what}\n{}", evidence.output);
            (Status::Inconclusive, output)
        }
    };
    Evidence {
        status,
        output,
        ..evidence
    }
}
