//! The one list of files that hold credentials.

use std::path::{Component, Path};
use std::sync::LazyLock;

use ignore::gitignore::{Gitignore, GitignoreBuilder};

/// As git's ignore files write them, because the snapshots hand it to git: a later line wins.
/// `.env*` as a shell pattern counts too, and example files are no secrets.
pub(super) const SECRETS: &str = "\
.env
.env[-_.*?]*
.envrc
!.env*example
!.env*sample
!.env*template
!.env*dist
*.pem
*.key
*.p12
*.pfx
*.jks
*.keystore
id_rsa
id_dsa
id_ecdsa
id_ed25519
.netrc
_netrc
.npmrc
.pypirc
.pgpass
.git-credentials
credentials.json
.credentials.json
client_secret.json
application_default_credentials.json
**/.aws/credentials
**/.cargo/credentials*
**/.codex/auth.json
**/.docker/config.json
**/.kube/config
**/gh/hosts.yml
keyrings
**/keyrings/**
.ssh
**/.ssh/**
!**/.ssh/**/*.pub
!**/.ssh/**/known_hosts
!**/.ssh/**/config
/proc/**/environ
";

/// Those for a program whose rules know no exceptions and no choice of letters: without `.env.local` and
/// the like. All are meant at any depth.
pub(crate) fn secret_patterns() -> impl Iterator<Item = &'static str> {
    let lines = SECRETS
        .lines()
        .filter(|l| !l.starts_with(['!', '/']) && !l.contains('['));
    lines.map(|line| line.trim_start_matches("**/"))
}

pub(crate) fn is_secret(path: &Path) -> bool {
    static LIST: LazyLock<Option<Gitignore>> = LazyLock::new(|| {
        let mut list = GitignoreBuilder::new("");
        list.case_insensitive(true).ok()?;
        for line in SECRETS.lines() {
            list.add_line(None, line).ok()?;
        }
        list.build().ok()
    });
    let names = path.components().filter_map(|part| match part {
        Component::Normal(name) => Some(name.to_string_lossy()),
        _ => None,
    });
    let path = names.collect::<Vec<_>>().join("/");
    // The list is a constant; if it ever failed to load, fail closed.
    !path.is_empty()
        && LIST
            .as_ref()
            .is_none_or(|list| list.matched(&path, false).is_ignore())
}
