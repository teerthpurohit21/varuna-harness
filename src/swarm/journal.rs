//! The swarm on disk: `.varuna/swarms/<id>.json`, replaced whole on every transition.

use std::collections::HashSet;
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{AgentRun, Plan, Task, TaskReport, TaskState, validate};
use crate::backends::agent_cost;
use crate::process::at_work_in;
use crate::protocol::DelegateStatus;
use crate::redaction::redact_value;
use crate::session::{ASK_GIT, Origin, Session, SessionStore, origin_of};
use crate::vcs::git::{self, COPIES};
use crate::workspace::Workspace;
use crate::{Error, Result, state};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Record {
    pub task: Task,
    /// Why the last attempt was turned down. The next one starts from it.
    pub feedback: Option<String>,
    pub report: TaskReport,
}

impl Record {
    pub fn finished(&self) -> bool {
        matches!(self.report.state, TaskState::Merged | TaskState::NoChange)
    }

    /// The agent's part is complete; only checks, review or the merge are missing.
    pub fn agent_done(&self) -> bool {
        let last = self.report.attempts.last();
        self.feedback.is_none()
            && last.is_some_and(|run| run.status == Some(DelegateStatus::Completed))
    }

    /// The vendor session to continue. One that already failed to continue is given up.
    pub fn session(&self) -> Option<String> {
        let (last, earlier) = self.report.attempts.split_last()?;
        let gone = last.status == Some(DelegateStatus::Failed)
            && earlier.last().map(|run| &run.session_ref) == Some(&last.session_ref);
        last.session_ref.clone().filter(|_| !gone)
    }

    pub fn next(&self) -> String {
        let report = &self.report;
        let mut what = if report.state == TaskState::Merged {
            "already merged, not run again".to_owned()
        } else if self.finished() {
            "changed nothing last time, not run again".to_owned()
        } else if self.agent_done() {
            "its agent had finished: check and merge what it left".to_owned()
        } else if report.attempts.is_empty() {
            "starts".to_owned()
        } else if self.session().is_some() {
            "continues in its worktree and its agent's session".to_owned()
        } else {
            "continues in its worktree with a new agent session".to_owned()
        };
        if let Some(command) = self.task.verify.as_ref().filter(|_| !self.finished()) {
            what.push_str(&format!("; check: {command}"));
        }
        format!("{:<18} {:<7} {what}", report.id, report.agent)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct State {
    pub id: String,
    pub integration_branch: String,
    /// While a merge is being checked: the commit the branch returns to if that never ends.
    pub merging_from: Option<String>,
    /// Part of a chat turn. What it left to do is said in the chat, not taken up by `--resume`.
    #[serde(default)]
    pub team: bool,
    pub tasks: Vec<Record>,
}

#[derive(Debug)]
pub(super) struct Journal {
    path: PathBuf,
    state: Mutex<State>,
    /// What this process spent. Apart from the user's own sessions, because `undo` and
    /// `--resume` act on the newest of those.
    costs: Mutex<Option<Session>>,
    _lock: File,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn branch(id: &str) -> String {
    format!("varuna/swarm-{id}")
}

impl Journal {
    pub fn create(workspace: &Workspace, tasks: Vec<Record>, team: bool) -> Result<Self> {
        let dir = workspace.state_dir().join("swarms");
        state::folder(&dir)?;
        let id = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
        let lock = lock(&dir, &id)?;
        let state = State {
            integration_branch: branch(&id),
            id,
            merging_from: None,
            team,
            tasks,
        };
        let journal = Self::new(&dir, state, lock);
        journal.update(|_| ())?;
        Ok(journal)
    }

    pub fn open(workspace: &Workspace, id: &str) -> Result<(Self, Origin)> {
        let dir = workspace.state_dir().join("swarms");
        let brought = git::kept_now(&dir, ".json", ASK_GIT);
        let id = if id == "latest" {
            latest(&dir, &brought)?
        } else {
            id.to_owned()
        };
        let known = !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric());
        if !known || !dir.join(format!("{id}.json")).is_file() {
            return Err(Error::Config(format!(
                "there is no swarm '{id}' here; `varuna swarm --resume` takes the newest unfinished one"
            )));
        }
        let lock = lock(&dir, &id)?;
        let worktrees = workspace.state_dir().join(COPIES).join(&id);
        if let Some(pid) = at_work_in(&worktrees) {
            return Err(Error::Other(format!(
                "process {pid} is still working in {}, left over from the interrupted run; wait for it or stop it with `kill {pid}`",
                worktrees.display()
            )));
        }
        // Read only now: its last owner may have written until it let go of the lock.
        let mut state = read(&dir, &id)?;
        if state.tasks.iter().all(Record::finished) {
            return Err(Error::Other(format!(
                "swarm {id} has nothing left to do; its work is on {}",
                state.integration_branch
            )));
        }
        let origin = origin_of(&format!("{id}.json"), &brought);
        if origin != Origin::Here {
            // It could name any session that the user has with that agent.
            let runs = state.tasks.iter_mut();
            let runs = runs.flat_map(|task| &mut task.report.attempts);
            runs.for_each(|run| run.session_ref = None);
        }
        Ok((Self::new(&dir, state, lock), origin))
    }

    fn new(dir: &Path, state: State, lock: File) -> Self {
        Self {
            path: dir.join(format!("{}.json", state.id)),
            state: Mutex::new(state),
            costs: Mutex::default(),
            _lock: lock,
        }
    }

    fn dir(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new("."))
    }

    pub fn state(&self) -> State {
        locked(&self.state).clone()
    }

    /// Change the state and write it, atomically and before returning.
    pub fn update(&self, change: impl FnOnce(&mut State)) -> Result<()> {
        let mut state = locked(&self.state);
        change(&mut state);
        let value = redact_value(&serde_json::to_value(&*state)?, &[]);
        Ok(state::write(
            &self.path,
            &serde_json::to_vec_pretty(&value)?,
        )?)
    }

    pub fn record_cost(&self, run: &AgentRun, took: Duration) -> Result<()> {
        let mut costs = locked(&self.costs);
        let session = match &mut *costs {
            Some(session) => session,
            empty => {
                let mut session = SessionStore::new(self.dir(), Vec::new()).create()?;
                let goal = format!("swarm {}", locked(&self.state).id);
                session.append("swarm", json!({"goal": goal}))?;
                empty.insert(session)
            }
        };
        session.record_cost(&agent_cost(&run.agent, run.usage.unwrap_or_default(), took))
    }
}

/// Drop the state of a run nobody will resume. Branches and worktrees stay.
pub(super) fn forget(workspace: &Workspace, id: &str) {
    let dir = workspace.state_dir().join("swarms");
    for kind in ["json", "lock"] {
        let _ = std::fs::remove_file(dir.join(format!("{id}.{kind}")));
    }
}

fn lock(dir: &Path, id: &str) -> Result<File> {
    let path = dir.join(format!("{id}.lock"));
    state::check(&path)?;
    // Windows does not lock a file that is open for appending only.
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    // A child that is just being started holds a copy until it runs its program.
    for _ in 0..50 {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(10)),
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
    }
    Err(Error::SessionBusy(format!("swarm {id}")))
}

