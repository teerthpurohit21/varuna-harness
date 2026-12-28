//! Thin wrappers over the `git` binary. Failures keep git's own message.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::permissions::{is_secret, trust};
use crate::process::{self, End};
use crate::workspace::{STATE_DIR, real_path, slashed};
use crate::{Error, Result};

const MAX_OUTPUT: usize = 16 << 20;
const TIMEOUT: Duration = Duration::from_secs(300);
/// The harness's own commits and checkouts must not execute a hook an agent may have edited, or wait on a signing prompt.
pub(crate) const UNATTENDED: [&str; 4] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "commit.gpgsign=false",
];

/// Commands that talk to a server, where a token may be the only sign-in.
const REMOTE: [&str; 2] = ["push", "fetch"];

/// For every call. A repository's own config can name programs, and even `git status` runs some.
/// Clean and smudge filters are left to `foreign_filters`, because LFS files are wrong without them.
const ALWAYS: [&str; 14] = [
    "-c",
    "core.quotePath=false",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.pager=cat",
    // `color.ui` alone loses to a user's `color.diff=always`.
    "-c",
    "color.ui=false",
    "-c",
    "color.diff=false",
    "-c",
    "color.status=false",
    "-c",
    "color.branch=false",
];

/// `args` with what else keeps the repository from running its programs.
fn hardened<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let mut all = ALWAYS.to_vec();
    let mut at = 0;
    while args.get(at).is_some_and(|arg| arg.starts_with('-')) {
        at += if args[at] == "-c" { 2 } else { 1 };
    }
    let (options, rest) = args.split_at(at.min(args.len()));
    let command = rest.first().copied().unwrap_or_default();
    // A commit the user asked for runs their hooks; the harness's own ones pass `UNATTENDED`.
    if command != "commit" {
        all.extend(["-c", "core.hooksPath=/dev/null"]);
    }
    all.extend_from_slice(options);
    all.extend(rest.first());
    if ["diff", "show", "log"].contains(&command) {
        all.extend(["--no-ext-diff", "--no-textconv"]);
    }
    all.extend(rest.iter().skip(1));
    all
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub enum MergeOutcome {
    /// New commit id.
    Merged(String),
    AlreadyUpToDate,
    /// The merge was aborted and the tree is as it was; the branch is kept.
    Conflict(Vec<PathBuf>),
}

/// Where a swarm keeps the copies its agents work in: `<workspace>/.varuna/worktrees/<swarm>/<task>`.
pub(crate) const COPIES: &str = "worktrees";

/// The agent's copy that `dir` is in, if it is in one.
pub(crate) fn copy_of(dir: &Path) -> Option<&Path> {
    let copies = Path::new(STATE_DIR).join(COPIES);
    dir.ancestors().find(|at| {
        let above = at.ancestors().nth(2);
        above.is_some_and(|above| above.ends_with(&copies))
    })
}

/// The git folder that belongs to an agent's copy. The copy lies inside the user's own checkout, so when an
/// agent or a check has removed its `.git`, or put another one there, git would work on the user's files.
pub(crate) fn own_git_dir(copy: &Path) -> Result<PathBuf> {
    let named = |file: PathBuf, before: &str| {
        let text = std::fs::read_to_string(file).ok()?;
        Some(PathBuf::from(text.strip_prefix(before)?.trim_end()))
    };
    let own = named(copy.join(".git"), "gitdir: ")
        .map(|dir| copy.join(dir))
        .filter(|dir| {
            // Git notes in there which copy it made the folder for.
            let back = named(dir.join("gitdir"), "").map(|file| dir.join(file));
            let back = back.and_then(|file| real_path(file.parent()?).ok());
            back.is_some() && back == real_path(copy).ok()
        });
    own.ok_or_else(|| {
        Error::Other(format!(
            "an agent or a check removed or replaced .git in {}. Git would work on another repository there, so it was not run",
            copy.display()
        ))
    })
}

struct Output {
    ok: bool,
    stdout: String,
    stderr: String,
}

/// Whether the user has trusted the project that `dir` belongs to. An agent's copy belongs to the project around it.
fn is_trusted(dir: &Path) -> bool {
    let project = copy_of(dir).and_then(|copy| copy.ancestors().nth(4));
    let mut above = project.unwrap_or(dir).ancestors();
    above
        .find(|at| at.join(".git").exists())
        .is_some_and(trust::is_trusted_checkout)
}

