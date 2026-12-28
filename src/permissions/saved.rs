//! What the user allowed for good in a project. Kept beside the list of trusted projects, so nothing in a
//! repository can add to it, and of no use in a project that is not trusted.
//!
//! One list per project that only turns a question into a yes, like opencode's
//! `packages/core/src/permission/saved.ts` and `PermissionPolicy.fallback` in `permission/policy.ts` (MIT).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::store::Store;
use super::trust::{self, Seen};
use crate::workspace::Workspace;
use crate::{Error, Result};

const STORE: Store = Store {
    file: "allowed.json",
    lock: "allowed.lock",
    mend: "answer again",
};

/// Canonical directory to its rules, in the order in which they were given.
type Rules = BTreeMap<PathBuf, Vec<String>>;

/// How long an answer holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holds {
    ThisChat,
    ForGood,
    /// It is kept, but the project is not trusted any more.
    NotNow,
}

#[derive(Debug, Clone)]
pub struct Saved {
    dir: PathBuf,
    project: Workspace,
}

impl Saved {
    pub fn of(project: &Workspace) -> Self {
        Self {
            dir: crate::config::user_data_dir(),
            project: project.clone(),
        }
    }

    /// In a folder of a test, which says whether the project is trusted.
    #[cfg(test)]
    pub fn in_folder(dir: &Path, project: &Workspace, trusted: bool) -> Self {
        trust::set_in(dir, project, trusted).unwrap();
        Self {
            dir: dir.into(),
            project: project.clone(),
        }
    }

    /// Everything saved for this project, whether it counts now or not.
    pub fn rules(&self) -> Result<Vec<String>> {
        let mut all: Rules = STORE.load(&self.dir)?;
        Ok(all.remove(self.project.root()).unwrap_or_default())
    }

    /// Whether they count: a pull can bring another program into a project, and then its trust ends.
    pub fn counts(&self) -> bool {
        trust::trusted_in(&self.dir, &self.project)
    }

    pub fn folder(&self) -> &Path {
        self.project.root()
    }

    /// The project as it is now, to ask whether the user trusts it.
    pub fn look(&self) -> Seen {
        trust::look_in(&self.dir, &self.project)
    }

    /// Trusts what was seen. Says whether that is still how the project is, or else it does not count.
    pub fn trust(&self, seen: Seen) -> Result<bool> {
        trust::trust_seen_in(&self.dir, &self.project, seen)?;
        Ok(self.counts())
    }

    pub fn add(&self, rule: &str) -> Result<()> {
        if !self.counts() {
            return Err(Error::Trust(
                "this project is not trusted. `varuna trust` changes that".into(),
            ));
        }
        STORE.change(&self.dir, |all: &mut Rules| {
            let rules = all.entry(self.project.root().to_path_buf()).or_default();
            if !rules.iter().any(|known| known == rule) {
                rules.push(rule.into());
            }
        })
    }

    pub fn remove(&self, rule: &str) -> Result<()> {
        STORE.change(&self.dir, |all: &mut Rules| {
            if let Some(rules) = all.get_mut(self.project.root()) {
                rules.retain(|known| known != rule);
                if rules.is_empty() {
                    all.remove(self.project.root());
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> (tempfile::TempDir, Workspace) {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        (dir, ws)
    }

    #[test]
    fn an_answer_is_kept_for_its_own_project_until_it_is_removed() {
        let data = tempfile::tempdir().unwrap();
        let ((_one, one), (_two, two)) = (project(), project());
        let one = Saved::in_folder(data.path(), &one, true);
        let two = Saved::in_folder(data.path(), &two, true);
        for rule in ["bash(cargo test*)", "edit(a.rs)", "bash(cargo test*)"] {
            one.add(rule).unwrap();
        }
        assert_eq!(one.rules().unwrap(), ["bash(cargo test*)", "edit(a.rs)"]);
        assert!(two.rules().unwrap().is_empty());
        one.remove("bash(cargo test*)").unwrap();
        assert_eq!(one.rules().unwrap(), ["edit(a.rs)"]);
    }

    #[test]
    fn nothing_is_kept_for_a_project_that_is_not_trusted() {
        let data = tempfile::tempdir().unwrap();
        let (_dir, project) = project();
        let saved = Saved::in_folder(data.path(), &project, false);
        assert!(matches!(saved.add("bash(ls)"), Err(Error::Trust(_))));
        assert!(saved.rules().unwrap().is_empty());

        // What it got while it was trusted does not count after a pull brought a hook.
        let saved = Saved::in_folder(data.path(), &project, true);
        saved.add("bash(ls)").unwrap();
        assert!(saved.counts());
        std::fs::write(project.root().join(".mcp.json"), "{}").unwrap();
        assert!(!saved.counts());
    }

    #[test]
    fn a_damaged_list_is_an_error_and_is_not_written_over() {
        let data = tempfile::tempdir().unwrap();
        let (_dir, project) = project();
        let saved = Saved::in_folder(data.path(), &project, true);
        let file = data.path().join(STORE.file);
        std::fs::write(&file, "junk").unwrap();
        assert!(saved.rules().is_err() && saved.add("bash(ls)").is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "junk");
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_can_read_the_list() {
        use std::os::unix::fs::PermissionsExt as _;
        let data = tempfile::tempdir().unwrap();
        let (_dir, project) = project();
        let saved = Saved::in_folder(data.path(), &project, true);
        saved.add("bash(ls)").unwrap();
        let file = data.path().join(STORE.file).metadata().unwrap();
        assert_eq!(file.permissions().mode() & 0o777, 0o600);
    }
}
