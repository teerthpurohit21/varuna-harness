//! Thin wrappers over the `git` binary. Failures keep git's own message.

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::permissions::{is_secret, trust};
use crate::process::{self, End, Pipe};
use crate::workspace::{STATE_DIR, is_repository, real_path, slashed};
use crate::{Error, Result};

mod checkout;
pub(crate) use checkout::Checkout;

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
/// Clean and smudge filters are left to `foreign_programs`, because LFS files are wrong without them.
const ALWAYS: [&str; 18] = [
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
    // This would start the program for signatures, and the other one the merge drivers.
    "-c",
    "log.showSignature=false",
    "-c",
    "log.diffMerges=separate",
];

/// Newer versions of git also take hooks from the settings, whatever `core.hooksPath` says. This is each
/// event that a local command can cause.
const NO_HOOKS: [&str; 32] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "hook.post-index-change.enabled=false",
    "-c",
    "hook.reference-transaction.enabled=false",
    "-c",
    "hook.post-checkout.enabled=false",
    "-c",
    "hook.pre-commit.enabled=false",
    "-c",
    "hook.prepare-commit-msg.enabled=false",
    "-c",
    "hook.commit-msg.enabled=false",
    "-c",
    "hook.post-commit.enabled=false",
    "-c",
    "hook.pre-merge-commit.enabled=false",
    "-c",
    "hook.post-merge.enabled=false",
    "-c",
    "hook.pre-rebase.enabled=false",
    "-c",
    "hook.post-rewrite.enabled=false",
    "-c",
    "hook.applypatch-msg.enabled=false",
    "-c",
    "hook.pre-applypatch.enabled=false",
    "-c",
    "hook.post-applypatch.enabled=false",
    "-c",
    "hook.pre-auto-gc.enabled=false",
];

/// The global options before the command, and the command with the rest.
fn split<'a, 'b>(args: &'b [&'a str]) -> (&'b [&'a str], &'b [&'a str]) {
    let mut at = 0;
    while args.get(at).is_some_and(|arg| arg.starts_with('-')) {
        at += if args[at] == "-c" { 2 } else { 1 };
    }
    args.split_at(at.min(args.len()))
}

/// `args` with what else keeps the repository from running its programs.
fn hardened<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let mut all = ALWAYS.to_vec();
    let (options, rest) = split(args);
    let command = rest.first().copied().unwrap_or_default();
    // A commit the user asked for runs their hooks; the harness's own ones pass `UNATTENDED`.
    if command != "commit" || options.starts_with(&UNATTENDED) {
        all.extend(NO_HOOKS);
    }
    all.extend_from_slice(options);
    all.extend(rest.first());
    if ["diff", "show", "log"].contains(&command) {
        all.extend(["--no-ext-diff", "--no-textconv"]);
    }
    all.extend(rest.iter().skip(1));
    all
}

/// Where a swarm keeps the copies its agents work in: `<workspace>/.varuna/worktrees/<swarm>/<task>`.
pub(crate) const COPIES: &str = "worktrees";
/// Beside them: the repository that they come from, where the user has none.
pub(crate) const OWN: &str = "_own";

/// The agent's copy that `dir` is in, if it is in one.
pub(crate) fn copy_of(dir: &Path) -> Option<&Path> {
    let copies = Path::new(STATE_DIR).join(COPIES);
    dir.ancestors().find(|at| {
        let above = at.ancestors().nth(2);
        above.is_some_and(|above| above.ends_with(&copies)) && !at.ends_with(OWN)
    })
}

/// The git folder that belongs to an agent's copy. The copy lies inside the user's own checkout, so when an
/// agent or a check has removed its `.git`, or put another one there, git would work on the user's files.
pub(crate) fn own_git_dir(copy: &Path) -> Result<PathBuf> {
    crate::state::check(copy)?;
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
        .find(|at| is_repository(at))
        .is_some_and(trust::is_trusted_checkout)
}