/// The filters that the repository's own config names, each with what the user's config says instead. They are
/// programs that git runs when it only reads a file.
async fn foreign_filters(dir: &Path) -> Result<Vec<(String, String)>> {
    let args = ["config", "--show-scope", "-z", "--get-regexp", "^filter\\."];
    let out = finish(command(dir, &args)?, dir, &args, None).await?;
    // Nothing found is a failure without a word.
    if !out.ok && !out.stderr.trim().is_empty() {
        return Err(Error::Other(format!(
            "could not read git's settings: {}. This folder is not trusted, and its git filters cannot be left out without them",
            out.stderr.trim()
        )));
    }
    let fields: Vec<&str> = out.stdout.split('\0').collect();
    let mut filters: BTreeMap<&str, (bool, &str)> = BTreeMap::new();
    for [scope, setting] in fields.as_chunks::<2>().0 {
        let (key, value) = setting.split_once('\n').unwrap_or((setting, "true"));
        let (foreign, users) = filters.entry(key).or_default();
        if ["local", "worktree"].contains(scope) {
            *foreign = true;
        } else {
            *users = value;
        }
    }
    let foreign = filters.into_iter().filter(|(_, (foreign, _))| *foreign);
    Ok(foreign
        .map(|(key, (_, users))| (key.to_owned(), users.to_owned()))
        .collect())
}

async fn exec(
    dir: &Path,
    args: &[&str],
    envs: &[(&str, &OsStr)],
    input: Option<Vec<u8>>,
) -> Result<Output> {
    exec_as(is_trusted(dir), dir, args, envs, input).await
}

async fn exec_as(
    trusted: bool,
    dir: &Path,
    args: &[&str],
    envs: &[(&str, &OsStr)],
    input: Option<Vec<u8>>,
) -> Result<Output> {
    let mut command = command(dir, args)?;
    let filters = if trusted {
        Vec::new()
    } else {
        foreign_filters(dir).await?
    };
    // Not with `-c`: a filter's name may hold an equals sign.
    for (at, (key, value)) in filters.iter().enumerate() {
        command
            .env(format!("GIT_CONFIG_KEY_{at}"), key)
            .env(format!("GIT_CONFIG_VALUE_{at}"), value)
            .env("GIT_CONFIG_COUNT", (at + 1).to_string());
    }
    command.envs(envs.iter().copied());
    finish(command, dir, args, input).await
}

fn command(dir: &Path, args: &[&str]) -> Result<Command> {
    let mut command = Command::new("git");
    command.args(hardened(args)).current_dir(dir);
    if args.first().is_some_and(|name| REMOTE.contains(name)) {
        process::pass(&mut command, super::GITHUB_TOKENS);
    }
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", "true");
    if let Some(copy) = copy_of(dir) {
        command
            .env("GIT_DIR", own_git_dir(copy)?)
            .env("GIT_WORK_TREE", copy);
    }
    Ok(command)
}

async fn finish(
    command: Command,
    dir: &Path,
    args: &[&str],
    input: Option<Vec<u8>>,
) -> Result<Output> {
    let done = process::capture(
        command,
        input,
        TIMEOUT,
        MAX_OUTPUT,
        &CancellationToken::new(),
    )
    .await
    .map_err(|e| {
        Error::Other(format!(
            "could not run git in {}: {e}. Is git installed?",
            dir.display()
        ))
    })?;
    if done.end != End::Exited {
        return Err(Error::Other(format!("git {} timed out", args.join(" "))));
    }
    if done.cut {
        return Err(Error::Other(format!(
            "git {} output is too large; narrow the request",
            args.join(" ")
        )));
    }
    Ok(Output {
        ok: done.status.success(),
        stdout: String::from_utf8_lossy(&done.stdout).into_owned(),
        stderr: done.stderr,
    })
}

async fn checked(
    dir: &Path,
    args: &[&str],
    envs: &[(&str, &OsStr)],
    input: Option<Vec<u8>>,
) -> Result<String> {
    let out = exec(dir, args, envs, input).await?;
    if out.ok {
        return Ok(out.stdout);
    }
    let message = [out.stderr.trim(), out.stdout.trim()]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or("no message");
    Err(Error::Other(format!("git {}: {message}", args.join(" "))))
}

/// `UNATTENDED`, plus a stand-in identity so commits work on a machine where git has none.
pub(crate) async fn unattended<'a>(dir: &Path, args: &[&'a str]) -> Vec<&'a str> {
    let mut all = UNATTENDED.to_vec();
    if run(dir, &["config", "user.email"]).await.is_err() {
        all.extend([
            "-c",
            "user.name=Varuna",
            "-c",
            "user.email=varuna@localhost",
        ]);
    }
    all.extend_from_slice(args);
    all
}