fn read(dir: &Path, id: &str) -> Result<State> {
    let path = dir.join(format!("{id}.json"));
    let damaged = |why: String| {
        Error::SessionCorrupt(format!(
            "{}: {why}. The work is still on the branches named {}*",
            path.display(),
            branch(id)
        ))
    };
    state::check(&path)?;
    let state: State = serde_json::from_slice(&std::fs::read(&path)?)
        .map_err(|e| damaged(format!("not a swarm state ({e})")))?;
    let tasks = state.tasks.iter().map(|r| r.task.clone()).collect();
    validate(&Plan { tasks }).map_err(|e| damaged(e.to_string()))?;
    if state.id != id || state.integration_branch != branch(id) {
        return Err(damaged("it belongs to another swarm".into()));
    }
    // These name folders and commits for git.
    if state.tasks.iter().any(|r| r.report.id != r.task.id) {
        return Err(damaged("a report belongs to another task".into()));
    }
    let is_commit = |id: &String| id.len() >= 40 && id.chars().all(|c| c.is_ascii_hexdigit());
    if !state.merging_from.as_ref().is_none_or(is_commit) {
        return Err(damaged("it does not name a commit to go back to".into()));
    }
    Ok(state)
}

/// The most recently written swarm of this user that still has work to do.
fn latest(dir: &Path, brought: &Result<HashSet<String>>) -> Result<String> {
    let none = || Error::Config("there is no unfinished swarm here".into());
    let mut found: Vec<_> = std::fs::read_dir(dir)
        .map_err(|_| none())?
        .flatten()
        .filter_map(|entry| {
            let id = entry
                .file_name()
                .to_str()?
                .strip_suffix(".json")?
                .to_owned();
            Some((entry.metadata().ok()?.modified().ok()?, id))
        })
        .collect();
    found.sort();
    let open =
        |id: &String| read(dir, id).is_ok_and(|s| !s.team && !s.tasks.iter().all(Record::finished));
    let mut newest_first = found.into_iter().rev().map(|(_, id)| id).filter(open);
    let newest = newest_first.next().ok_or_else(none)?;
    let is_ours = |id: &String| origin_of(&format!("{id}.json"), brought) == Origin::Here;
    if is_ours(&newest) {
        return Ok(newest);
    }
    let by_id = format!("To go on with it, name it: `varuna swarm --resume {newest}`");
    if let Err(why) = brought {
        return Err(Error::Other(format!(
            "git could not tell whether the unfinished swarm here came with the project ({why}). {by_id}"
        )));
    }
    newest_first.find(is_ours).ok_or_else(|| {
        Error::Other(format!(
            "there is no unfinished swarm of yours here. One came with the project. {by_id}"
        ))
    })
}