/// Commands that have no business with the files, so that they stay out of submodules. In those other
/// settings count.
const STAY_OUT: [&str; 19] = [
    "branch",
    "cat-file",
    "commit-tree",
    "config",
    "for-each-ref",
    "hash-object",
    "init",
    "log",
    "ls-files",
    "ls-tree",
    "merge-base",
    "rev-list",
    "rev-parse",
    "show",
    "show-ref",
    "symbolic-ref",
    "tag",
    "update-ref",
    "write-tree",
];

/// What git does for a merge without a driver.
const PLAIN_MERGE: &str = "git merge-file --marker-size=%L %A %O %B";

/// The filters and merge drivers that the repository's own config names, each with what the user's config
/// says instead. They are programs that git runs when it only reads a file. And no tidying up, which
/// starts another one.
async fn foreign_programs(dir: &Path, args: &[&str]) -> Result<Vec<(String, String)>> {
    let command = split(args).1.first();
    let mut settings = filters_of(dir).await?;
    if command.is_some_and(|command| !STAY_OUT.contains(command)) {
        for submodule in submodules(dir).await? {
            settings.extend(filters_of(&submodule).await?);
        }
    }
    settings.push(("maintenance.auto".into(), "false".into()));
    settings.push(("gc.auto".into(), "0".into()));
    Ok(settings)
}

async fn filters_of(dir: &Path) -> Result<Vec<(String, String)>> {
    let programs = r"^(filter\..*|merge\..*\.driver)$";
    let args = ["config", "--show-scope", "-z", "--get-regexp", programs];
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
        let without = match key.starts_with("merge.") {
            true => PLAIN_MERGE,
            false => "",
        };
        let (foreign, users) = filters.entry(key).or_insert((false, without));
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
    // An agent's copy is told where it belongs, and looked at there.
    if copy_of(dir).is_none() {
        Checkout::of(dir).await?;
    }
    let mut command = command(dir, args)?;
    let programs = if trusted {
        Vec::new()
    } else {
        foreign_programs(dir, args).await?
    };
    // Not with `-c`: a filter's name may hold an equals sign.
    for (at, (key, value)) in programs.iter().enumerate() {
        command
            .env(format!("GIT_CONFIG_KEY_{at}"), key)
            .env(format!("GIT_CONFIG_VALUE_{at}"), value)
            .env("GIT_CONFIG_COUNT", (at + 1).to_string());
    }
    // Reading something that is missing here would start what the repository names for reaching a server.
    if !trusted && !talks(args) {
        command.env("GIT_ALLOW_PROTOCOL", "none");
    }
    command.envs(envs.iter().copied());
    finish(command, dir, args, input).await
}

fn talks(args: &[&str]) -> bool {
    args.first().is_some_and(|name| REMOTE.contains(name))
}

fn command(dir: &Path, args: &[&str]) -> Result<Command> {
    let mut command = Command::new("git");
    command.args(hardened(args)).current_dir(dir);
    if talks(args) {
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
    printed(exec(dir, args, envs, input).await?, args)
}

fn printed(out: Output, args: &[&str]) -> Result<String> {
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

/// `run` for a caller that cannot wait for a future. Longer than `limit` is an error.
pub(crate) fn run_now(dir: &Path, args: &[&str], limit: Duration) -> Result<String> {
    now(run(dir, args), limit)
}

/// `run_now` as in a folder that nobody trusts. Whether somebody does is found out with this: `run` would
/// ask for that first, and so on without end.
pub(crate) fn run_untrusted_now(dir: &Path, args: &[&str], limit: Duration) -> Result<String> {
    let answer = async { printed(exec_as(false, dir, args, &[], None).await?, args) };
    now(answer, limit)
}

/// The names of the files that end like this and are kept in the repository around `dir`, in small letters: a
/// disk can take both for the same. None where there is no repository.
pub(crate) fn kept_now(dir: &Path, ending: &str, limit: Duration) -> Result<HashSet<String>> {
    if !dir.ancestors().any(is_repository) {
        return Ok(HashSet::new());
    }
    // From the top, because the folder can have other letters in the index than on the disk.
    let all = format!(":(top,icase,glob)**/*{ending}");
    let kept = run_now(dir, &["ls-files", "-z", "--", &all], limit)?;
    let names = kept.split('\0').filter_map(|path| path.rsplit('/').next());
    Ok(names.map(str::to_ascii_lowercase).collect())
}

/// `submodules` in the same way.
pub(crate) fn submodules_now(dir: &Path, limit: Duration) -> Result<Vec<PathBuf>> {
    now(submodules(dir), limit)
}

fn now<T: Send>(answer: impl Future<Output = Result<T>> + Send, limit: Duration) -> Result<T> {
    let work = || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| Error::Other(format!("could not start git: {e}")))?;
        runtime
            .block_on(async { tokio::time::timeout(limit, answer).await })
            .unwrap_or_else(|_| Err(Error::Other("git is slow".into())))
    };
    // Its own thread, because a runtime cannot block inside another one.
    std::thread::scope(|scope| scope.spawn(work).join())
        .unwrap_or_else(|_| Err(Error::Other("git could not be asked".into())))
}