/// A name or revision must never be readable as an option.
fn operand(value: &str) -> Result<&str> {
    if value.is_empty() || value.starts_with('-') {
        return Err(Error::Other(format!(
            "'{value}' is not a usable git name; it must not start with '-'"
        )));
    }
    Ok(value)
}

fn path_operand(path: &Path) -> Result<&str> {
    let text = path
        .to_str()
        .ok_or_else(|| Error::Other(format!("{} is not UTF-8", path.display())))?;
    operand(text)
}

pub async fn is_repo(dir: &Path) -> bool {
    run(dir, &["rev-parse", "--is-inside-work-tree"])
        .await
        .is_ok_and(|out| out == "true")
}

/// Run git and return trimmed stdout.
pub async fn run(dir: &Path, args: &[&str]) -> Result<String> {
    Ok(checked(dir, args, &[], None).await?.trim().to_owned())
}

pub async fn current_branch(dir: &Path) -> Result<String> {
    run(dir, &["symbolic-ref", "--short", "HEAD"])
        .await
        .map_err(|_| {
            Error::Other(format!(
                "{} has no branch checked out (detached HEAD)",
                dir.display()
            ))
        })
}

/// Changed files larger than this are left out of a diff and a snapshot.
const MAX_CHANGED_FILE: u64 = 2 << 20;

