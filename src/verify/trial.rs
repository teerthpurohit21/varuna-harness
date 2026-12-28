//! Runs a failed check on the files as they were, and on a copy of the present ones as well: only
//! where it fails there as it does in the project does a copy say anything about it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::before::{Reading, read};
use super::copy::{Copy, Files, Setting};
use super::detect;
use super::findings::Findings;
use super::guard;
use super::run::{self, Job};
use super::{Evidence, Rung, Status, parse};
use crate::Result;
use crate::workspace::{Workspace, slashed};

pub(super) struct Trial<'a> {
    pub setting: Setting<'a>,
    pub job: &'a Job,
    pub limit: Duration,
    pub cancel: &'a CancellationToken,
    /// Folders of the project that Python imports from, although a test runs in the copy.
    pub imports: &'a mut Vec<PathBuf>,
}

/// How a check ended on a copy.
struct Tried {
    status: Status,
    reading: Reading,
    copy: Copy,
}

fn unknown(why: impl Into<String>) -> Reading {
    Reading::Unknown(why.into())
}

impl Trial<'_> {
    /// What the check says about the earlier files. `ran` and `now` are how it ended in the project.
    pub async fn read(&mut self, ran: &Evidence, now: &Findings) -> Result<Reading> {
        if self
            .setting
            .untracked
            .as_ref()
            .is_some_and(|noted| noted.is_cut)
        {
            return Ok(unknown(
                "the project has too many files that no snapshot holds",
            ));
        }
        if !only_reads(self.job) && !guard::is_there() {
            return Ok(unknown(
                "this system cannot keep a check on a copy from writing into the project",
            ));
        }
        let earlier = self.on(Files::Earlier).await?;
        let copy = earlier.copy;
        let is_exact = copy.missing().is_none()
            && !copy.leads.outside
            && copy.leads.to_itself.is_none()
            && !copy.is_missing_above();
        let itself = copy.leads.to_itself.as_ref();
        let itself = itself.map(|name| format!("{name} names the project by its full path"));
        let lost = self.lost(&copy).await;
        let is_enough = match &earlier.reading {
            Reading::Unknown(_) => true,
            Reading::Passed => is_exact,
            Reading::Failed { .. } => false,
        };
        if is_enough {
            copy.remove().await;
            return Ok(earlier.reading);
        }

        let (present, ()) = tokio::join!(self.on(Files::Present), copy.remove());
        let present = present?;
        let missing = present.copy.missing().map(str::to_owned);
        present.copy.remove().await;
        let again = match &present.reading {
            Reading::Failed {
                findings,
                exit_code,
                ..
            } if *exit_code == ran.exit_code && findings.agrees_with(now) => Some(findings),
            _ => None,
        };
        let is_fair = match ran.status {
            Status::Failed => again.is_some(),
            status => present.status == status,
        };
        if !is_fair {
            let why = itself
                .or(missing)
                .map_or(String::new(), |why| format!(" ({why})"));
            return Ok(unknown(format!(
                "in a copy of the project it ends in another way{why}"
            )));
        }
        Ok(match earlier.reading {
            Reading::Failed {
                mut findings,
                exit_code,
                ..
            } => {
                if let Some(again) = again {
                    findings.learn_from(now, again);
                }
                Reading::Failed {
                    findings,
                    exit_code,
                    doubt: itself.or(lost),
                }
            }
            other => other,
        })
    }

    /// Whether these files could be parsed then. Nothing of the project runs for that.
    pub async fn parse(&self) -> Result<Reading> {
        let (shelf, project) = Copy::of_recorded(&self.setting).await?;
        let root = self.setting.workspace.root();
        let scope = self.job.scope.iter();
        let scope: Vec<PathBuf> = scope
            .map(|file| file.strip_prefix(root).unwrap_or(file).to_path_buf())
            .collect();
        let noted = self.setting.untracked.as_ref();
        let is_unknown = |file: &&PathBuf| {
            let inside = self.setting.place.inside.join(file);
            !project.join(file).exists() && noted.is_some_and(|noted| noted.had(&inside))
        };
        if let Some(file) = scope.iter().find(is_unknown) {
            return Ok(unknown(format!("no snapshot holds '{}'", slashed(file))));
        }
        let ran = parse(&Workspace::at(&project)?, &scope);
        let reading = read(&ran, self.job, &[project], None);
        drop(shelf);
        Ok(reading)
    }

    async fn on(&mut self, which: Files) -> Result<Tried> {
        let copy = Copy::lay_out(&self.setting, which).await?;
        let (status, reading) = self.ask(&copy, which).await?;
        Ok(Tried {
            status,
            reading,
            copy,
        })
    }

    async fn ask(&mut self, copy: &Copy, which: Files) -> Result<(Status, Reading)> {
        let job = self.job;
        let mut then = Job {
            dir: copy.project().join(self.setting.dir),
            env: copy.env(self.imports),
            ..job.clone()
        };
        if let Some(program) = then.argv.first_mut()
            && let Some(own) = copy.own(Path::new(program))
        {
            *program = own.display().to_string();
        }
        then.targets.retain(|target| then.dir.join(target).exists());
        if then.targets.is_empty() && !job.targets.is_empty() {
            return Ok((Status::Passed, Reading::Passed));
        }
        if let Some(kind) = job.kind {
            let had = detect::jobs(&copy.project(), kind, &then.dir, &[], job.rung);
            if !had.iter().any(|had| is_same_program(had, job)) {
                return Ok((
                    Status::Unavailable,
                    unknown("the project had no such check then"),
                ));
            }
        }
        let held = copy.guard(false)?;
        let mut ran = run::held(&then, held.as_ref(), self.limit, self.cancel).await;
        let may_import = which == Files::Earlier
            && job.rung == Rung::Test
            && ran.evidence.rejects()
            && self.imports.is_empty()
            && copy.uses_python();
        if may_import {
            // Only to see what it loads when it can.
            copy.forget_imports()?;
            let open = copy.guard(true)?;
            run::held(&then, open.as_ref(), self.limit, self.cancel).await;
            *self.imports = copy.imports();
            if !self.imports.is_empty() {
                copy.forget_imports()?;
                then.env = copy.env(self.imports);
                ran = run::held(&then, held.as_ref(), self.limit, self.cancel).await;
            }
        }
        let reading = read(&ran, &then, &copy.folders(), None);
        Ok((ran.evidence.status, reading))
    }

    /// Why the failure may come from something that the change removed, and that a snapshot does not
    /// hold. Without it the copies of the earlier and the present files are alike in that.
    async fn lost(&self, copy: &Copy) -> Option<String> {
        let noted = self.setting.untracked.clone()?;
        let top = self.setting.place.top.clone();
        let lost = tokio::task::spawn_blocking(move || noted.lost(&top)).await;
        let Ok(lost) = lost else {
            return Some("it could not be found out what is gone from the project".into());
        };
        let gone = copy.unmade(&lost)?;
        Some(format!(
            "'{}' is gone, and no snapshot holds it",
            slashed(gone)
        ))
    }
}

/// Whether it is a program that Varuna chose itself and that only reads a project, whatever its files
/// say.
fn only_reads(job: &Job) -> bool {
    let Some((program, args)) = job.argv.split_first().filter(|_| job.kind.is_some()) else {
        return false;
    };
    let name = Path::new(program).file_stem().unwrap_or_default();
    match name.to_str() {
        Some("cargo") => args.first().is_some_and(|arg| arg == "fmt"),
        Some("tsc") => args == ["--noEmit"],
        Some("gofmt" | "ruff" | "pyright") => true,
        _ => false,
    }
}

/// A program can be in the environment of the project at one time and on the computer at another.
fn is_same_program(one: &Job, other: &Job) -> bool {
    let parts = |job: &Job| {
        let (program, args) = job.argv.split_first()?;
        let name = Path::new(program).file_name()?.to_owned();
        Some((name, args.to_vec()))
    };
    parts(one) == parts(other)
}