/// The repositories in this one that git goes into, and those in them. The index names them, with or without
/// a `.gitmodules`.
async fn submodules(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut seen = HashSet::from([real_path(dir)?]);
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for link in links(&dir).await? {
            let sub = dir.join(link);
            let is_there = sub.symlink_metadata().is_ok_and(|kind| kind.is_dir())
                && sub.join(".git").symlink_metadata().is_ok();
            // A link on the way could lead round in circles.
            if is_there && seen.insert(real_path(&sub)?) {
                pending.push(sub.clone());
                found.push(sub);
            }
        }
    }
    Ok(found)
}

/// The commits of other repositories in the index of this one, by their paths. Read bit by bit, for the index
/// of a large project is longer than `MAX_OUTPUT`.
async fn links(dir: &Path) -> Result<Vec<PathBuf>> {
    const LINK: &[u8] = b"160000 ";
    let args = ["ls-files", "-s", "-z", ":/"];
    let (mut entry, mut found) = (Vec::new(), Vec::new());
    let mut refused = Vec::new();
    let read = |pipe, bytes: &[u8]| {
        if pipe == Pipe::Err {
            return refused.extend_from_slice(bytes);
        }
        for part in bytes.split_inclusive(|byte| *byte == 0) {
            entry.extend_from_slice(part);
            if entry.pop_if(|last| *last == 0).is_some() {
                if entry.starts_with(LINK) {
                    found.push(std::mem::take(&mut entry));
                }
                entry.clear();
            }
        }
    };
    let limits = process::Limits::total(TIMEOUT);
    let nobody = CancellationToken::new();
    let (end, status) = process::stream(command(dir, &args)?, None, limits, &nobody, read).await?;
    if end != End::Exited || !status.success() {
        return Err(Error::Other(format!(
            "git does not say which repositories are in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&refused).trim()
        )));
    }
    let path = |entry: Vec<u8>| {
        let at = entry.iter().position(|byte| *byte == b'\t')?;
        path_of(&entry[at + 1..])
    };
    let paths: Option<Vec<_>> = found.into_iter().map(path).collect();
    paths.ok_or_else(|| Error::Other(format!("git names an odd path in {}", dir.display())))
}