/// A changed file that agents and reviewers do not get, and why.
pub type LeftOut = (PathBuf, &'static str);

fn left_out(top: &Path, changed: Vec<PathBuf>) -> Vec<LeftOut> {
    let reason = |file: &Path| {
        let meta = top.join(file).symlink_metadata();
        if is_secret(file) {
            Some("it may hold credentials")
        } else if meta.is_ok_and(|m| m.is_file() && m.len() > MAX_CHANGED_FILE) {
            Some("it is larger than 2 MB")
        } else {
            None
        }
    };
    let named = changed.into_iter().filter_map(|file| {
        let why = reason(&file)?;
        Some((file, why))
    });
    named.collect()
}

/// Put the files as they are now into the index that `env` names. Those left out stay as they are there.
async fn add_all(dir: &Path, env: &[(&str, &OsStr)], left_out: &[LeftOut]) -> Result<()> {
    let left_out: Vec<String> = left_out
        .iter()
        .map(|(file, _)| format!(":(exclude,top,literal){}", slashed(file)))
        .collect();
    let mut add = vec!["add", "-A", "--", ":/"];
    add.extend(left_out.iter().map(String::as_str));
    checked(dir, &add, env, None).await.map(drop)
}

/// Working tree plus index against HEAD, including untracked files. Files left out are only named.
pub async fn diff(dir: &Path) -> Result<String> {
    // A throwaway index lets untracked files appear without touching the real one.
    let temp = tempfile::tempdir()?;
    let index = temp.path().join("index");
    let env = [("GIT_INDEX_FILE", index.as_os_str())];
    let born = run(dir, &["rev-parse", "--verify", "-q", "HEAD"])
        .await
        .is_ok();
    if born {
        checked(dir, &["read-tree", "HEAD"], &env, None).await?;
    }
    let top = PathBuf::from(run(dir, &["rev-parse", "--show-toplevel"]).await?);
    let left_out = left_out(&top, changed_files(dir).await?);
    add_all(dir, &env, &left_out).await?;
    let mut text = checked(dir, &["diff", "--cached"], &env, None).await?;
    for (file, why) in &left_out {
        let file = slashed(file);
        text.push_str(&format!("diff --git a/{file} b/{file}\nNot shown: {why}\n"));
    }
    Ok(text)
}

/// A commit of the files as they are now, on no branch. The user's index is not touched.
/// Changed credentials and very large files stay as they were at the last commit; they are returned.
pub async fn snapshot(dir: &Path) -> Result<(String, Vec<LeftOut>)> {
    let head = run(dir, &["rev-parse", "HEAD"]).await?;
    let changed = changed_files(dir).await?;
    if changed.is_empty() {
        return Ok((head, Vec::new()));
    }
    let top = PathBuf::from(run(dir, &["rev-parse", "--show-toplevel"]).await?);
    let temp = tempfile::tempdir()?;
    let index = temp.path().join("index");
    // A copy of the real index, so that unchanged files are not read again.
    let real = dir.join(run(dir, &["rev-parse", "--git-path", "index"]).await?);
    let env = [("GIT_INDEX_FILE", index.as_os_str())];
    if std::fs::copy(real, &index).is_err() {
        checked(dir, &["read-tree", "HEAD"], &env, None).await?;
    }
    let left_out = left_out(&top, changed);
    add_all(dir, &env, &left_out).await?;
    let tree = checked(dir, &["write-tree"], &env, None).await?;
    let commit = [
        "commit-tree",
        tree.trim(),
        "-p",
        &head,
        "-m",
        "your files as they were when the agents started",
    ];
    let commit = run(dir, &unattended(dir, &commit).await).await?;
    Ok((commit, left_out))
}

/// Bring what changed between two commits into the files at `dir`: all of it, or nothing when it
/// does not fit what is there now. Returns the files, relative to the top of the checkout.
pub async fn land(dir: &Path, from: &str, to: &str) -> Result<Vec<PathBuf>> {
    let top = PathBuf::from(run(dir, &["rev-parse", "--show-toplevel"]).await?);
    let files = differing(&top, &[operand(from)?, operand(to)?]).await?;
    if files.is_empty() {
        return Ok(files);
    }
    let temp = tempfile::tempdir()?;
    // Through a file: the text of a change need not be UTF-8.
    let patch = temp.path().join("patch");
    let output = format!("--output={}", path_operand(&patch)?);
    let diff = [
        "diff",
        "--binary",
        "--full-index",
        "--no-renames",
        // The user's own settings may change these, and then the patch would not apply.
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "--submodule=short",
        &output,
        from,
        to,
    ];
    run(&top, &diff).await?;
    let apply = ["apply", "--whitespace=nowarn", path_operand(&patch)?];
    run(&top, &apply).await?;
    Ok(files)
}

/// The files `git diff` names for `what`, a renamed one under both names.
pub(crate) async fn differing(dir: &Path, what: &[&str]) -> Result<Vec<PathBuf>> {
    let args = [&["diff", "--name-only", "--no-renames", "-z"][..], what].concat();
    let names = checked(dir, &args, &[], None).await?;
    let names = names.split('\0').filter(|name| !name.is_empty());
    Ok(names.map(PathBuf::from).collect())
}

pub async fn changed_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let out = checked(
        dir,
        // Without its lock, so it is never in the way of the user's own git.
        &[
            "--no-optional-locks",
            "status",
            "--porcelain",
            "-z",
            "--untracked-files=all",
        ],
        &[],
        None,
    )
    .await?;
    let mut files = Vec::new();
    let mut entries = out.trim_end_matches('\n').split('\0');
    while let Some(entry) = entries.next() {
        let Some((code, path)) = entry.split_at_checked(3) else {
            continue;
        };
        files.push(PathBuf::from(path));
        // A rename or copy is followed by its old path.
        if code.contains(['R', 'C']) {
            files.extend(entries.next().map(PathBuf::from));
        }
    }
    files.sort();
    files.dedup();
    Ok(files)
}

/// Commit exactly these paths; anything else staged stays staged. Returns the commit id.
pub async fn commit_paths(dir: &Path, paths: &[PathBuf], message: &str) -> Result<String> {
    if paths.is_empty() {
        return Err(Error::Other(
            "nothing to commit: name at least one path".into(),
        ));
    }
    let paths = paths
        .iter()
        .map(|p| path_operand(p))
        .collect::<Result<Vec<_>>>()?;
    let unmerged = [
        &["--literal-pathspecs", "ls-files", "-u", "-z", "--"][..],
        &paths,
    ];
    let unmerged = checked(dir, &unmerged.concat(), &[], None).await?;
    let unmerged = unmerged
        .split('\0')
        .filter_map(|entry| entry.split_once('\t'));
    let mut unmerged: Vec<&str> = unmerged.map(|(_, name)| name).collect();
    unmerged.dedup();
    if !unmerged.is_empty() {
        // `add` would tell git that they are solved.
        return Err(Error::Other(format!(
            "still in conflict from a merge: {}. Solve that and finish the merge with git, or go back with `git merge --abort`",
            unmerged.join(", ")
        )));
    }
    let present: Vec<&str> = paths
        .iter()
        .copied()
        .filter(|p| dir.join(p).symlink_metadata().is_ok())
        .collect();
    if !present.is_empty() {
        run(
            dir,
            &[&["--literal-pathspecs", "add", "-A", "--"][..], &present].concat(),
        )
        .await?;
    }
    let message = format!("--message={message}");
    run(
        dir,
        &[
            &["--literal-pathspecs", "commit", &message, "--"][..],
            &paths,
        ]
        .concat(),
    )
    .await?;
    run(dir, &["rev-parse", "HEAD"]).await
}

/// Commit only the given `(old, new)` text replacements to one file, anchored on content.
/// Other edits, in that file or elsewhere, stay uncommitted. `path` is relative to the repo root.
pub async fn commit_hunks(
    dir: &Path,
    path: &Path,
    hunks: &[(&str, &str)],
    message: &str,
) -> Result<String> {
    let name = path_operand(path)?;
    let root = PathBuf::from(run(dir, &["rev-parse", "--show-toplevel"]).await?);
    let entry = run(&root, &["ls-tree", "HEAD", "--", name]).await?;
    let mut fields = entry.split_whitespace();
    let (Some(mode), Some(_), Some(old_blob)) = (fields.next(), fields.next(), fields.next())
    else {
        return Err(Error::Other(format!(
            "{name} is not committed yet; use commit_paths"
        )));
    };
    let staged = run(&root, &["ls-files", "-s", "--", name]).await?;
    if staged.split_whitespace().nth(1) != Some(old_blob) {
        return Err(Error::Other(format!(
            "{name} already has staged changes; commit or unstage them first"
        )));
    }
    let mut content = checked(&root, &["cat-file", "blob", old_blob], &[], None).await?;
    // Output is read by lines, which adds one newline.
    content.pop();
    for (old, new) in hunks {
        if old.is_empty() || content.matches(old).count() != 1 {
            return Err(Error::Other(format!(
                "each hunk's old text must occur exactly once in {name}: {old:?}"
            )));
        }
        content = content.replacen(old, new, 1);
    }
    let blob = checked(
        &root,
        &["hash-object", "-w", "--stdin"],
        &[],
        Some(content.into_bytes()),
    )
    .await?;
    let info = format!("{mode},{},{name}", blob.trim());
    let temp = tempfile::tempdir()?;
    let index = temp.path().join("index");
    let env = [("GIT_INDEX_FILE", index.as_os_str())];
    checked(&root, &["read-tree", "HEAD"], &env, None).await?;
    checked(&root, &["update-index", "--cacheinfo", &info], &env, None).await?;
    checked(
        &root,
        &["commit", &format!("--message={message}")],
        &env,
        None,
    )
    .await?;
    run(&root, &["update-index", "--cacheinfo", &info]).await?;
    run(&root, &["rev-parse", "HEAD"]).await
}

/// Create `branch` at HEAD and switch to it.
pub async fn create_branch(dir: &Path, branch: &str) -> Result<()> {
    run(dir, &["switch", "-c", operand(branch)?])
        .await
        .map(drop)
}

pub async fn worktree_add(repo: &Path, path: &Path, branch: &str, base: &str) -> Result<()> {
    let args = [
        "worktree",
        "add",
        "-b",
        operand(branch)?,
        "--",
        path_operand(path)?,
        operand(base)?,
    ];
    run(repo, &[&UNATTENDED[..], &args].concat())
        .await
        .map(drop)
}

/// Refuses when the worktree has uncommitted changes, unless `force`.
pub async fn worktree_remove(repo: &Path, path: &Path, force: bool) -> Result<()> {
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.extend(["--", path_operand(path)?]);
    run(repo, &args).await.map(drop)
}

/// Run a merge or rebase; on failure report the conflicted files and abort.
async fn combine(dir: &Path, args: &[&str], abort: &str) -> Result<MergeOutcome> {
    let before = run(dir, &["rev-parse", "HEAD"]).await?;
    match run(dir, &unattended(dir, args).await).await {
        Ok(_) => {
            let after = run(dir, &["rev-parse", "HEAD"]).await?;
            Ok(if after == before {
                MergeOutcome::AlreadyUpToDate
            } else {
                MergeOutcome::Merged(after)
            })
        }
        Err(error) => {
            let files = differing(dir, &["--diff-filter=U"]).await?;
            // Fails harmlessly when the operation never started.
            let _ = run(dir, &[abort, "--abort"]).await;
            if files.is_empty() {
                Err(error)
            } else {
                Ok(MergeOutcome::Conflict(files))
            }
        }
    }
}