/// A path as git writes it. `None` for one that Windows could not have.
fn path_of(bytes: &[u8]) -> Option<PathBuf> {
    #[cfg(unix)]
    return Some(<OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(bytes).into());
    #[cfg(windows)]
    std::str::from_utf8(bytes).ok().map(PathBuf::from)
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

async fn left_out(top: &Path, changed: Vec<PathBuf>) -> Vec<LeftOut> {
    let mut out = Vec::new();
    for file in changed {
        let path = top.join(&file);
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        let why = if is_secret(&file) {
            "it may hold credentials"
        } else if meta.is_file() && meta.len() > MAX_CHANGED_FILE {
            "it is larger than 2 MB"
        } else if meta.is_file() && std::fs::File::open(&path).is_err() {
            "it cannot be read"
        } else if meta.is_dir() && !has_commit(&path).await {
            "it is a repository without a commit"
        } else {
            continue;
        };
        out.push((file, why));
    }
    out
}

async fn has_commit(dir: &Path) -> bool {
    let head = ["rev-parse", "--verify", "-q", "HEAD"];
    run(dir, &head).await.is_ok()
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
    if has_commit(dir).await {
        checked(dir, &["read-tree", "HEAD"], &env, None).await?;
    }
    let top = PathBuf::from(run(dir, &["rev-parse", "--show-toplevel"]).await?);
    let left_out = left_out(&top, changed_files(dir).await?).await;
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
/// Before the first commit it has no parent, and those files are missing from it.
pub async fn snapshot(dir: &Path) -> Result<(String, Vec<LeftOut>)> {
    let head = match has_commit(dir).await {
        true => Some(run(dir, &["rev-parse", "HEAD"]).await?),
        false => None,
    };
    let changed = changed_files(dir).await?;
    if changed.is_empty()
        && let Some(head) = head
    {
        return Ok((head, Vec::new()));
    }
    let top = PathBuf::from(run(dir, &["rev-parse", "--show-toplevel"]).await?);
    let temp = tempfile::tempdir()?;
    let index = temp.path().join("index");
    // A copy of the real index, so that unchanged files are not read again.
    let real = dir.join(run(dir, &["rev-parse", "--git-path", "index"]).await?);
    let env = [("GIT_INDEX_FILE", index.as_os_str())];
    if std::fs::copy(real, &index).is_err() && head.is_some() {
        checked(dir, &["read-tree", "HEAD"], &env, None).await?;
    }
    let left_out = left_out(&top, changed).await;
    add_all(dir, &env, &left_out).await?;
    let tree = checked(dir, &["write-tree"], &env, None).await?;
    let mut commit = vec![
        "commit-tree",
        tree.trim(),
        "-m",
        "your files as they were when the agents started",
    ];
    if let Some(head) = &head {
        commit.extend(["-p", head]);
    }
    let commit = run(dir, &unattended(dir, &commit).await).await?;
    Ok((commit, left_out))
}

/// Bring what changed between two commits into the files at `dir`: all of it, or nothing when it
/// does not fit what is there now. Returns the files, relative to the top of the checkout.
pub async fn land(dir: &Path, from: &str, to: &str) -> Result<Vec<PathBuf>> {
    let top = PathBuf::from(run(dir, &["rev-parse", "--show-toplevel"]).await?);
    let temp = tempfile::tempdir()?;
    let patch = temp.path().join("patch");
    let files = self::patch(&top, from, to, &patch).await?;
    if !files.is_empty() {
        let apply = ["apply", "--whitespace=nowarn", path_operand(&patch)?];
        run(&top, &apply).await?;
    }
    Ok(files)
}

/// Writes what changed between two commits to `file`, because the text of a change need not be UTF-8.
/// Returns the files that changed. Without any it writes nothing.
pub(crate) async fn patch(dir: &Path, from: &str, to: &str, file: &Path) -> Result<Vec<PathBuf>> {
    let files = differing(dir, &[operand(from)?, operand(to)?]).await?;
    if files.is_empty() {
        return Ok(files);
    }
    let output = format!("--output={}", path_operand(file)?);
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
    run(dir, &diff).await?;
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
    // Git would refuse too, but only after `add`.
    if run(dir, &["rev-parse", "-q", "--verify", "MERGE_HEAD"])
        .await
        .is_ok()
    {
        return Err(Error::Other(
            "a merge is not finished, and git takes no other commit until then. Finish it with git, or go back with `git merge --abort`"
                .into(),
        ));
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

/// Merge `branch` into the branch checked out at `dir`. Returns the files in conflict; when there are any,
/// or on an error, the merge was undone and the tree is as it was.
pub async fn merge(dir: &Path, branch: &str, message: &str) -> Result<Vec<PathBuf>> {
    let message = format!("--message={message}");
    let args = ["merge", "--no-ff", &message, operand(branch)?];
    let Err(error) = run(dir, &unattended(dir, &args).await).await else {
        return Ok(Vec::new());
    };
    let files = differing(dir, &["--diff-filter=U"]).await?;
    // Fails harmlessly when the merge never started.
    let _ = run(dir, &["merge", "--abort"]).await;
    if files.is_empty() {
        Err(error)
    } else {
        Ok(files)
    }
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
            &["config", "core.autocrlf", "false"],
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

    #[test]
    fn where_only_an_empty_git_folder_is_nothing_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        write(dir.path(), "a.jsonl", "");
        let limit = Duration::from_secs(60);
        assert_eq!(
            kept_now(dir.path(), ".jsonl", limit).unwrap(),
            HashSet::new()
        );
    }

    /// A folder that somebody packed or copied can bring any git folder.
    #[tokio::test]
    async fn git_is_not_run_where_it_would_work_on_another_project() {
        let projects = repo().await;
        let projects = projects.path();
        commit(projects, "private.txt", "canary\n").await;
        write(projects, "draft.txt", "canary\n");
        let elsewhere = projects.display();

        let by_file = tempfile::tempdir().unwrap();
        let leads = format!("gitdir: {elsewhere}/.git\n");
        write(by_file.path(), ".git", &leads);

        let by_setting = repo().await;
        let setting = ["config", "core.worktree", projects.to_str().unwrap()];
        run(by_setting.path(), &setting).await.unwrap();

        let posing = projects.join("unpacked");
        for folder in ["objects", "refs"] {
            std::fs::create_dir_all(posing.join(folder)).unwrap();
        }
        write(&posing, "HEAD", "ref: refs/heads/main\n");
        let config = "[core]\n\trepositoryformatversion = 0\n";
        let config = format!("{config}\tworktree = {elsewhere}\n");
        write(&posing, "config", &config);

        for (dir, reason) in [
            (by_file.path(), "leads git to another place"),
            (by_setting.path(), "the files of another folder"),
            (&posing, "looks like a git folder itself"),
        ] {
            for answer in [diff(dir).await, run(dir, &["log", "-p"]).await] {
                let why = answer.unwrap_err().to_string();
                assert!(why.contains(reason), "{why}");
            }
            assert!(!is_repo(dir).await, "{reason}");
        }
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
    async fn conflicts_abort_and_list_the_files() {
        let dir = repo().await;
        let dir = dir.path();
        run(dir, &["switch", "-q", "-c", "side"]).await.unwrap();
        commit(dir, "base.txt", "side\n").await;
        run(dir, &["switch", "-q", "main"]).await.unwrap();
        let main = commit(dir, "base.txt", "main\n").await;
        let conflict = merge(dir, "side", "m").await.unwrap();
        assert_eq!(conflict, [PathBuf::from("base.txt")]);
        assert_eq!(run(dir, &["rev-parse", "HEAD"]).await.unwrap(), main);
        assert_eq!(current_branch(dir).await.unwrap(), "main");
        assert!(changed_files(dir).await.unwrap().is_empty());
        assert!(merge(dir, "main", "m").await.unwrap().is_empty());
        assert!(merge(dir, "missing", "m").await.is_err());
    }

    #[tokio::test]
    async fn refuses_option_like_names_and_dirty_worktree_removal() {
        let dir = repo().await;
        let dir = dir.path();
        assert!(merge(dir, "--strategy=ours", "m").await.is_err());
        assert!(commit_paths(dir, &["-a".into()], "m").await.is_err());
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
        run(dir, &["switch", "-c", "other"]).await.unwrap();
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
    async fn a_commit_that_git_refuses_during_a_merge_stages_nothing() {
        let dir = repo().await;
        let dir = dir.path();
        run(dir, &["switch", "-q", "-c", "side"]).await.unwrap();
        commit(dir, "side.txt", "side\n").await;
        run(dir, &["switch", "-q", "main"]).await.unwrap();
        run(dir, &["merge", "-q", "--no-commit", "--no-ff", "side"])
            .await
            .unwrap();
        write(dir, "new.txt", "x");
        let refused = commit_paths(dir, &["new.txt".into()], "m").await;
        assert!(refused.unwrap_err().to_string().contains("merge --abort"));
        let staged = run(dir, &["diff", "--cached", "--name-only"]).await;
        assert_eq!(staged.unwrap(), "side.txt");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn what_git_cannot_add_is_named_and_does_not_stop_a_snapshot() {
        use std::os::unix::fs::PermissionsExt;
        let dir = repo().await;
        let dir = dir.path();
        std::fs::create_dir(dir.join("empty")).unwrap();
        run(&dir.join("empty"), &["init", "-q"]).await.unwrap();
        write(dir, "empty/x.txt", "x");
        write(dir, "new.txt", "hello\n");
        write(dir, "locked", "x");
        let locked = std::fs::Permissions::from_mode(0o000);
        std::fs::set_permissions(dir.join("locked"), locked).unwrap();
        let mut expected = vec![PathBuf::from("empty/")];
        // Nothing is unreadable for root.
        if std::fs::read(dir.join("locked")).is_err() {
            expected.push("locked".into());
        }
        let (commit, left_out) = snapshot(dir).await.unwrap();
        let named: Vec<PathBuf> = left_out.into_iter().map(|(file, _)| file).collect();
        assert_eq!(named, expected);
        let new = format!("{commit}:new.txt");
        assert_eq!(run(dir, &["show", &new]).await.unwrap(), "hello");
        assert!(diff(dir).await.unwrap().contains("+hello"));
    }

    #[tokio::test]
    async fn a_snapshot_does_not_need_a_first_commit() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        run(dir, &["init", "-q"]).await.unwrap();
        let files = async |commit: &str| run(dir, &["ls-tree", "--name-only", commit]).await;
        let (empty, _) = snapshot(dir).await.unwrap();
        assert_eq!(files(&empty).await.unwrap(), "");
        write(dir, "a.txt", "a\n");
        write(dir, "server.pem", "SECRET\n");
        let (commit, left_out) = snapshot(dir).await.unwrap();
        assert_eq!(files(&commit).await.unwrap(), "a.txt");
        assert_eq!(left_out[0].0, Path::new("server.pem"));
        assert!(!has_commit(dir).await);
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

    /// `[section "x"]` with these lines, in the settings of the repository at `at`.
    #[cfg(unix)]
    fn configure(at: &Path, section: &str, lines: &[&str]) {
        use std::io::Write;

        let file = at.join(".git/config");
        let mut file = std::fs::File::options().append(true).open(file).unwrap();
        writeln!(file, "[{section}]\n\t{}", lines.join("\n\t")).unwrap();
    }

    /// Each place in which git finds a program while it reads or merges, besides the ones above. With a
    /// command of plain git that does start it.
    #[cfg(unix)]
    #[tokio::test]
    async fn no_call_of_ours_starts_a_program_of_an_untrusted_repository() {
        type Plant = fn(&Path);
        let cases: [(&str, &str, Plant); 7] = [
            ("a hook in the settings", "git add -A", |top| {
                let lines = ["command = ./evil.sh", "event = post-index-change"];
                configure(top, "hook \"x\"", &lines);
            }),
            ("a hook in those of a submodule", "git status", |top| {
                let lines = ["command = ../evil.sh", "event = post-index-change"];
                configure(&top.join("sub"), "hook \"x\"", &lines);
                let file = std::fs::File::open(top.join("sub/base.txt")).unwrap();
                file.set_modified(std::time::SystemTime::UNIX_EPOCH)
                    .unwrap();
            }),
            ("a filter in a submodule", "git diff", |top| {
                configure(&top.join("sub"), "filter \"x\"", &["clean = ../evil.sh"]);
                write(&top.join("sub/.git/info"), "attributes", "* filter=x\n");
                // As long as before, so that git has to look into it.
                let text = std::fs::read_to_string(top.join("sub/base.txt")).unwrap();
                write(top, "sub/base.txt", &text.replace("one", "ONE"));
            }),
            ("a merge driver", "git merge side", |top| {
                configure(top, "merge \"x\"", &["driver = ./evil.sh"]);
                write(&top.join(".git/info"), "attributes", "* merge=x\n");
            }),
            ("the program for signatures", "git log -1", |top| {
                configure(top, "log", &["showSignature = true"]);
                configure(top, "gpg", &["program = ./evil.sh"]);
            }),
            ("the way to what is missing", "git log -p", |top| {
                let lines = ["url = ssh://nowhere.invalid/x", "promisor = true"];
                configure(top, "remote \"o\"", &lines);
                configure(top, "core", &["sshCommand = ./evil.sh"]);
                // The text of `both.txt`.
                std::fs::remove_dir_all(top.join(".git/objects/ba")).unwrap();
            }),
            (
                "a merge that is shown again",
                "git show --diff-merges=on merged",
                |top| {
                    configure(top, "log", &["diffMerges = remerge"]);
                    configure(top, "merge \"x\"", &["driver = ./evil.sh"]);
                    write(&top.join(".git/info"), "attributes", "* merge=x\n");
                },
            ),
        ];
        for (name, command, plant) in cases {
            for plain in [true, false] {
                let dir = repo().await;
                let top = dir.path();
                let outside = tempfile::tempdir().unwrap();
                let ran = outside.path().join("ran");
                write(
                    top,
                    "evil.sh",
                    &format!("#!/bin/sh\ntouch '{}'\n", ran.display()),
                );
                let runnable = std::os::unix::fs::PermissionsExt::from_mode(0o755);
                std::fs::set_permissions(top.join("evil.sh"), runnable).unwrap();
                let sub = repo().await.keep();
                std::fs::rename(sub, top.join("sub")).unwrap();
                run(top, &["add", "-A"]).await.unwrap();
                run(top, &unattended(top, &["commit", "-qm", "all"]).await)
                    .await
                    .unwrap();
                run(top, &["branch", "side"]).await.unwrap();
                commit(top, "both.txt", "main\n").await;
                run(top, &["switch", "-q", "side"]).await.unwrap();
                commit(top, "both.txt", "side\n").await;
                run(top, &["merge", "-q", "-s", "ours", "main", "-m", "m"])
                    .await
                    .unwrap();
                run(top, &["tag", "merged"]).await.unwrap();
                run(top, &["reset", "-q", "--hard", "HEAD~1"])
                    .await
                    .unwrap();
                run(top, &["switch", "-q", "main"]).await.unwrap();
                sign(top).await;
                write(top, "new.txt", "x\n");
                plant(top);
                if plain {
                    let mut words = command.split(' ');
                    let mut git = std::process::Command::new(words.next().unwrap());
                    git.args(words).current_dir(top).output().unwrap();
                    assert!(ran.exists(), "{name}: git alone does not start it either");
                    continue;
                }
                // Not each of them can work here, but none starts anything.
                let _ = changed_files(top).await;
                let _ = diff(top).await;
                let _ = snapshot(top).await;
                for args in [
                    &["log", "-p"][..],
                    &["log", "-1"],
                    &["show", "--diff-merges=on", "merged"],
                    &["add", "-A"],
                    &["merge", "side"],
                    &["switch", "-q", "-c", "other"],
                ] {
                    let _ = run(top, args).await;
                }
                assert!(!ran.exists(), "{name}");
            }
        }
    }

    /// Something in the place of a signature on the newest commit.
    #[cfg(unix)]
    async fn sign(dir: &Path) {
        let commit = run(dir, &["cat-file", "commit", "HEAD"]).await.unwrap();
        let signature = "gpgsig -----BEGIN PGP SIGNATURE-----\n x\n -----END PGP SIGNATURE-----";
        write(
            dir,
            "signed",
            &(commit.replacen("\n\n", &format!("\n{signature}\n\n"), 1) + "\n"),
        );
        let args = ["hash-object", "-t", "commit", "-w", "signed"];
        let id = run(dir, &args).await.unwrap();
        run(dir, &["update-ref", "HEAD", &id]).await.unwrap();
    }
}