/// Merge `branch` into the branch checked out at `dir`.
pub async fn merge(dir: &Path, branch: &str, message: &str) -> Result<MergeOutcome> {
    let message = format!("--message={message}");
    combine(
        dir,
        &["merge", "--no-ff", &message, operand(branch)?],
        "merge",
    )
    .await
}

/// Replay the current branch onto `onto`. A conflict leaves the branch exactly as it was.
pub async fn rebase(dir: &Path, onto: &str) -> Result<MergeOutcome> {
    combine(dir, &["rebase", operand(onto)?], "rebase").await
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) async fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.email", "t@example.com"],
            &["config", "user.name", "T"],
            &["config", "commit.gpgsign", "false"],
            &["config", "core.hooksPath", "/dev/null"],
        ] {
            run(dir.path(), args).await.unwrap();
        }
        commit(
            dir.path(),
            "base.txt",
            "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n",
        )
        .await;
        dir
    }

    pub(crate) async fn commit(dir: &Path, name: &str, content: &str) -> String {
        std::fs::write(dir.join(name), content).unwrap();
        commit_paths(dir, &[name.into()], name).await.unwrap()
    }

    fn write(dir: &Path, name: &str, content: &str) {
        std::fs::write(dir.join(name), content).unwrap();
    }

    #[tokio::test]
    async fn commits_only_the_named_paths() {
        let dir = repo().await;
        let dir = dir.path();
        write(dir, "other.txt", "staged");
        run(dir, &["add", "other.txt"]).await.unwrap();
        write(dir, "new file.txt", "x");
        std::fs::remove_file(dir.join("base.txt")).unwrap();
        commit_paths(
            dir,
            &["new file.txt".into(), "base.txt".into()],
            "-m tricky",
        )
        .await
        .unwrap();
        let shown = run(dir, &["show", "--name-status", "--format=%s", "HEAD"])
            .await
            .unwrap();
        assert!(
            shown.contains("-m tricky")
                && shown.contains("A\tnew file.txt")
                && shown.contains("D\tbase.txt")
        );
        assert!(!shown.contains("other.txt"));
        assert_eq!(
            run(dir, &["diff", "--cached", "--name-only"])
                .await
                .unwrap(),
            "other.txt"
        );
    }

    #[tokio::test]
    async fn status_and_diff_include_untracked_without_touching_the_index() {
        let dir = repo().await;
        let dir = dir.path();
        write(dir, "untracked.txt", "hello\n");
        run(dir, &["mv", "base.txt", "moved.txt"]).await.unwrap();
        assert_eq!(current_branch(dir).await.unwrap(), "main");
        let files = changed_files(dir).await.unwrap();
        assert_eq!(
            files,
            ["base.txt", "moved.txt", "untracked.txt"].map(PathBuf::from)
        );
        assert!(diff(dir).await.unwrap().contains("+hello"));
        assert_eq!(run(dir, &["ls-files"]).await.unwrap(), "moved.txt");
    }

    #[tokio::test]
    async fn commits_one_hunk_and_leaves_the_rest() {
        let dir = repo().await;
        let dir = dir.path();
        create_branch(dir, "feature/x").await.unwrap();
        write(
            dir,
            "base.txt",
            "ONE\ntwo\nthree\nfour\nfive\nsix\nseven\nEIGHT\n",
        );
        commit_hunks(dir, Path::new("base.txt"), &[("one\n", "ONE\n")], "hunk")
            .await
            .unwrap();
        let committed = run(dir, &["show", "HEAD:base.txt"]).await.unwrap();
        assert_eq!(committed, "ONE\ntwo\nthree\nfour\nfive\nsix\nseven\neight");
        assert!(diff(dir).await.unwrap().contains("+EIGHT"));
        assert_eq!(run(dir, &["diff", "--cached"]).await.unwrap(), "");
        assert!(
            commit_hunks(dir, Path::new("base.txt"), &[("nope", "x")], "m")
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn conflicts_abort_and_list_the_files() {
        let dir = repo().await;
        let dir = dir.path();
        create_branch(dir, "side").await.unwrap();
        commit(dir, "base.txt", "side\n").await;
        run(dir, &["switch", "-q", "main"]).await.unwrap();
        let main = commit(dir, "base.txt", "main\n").await;
        let expected = MergeOutcome::Conflict(vec!["base.txt".into()]);
        assert_eq!(merge(dir, "side", "m").await.unwrap(), expected);
        assert_eq!(rebase(dir, "side").await.unwrap(), expected);
        assert_eq!(run(dir, &["rev-parse", "HEAD"]).await.unwrap(), main);
        assert_eq!(current_branch(dir).await.unwrap(), "main");
        assert!(changed_files(dir).await.unwrap().is_empty());
        assert_eq!(
            merge(dir, "main", "m").await.unwrap(),
            MergeOutcome::AlreadyUpToDate
        );
        assert!(merge(dir, "missing", "m").await.is_err());
    }

    #[tokio::test]
    async fn refuses_option_like_names_and_dirty_worktree_removal() {
        let dir = repo().await;
        let dir = dir.path();
        assert!(merge(dir, "--strategy=ours", "m").await.is_err());
        assert!(commit_paths(dir, &["-a".into()], "m").await.is_err());
        assert!(create_branch(dir, "-f").await.is_err());
        let tree = dir.join("wt");
        assert!(worktree_add(dir, &tree, "b", "--detach").await.is_err());
        worktree_add(dir, &tree, "b", "HEAD").await.unwrap();
        write(&tree, "dirty", "x");
        assert!(worktree_remove(dir, &tree, false).await.is_err());
        worktree_remove(dir, &tree, true).await.unwrap();
        assert!(!tree.exists());
        assert!(!is_repo(Path::new("/")).await);
    }

    #[tokio::test]
    async fn programs_named_in_the_repository_do_not_run() {
        let dir = repo().await;
        let dir = dir.path();
        let hooks = tempfile::tempdir().unwrap();
        let ran = hooks.path().join("ran");
        // Notes its own name, then behaves like a filter.
        let script = format!(
            "#!/bin/sh\necho \"$0\" >> '{}'\ncat \"$1\" 2>/dev/null\nexit 0\n",
            slashed(&ran)
        );
        for name in [
            "pre-commit",
            "post-checkout",
            "post-index-change",
            "reference-transaction",
            "monitor",
            "external",
            "textconv",
        ] {
            let path = hooks.path().join(name);
            std::fs::write(&path, &script).unwrap();
            #[cfg(unix)]
            {
                let runnable = std::os::unix::fs::PermissionsExt::from_mode(0o755);
                std::fs::set_permissions(&path, runnable).unwrap();
            }
        }
        let program = |name: &str| slashed(&hooks.path().join(name));
        commit(dir, ".gitattributes", "*.txt diff=evil\n").await;
        for (key, value) in [
            ("core.hooksPath", slashed(hooks.path())),
            ("core.fsmonitor", program("monitor")),
            ("diff.external", program("external")),
            ("diff.evil.textconv", program("textconv")),
        ] {
            // By file, so that setting them up runs nothing.
            let file = dir.join(".git/config");
            run(
                dir,
                &["config", "--file", &file.display().to_string(), key, &value],
            )
            .await
            .unwrap();
        }
        let _ = std::fs::remove_file(&ran);
        write(dir, "base.txt", "changed\n");

        assert!(diff(dir).await.unwrap().contains("+changed"));
        assert_eq!(
            changed_files(dir).await.unwrap(),
            [PathBuf::from("base.txt")]
        );
        for args in [
            &["diff", "HEAD", "--"][..],
            &["log", "-p", "-1"],
            &["show", "HEAD"],
            &["add", "-A"],
        ] {
            run(dir, args).await.unwrap();
        }
        create_branch(dir, "other").await.unwrap();
        let log = std::fs::read_to_string(&ran).unwrap_or_default();
        assert_eq!(log, "", "these ran");

        // A commit the user asked for still runs their hooks.
        commit_paths(dir, &["base.txt".into()], "m").await.unwrap();
        let log = std::fs::read_to_string(&ran).unwrap();
        assert!(
            log.contains("pre-commit") && !log.contains("monitor"),
            "{log}"
        );
        std::fs::remove_file(&ran).unwrap();
        write(dir, "base.txt", "again\n");
        run(dir, &["add", "-A"]).await.unwrap();
        let quiet = unattended(dir, &["commit", "-m", "x"]).await;
        run(dir, &quiet).await.unwrap();
        assert!(!ran.exists(), "the harness's own commit runs none");
    }

    #[tokio::test]
    async fn a_users_colour_and_pager_settings_do_not_reach_our_readers() {
        let dir = repo().await;
        let dir = dir.path();
        for (key, value) in [
            ("color.ui", "always"),
            ("color.diff", "always"),
            ("color.status", "always"),
            ("core.pager", "false"),
        ] {
            run(dir, &["config", key, value]).await.unwrap();
        }
        write(dir, "base.txt", "changed\n");
        for args in [
            &["diff"][..],
            &["log", "-p"],
            &["show"],
            &["status", "--short"],
            &["branch"],
        ] {
            let out = run(dir, args).await.unwrap();
            assert!(!out.contains('\x1b'), "{args:?}: {out}");
        }
        assert!(!diff(dir).await.unwrap().contains('\x1b'));
    }

    #[tokio::test]
    async fn a_commit_during_a_merge_does_not_mark_the_conflict_as_solved() {
        let dir = repo().await;
        let dir = dir.path();
        run(dir, &["switch", "-q", "-c", "side"]).await.unwrap();
        commit(dir, "base.txt", "side\n").await;
        run(dir, &["switch", "-q", "main"]).await.unwrap();
        commit(dir, "base.txt", "main\n").await;
        assert!(run(dir, &["merge", "side"]).await.is_err());
        for path in ["base.txt", "."] {
            let refused = commit_paths(dir, &[path.into()], "m").await.unwrap_err();
            assert!(refused.to_string().contains("base.txt"), "{refused}");
            let open = run(dir, &["ls-files", "-u"]).await.unwrap();
            assert_eq!(open.lines().count(), 3, "still a conflict: {open}");
        }
    }

    #[tokio::test]
    async fn a_diff_names_large_files_and_credentials_instead_of_showing_them() {
        let dir = repo().await;
        let dir = dir.path();
        write(dir, "small.txt", "hello\n");
        write(dir, "big.csv", &"a,b,c,d\n".repeat(2_200_000));
        write(dir, "server.pem", "SECRET\n");
        let text = diff(dir).await.unwrap();
        assert!(text.contains("+hello") && text.len() < 2_000);
        assert!(text.contains("diff --git a/big.csv b/big.csv\nNot shown: "));
        assert!(text.contains("diff --git a/server.pem b/server.pem\nNot shown: "));
        assert!(!text.contains("SECRET"));
    }

    #[tokio::test]
    async fn a_change_with_too_many_names_is_an_error_and_not_an_empty_change() {
        let dir = repo().await;
        let dir = dir.path();
        let from = run(dir, &["rev-parse", "HEAD"]).await.unwrap();
        let blob = run(dir, &["rev-parse", "HEAD:base.txt"]).await.unwrap();
        // Only in the index: paths this long would not fit on a disk.
        let deep = vec!["d".repeat(250); 15].join("/");
        let names: String = (0..4_600)
            .map(|i| format!("100644 {blob}\t{deep}/{i}\n"))
            .collect();
        let temp = tempfile::tempdir().unwrap();
        let index = temp.path().join("index");
        let env = [("GIT_INDEX_FILE", index.as_os_str())];
        let add = ["update-index", "--index-info"];
        checked(dir, &add, &env, Some(names.into_bytes()))
            .await
            .unwrap();
        let tree = checked(dir, &["write-tree"], &env, None).await.unwrap();
        let lost = land(dir, &from, tree.trim()).await.unwrap_err();
        assert!(lost.to_string().contains("too large"), "{lost}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn filters_that_an_untrusted_repository_names_do_not_run() {
        let dir = repo().await;
        let dir = dir.path();
        let outside = tempfile::tempdir().unwrap();
        let ran = outside.path().join("ran");
        commit(dir, ".gitattributes", "*.txt filter=a=b\n").await;
        let script = format!("touch '{}'; cat", ran.display());
        // One of them through an included file, one under a name with an equals sign.
        write(
            dir,
            "more",
            &format!("[filter \"a=b\"]\nclean = \"{script}\"\n"),
        );
        for (key, value) in [
            ("include.path", "../more"),
            ("filter.a=b.smudge", &script),
            ("filter.a=b.required", "true"),
        ] {
            run(dir, &["config", key, value]).await.unwrap();
        }
        write(dir, "base.txt", "changed\n");
        assert!(diff(dir).await.unwrap().contains("+changed"));
        let mut changed = changed_files(dir).await.unwrap();
        changed.retain(|file| file != Path::new("more"));
        assert_eq!(changed, [PathBuf::from("base.txt")]);
        run(dir, &["checkout", "-q", "--", "base.txt"])
            .await
            .unwrap();
        assert!(!ran.exists());

        // In a trusted one they do, or files kept with git-lfs would be wrong.
        write(dir, "base.txt", "changed\n");
        let out = exec_as(true, dir, &["diff"], &[], None).await.unwrap();
        assert!(out.ok && ran.exists());
    }
}
