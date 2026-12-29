//! Undo. Snapshots the workspace into a shadow git repo under `.varuna/`, never the user's own refs or index.
//!
//! shortcut: nested repositories are recorded as links, so their files are not restored.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use super::held::{Held, can_be_held};
use super::secrets::{SECRETS, is_secret};
use crate::process::{self, End};
use crate::tools::{MAX_OUTPUT_BYTES, cut_middle};
use crate::workspace::{FileLock, Workspace};
use crate::{Error, Result, state};

/// Larger files are saved only when the user's own git tracks them: downloads and builds filled disks.
pub(crate) const MAX_UNTRACKED: u64 = 2 << 20;
const GIT_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_GIT_OUTPUT: usize = 20_000_000;
const SKIPPED: &str = "Varuna-Skipped: ";
const HELD: &str = "Varuna-Held: ";
const HEALTH: &str = "Varuna-Health: ";
pub(super) const GITLINK: &str = "160000";
/// Store bytes exactly: no line-ending conversion or filters.
pub(super) const ATTRIBUTES: &str = "* -text -eol -ident -filter -working-tree-encoding\n";

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Checkpoint {
    /// Shadow commit id.
    pub id: String,
    pub label: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// Verification state when taken: "passed", "failed" or "unknown". Only "passed" is healthy.
    pub health: String,
    /// What could not be saved, relative to the root: too large, unreadable, or a repository without
    /// a commit. A restore leaves it as it is.
    #[serde(default)]
    pub skipped: Vec<String>,
    #[serde(skip)]
    pub(super) held: Held,
}

pub(super) fn shadow(workspace: &Workspace) -> PathBuf {
    workspace.state_dir().join("checkpoints")
}

pub(super) struct Output {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

pub(super) async fn run(
    workspace: &Workspace,
    args: &[&str],
    input: Option<&[u8]>,
) -> Result<Output> {
    let dir = shadow(workspace);
    check_settings(&dir)?;
    run_in(&dir, workspace.root(), args, input).await
}

/// What `git init` writes. A project can come with a repository in this place, and the settings of
/// that one can name programs.
const SETTINGS: [&str; 10] = [
    "bare",
    "filemode",
    "ignorecase",
    "logallrefupdates",
    "objectformat",
    "precomposeunicode",
    "refstorage",
    "repositoryformatversion",
    "symlinks",
    "worktree",
];

/// An error for a repository that is not as `git init` made it for us.
pub(super) fn check_settings(dir: &Path) -> Result<()> {
    let config = dir.join("config");
    state::check(&config)?;
    let text = match std::fs::read_to_string(&config) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        text => text?,
    };
    let lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let is_ours = lines.into_iter().all(|line| match line.split_once('=') {
        // The place of the files is given with every call, and that counts.
        Some((key, _)) if key.trim() == "worktree" => true,
        Some((key, value)) => {
            SETTINGS.contains(&key.trim()) && value.trim().chars().all(char::is_alphanumeric)
        }
        None => ["[core]", "[extensions]"].contains(&line),
    });
    // A file with this name sends git to another repository.
    if is_ours && !dir.join("commondir").exists() {
        return Ok(());
    }
    Err(Error::tool(format!(
        "{} has settings that Varuna did not write, so it may have come with the project. Delete that folder, then Varuna makes a new one",
        dir.display()
    )))
}

/// Git with a repository of Varuna's own in `dir`, for the files in `files`. No setting of the user or
/// the project reaches it, so it starts no program that they name.
pub(super) async fn run_in(
    dir: &Path,
    files: &Path,
    args: &[&str],
    input: Option<&[u8]>,
) -> Result<Output> {
    run_with(&dir.join("index"), dir, files, args, input).await
}

pub(super) async fn run_with(
    index: &Path,
    dir: &Path,
    files: &Path,
    args: &[&str],
    input: Option<&[u8]>,
) -> Result<Output> {
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    command
        .env("GIT_DIR", dir)
        .env("GIT_WORK_TREE", files)
        .env("GIT_INDEX_FILE", index)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .current_dir(files)
        .args([
            "-c",
            "user.name=varuna",
            "-c",
            "user.email=varuna@localhost",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.quotePath=false",
            "-c",
            "commit.gpgsign=false",
            // Nothing may outlive the call that started it.
            "-c",
            "gc.autoDetach=false",
        ])
        .args(args);
    // It gets its own session, so Ctrl-C cannot reach it halfway through a write, and it has ended
    // before our lock is released, so it cannot write under the next one.
    let done = process::capture(
        command,
        input.map(<[u8]>::to_vec),
        GIT_TIMEOUT,
        MAX_GIT_OUTPUT,
        &CancellationToken::new(),
    )
    .await
    .map_err(|e| {
        Error::tool(format!(
            "Cannot run git ({e}). Install git to use checkpoints."
        ))
    })?;
    let name = args.first().unwrap_or(&"");
    if done.end != End::Exited {
        return Err(Error::tool("git timed out while checkpointing."));
    }
    if done.cut {
        return Err(Error::tool(format!(
            "Checkpoint git {name} said more than Varuna can hold."
        )));
    }
    // check-ignore and rev-parse use 1 for "no".
    if !matches!(done.status.code(), Some(0 | 1)) {
        return Err(Error::tool(format!(
            "Checkpoint git {name} failed: {}",
            done.stderr.trim()
        )));
    }
    Ok(Output {
        code: done.status.code(),
        stdout: done.stdout,
        stderr: done.stderr,
    })
}

pub(super) async fn git(workspace: &Workspace, args: &[&str]) -> Result<Vec<u8>> {
    feed(workspace, args, None).await
}

async fn feed(workspace: &Workspace, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>> {
    let output = run(workspace, args, input).await?;
    if output.code == Some(0) {
        Ok(output.stdout)
    } else {
        Err(Error::tool(format!(
            "Checkpoint git {} failed.",
            args.first().unwrap_or(&"")
        )))
    }
}

async fn line(workspace: &Workspace, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8_lossy(&git(workspace, args).await?)
        .trim()
        .to_string())
}

/// Git allows one writer per index. Held around everything that writes, across processes.
pub(super) async fn lock(workspace: &Workspace) -> Result<FileLock> {
    let (state_dir, shadow) = (workspace.state_dir(), shadow(workspace));
    let waiting = tokio::task::spawn_blocking(move || {
        state::folder(&state_dir)?;
        let lock = FileLock::wait(&state_dir.join("checkpoints.lock"))?;
        state::check_all(&shadow)?;
        // Nobody else is writing, so a lock file in here was left by a git that was killed.
        for dir in [shadow.join("refs/heads"), shadow] {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                if entry.path().extension().is_some_and(|e| e == "lock") {
                    std::fs::remove_file(entry.path())?;
                }
            }
        }
        Ok::<_, std::io::Error>(lock)
    });
    let lock = waiting
        .await
        .map_err(|e| Error::tool(format!("Checkpoint lock failed: {e}")))??;
    Ok(lock)
}

/// Never snapshot credentials or Varuna's own state.
pub(super) fn excluded() -> String {
    format!(".varuna/\n{SECRETS}")
}

async fn init(workspace: &Workspace) -> Result<()> {
    let dir = shadow(workspace);
    state::folder(&dir)?;
    // Git lets others read what it stores, also when only the user can read the file itself.
    #[cfg(unix)]
    std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    if !dir.join("HEAD").exists() {
        git(workspace, &["init", "-q", "--template="]).await?;
    }
    let exclude = excluded();
    for (name, content) in [("exclude", exclude.as_str()), ("attributes", ATTRIBUTES)] {
        let file = dir.join("info").join(name);
        if std::fs::read_to_string(&file).ok().as_deref() != Some(content) {
            state::write(&file, content.as_bytes())?;
        }
    }
    Ok(())
}

fn names(list: &[u8]) -> impl Iterator<Item = &[u8]> {
    let names = list.split(|byte| *byte == 0);
    names.filter(|name| !name.is_empty())
}

/// For names as git gives them. Its own list of what to leave out is not enough: a `.gitignore` of the
/// project counts more, and on most systems it tells capital letters from small ones.
pub(super) fn secrets(list: &[u8]) -> impl Iterator<Item = &[u8]> {
    names(list).filter(|name| is_secret(Path::new(&*String::from_utf8_lossy(name))))
}

/// New, changed and deleted files that the index does not have as they are now, and apart from them
/// those with secrets.
async fn pending(workspace: &Workspace) -> Result<(Vec<String>, Vec<Vec<u8>>)> {
    let args = [
        "ls-files",
        "-z",
        "--others",
        "--modified",
        "--exclude-standard",
    ];
    let out = match git(workspace, &args).await {
        Ok(out) => out,
        Err(_) => {
            // Only a cache, and a git that was killed can leave it damaged.
            let _ = std::fs::remove_file(shadow(workspace).join("index"));
            git(workspace, &args).await?
        }
    };
    let mut paths: Vec<String> = names(&out)
        .filter_map(|path| String::from_utf8(path.to_vec()).ok())
        .filter(|path| !is_secret(Path::new(path)))
        .collect();
    paths.sort();
    paths.dedup();
    Ok((paths, secrets(&out).map(<[u8]>::to_vec).collect()))
}

/// Those of them over the limit that the user's own git does not track.
async fn too_large(workspace: &Workspace, mut large: Vec<String>) -> Result<Vec<String>> {
    let root = workspace.root();
    large.retain(|path| {
        let meta = root.join(path).symlink_metadata();
        meta.is_ok_and(|m| m.is_file() && m.len() > MAX_UNTRACKED)
    });
    let mut tracked = HashSet::new();
    for some in large.chunks(200) {
        let mut args = vec!["--literal-pathspecs", "ls-files", "-z", "--"];
        args.extend(some.iter().map(String::as_str));
        // An error means the user has no repository here, so nothing is tracked.
        if let Ok(out) = crate::vcs::git::run(root, &args).await {
            tracked.extend(out.split('\0').map(String::from));
        }
    }
    large.retain(|path| !tracked.contains(path));
    Ok(large)
}

async fn untrack(workspace: &Workspace, paths: &[impl AsRef<[u8]>]) -> Result<()> {
    let args = [
        "--literal-pathspecs",
        "rm",
        "--cached",
        // Also what is in no commit yet, from a snapshot that was cut off.
        "-f",
        "-r",
        "-q",
        "--ignore-unmatch",
        "--pathspec-from-file=-",
        "--pathspec-file-nul",
    ];
    feed(workspace, &args, Some(&nul_list(paths)))
        .await
        .map(drop)
}

/// The tree of the workspace as it is now, and what could not be saved in it.
async fn snapshot(workspace: &Workspace, held: &BTreeSet<String>) -> Result<(String, Vec<String>)> {
    let (open, secret) = pending(workspace).await?;
    let mut skipped = too_large(workspace, open).await?;
    let without = |path: &[u8]| [b":(exclude,literal)", path].concat();
    // Before `add`, which keeps the content of all that it takes.
    let mut specs = vec![b".".to_vec()];
    specs.extend(secret.iter().map(|path| without(path)));
    if !skipped.is_empty() {
        // An old, smaller version in the index would pass for the current one.
        untrack(workspace, &skipped).await?;
        specs.extend(skipped.iter().map(|path| without(path.as_bytes())));
    }
    let args = [
        "add",
        "-A",
        "--ignore-errors",
        "--pathspec-from-file=-",
        "--pathspec-file-nul",
    ];
    let added = run(workspace, &args, Some(&nul_list(&specs))).await?;
    if added.code != Some(0) {
        // It cannot read some of it, or that is a repository without a commit. The rest is added.
        skipped = pending(workspace).await?.0;
        untrack(workspace, &skipped).await?;
    }
    let root = workspace.root();
    let is_there = |path: &&String| {
        root.join(path)
            .symlink_metadata()
            .is_ok_and(|m| !m.is_dir())
    };
    let there = held.iter().filter(|path| !skipped.contains(path));
    let (can, mut cannot): (Vec<String>, Vec<String>) = there
        .filter(is_there)
        .cloned()
        .partition(|path| can_be_held(root, Path::new(path)));
    if !can.is_empty() {
        let args = [
            "--literal-pathspecs",
            "add",
            "-f",
            "--ignore-errors",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ];
        let add = async |files: &[String]| {
            let added = run(workspace, &args, Some(&nul_list(files))).await?;
            Ok::<_, Error>(added.code == Some(0))
        };
        if !add(&can).await? {
            // Git does not say which one it was.
            for file in can {
                if !add(std::slice::from_ref(&file)).await? {
                    cannot.push(file);
                }
            }
        }
    }
    if !cannot.is_empty() {
        // What the index has of them is from before.
        untrack(workspace, &cannot).await?;
        skipped.extend(cannot);
    }
    // From an earlier version, or made since we looked.
    let index = git(workspace, &["ls-files", "-z"]).await?;
    let secret: Vec<&[u8]> = secrets(&index).collect();
    if !secret.is_empty() {
        untrack(workspace, &secret).await?;
    }
    Ok((line(workspace, &["write-tree"]).await?, skipped))
}

async fn has_head(workspace: &Workspace) -> Result<bool> {
    Ok(
        run(workspace, &["rev-parse", "-q", "--verify", "HEAD"], None)
            .await?
            .code
            == Some(0),
    )
}

async fn log(workspace: &Workspace, range: &[&str]) -> Result<Vec<Checkpoint>> {
    let mut args = vec!["log", "-z", "--format=%H%x00%ct%x00%B"];
    args.extend(range);
    let out = git(workspace, &args).await?;
    let text = String::from_utf8_lossy(&out);
    let fields: Vec<&str> = text.split('\0').collect();
    Ok(fields
        .as_chunks::<3>()
        .0
        .iter()
        .map(|f| {
            let (text, health) = f[2]
                .trim_end()
                .rsplit_once(HEALTH)
                .unwrap_or((f[2], "unknown"));
            // Older ones say nothing of it.
            let (text, held) = text.trim_end().rsplit_once(HELD).unwrap_or((text, "{}"));
            let (label, skipped) = text.trim_end().rsplit_once(SKIPPED).unwrap_or((text, "[]"));
            Checkpoint {
                id: f[0].to_string(),
                label: label.trim_end().to_string(),
                created_at: f[1]
                    .parse()
                    .ok()
                    .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
                    .unwrap_or_default(),
                health: health.to_string(),
                skipped: serde_json::from_str(skipped).unwrap_or_default(),
                held: serde_json::from_str(held.trim_end()).unwrap_or_default(),
            }
        })
        .collect())
}

pub(super) async fn one(workspace: &Workspace, id: &str) -> Result<Checkpoint> {
    log(workspace, &["-1", id])
        .await?
        .pop()
        .ok_or_else(|| Error::tool("The checkpoint could not be read back."))
}

/// Cheap when nothing changed: returns the latest checkpoint instead of a new one.
/// What could not be saved is named in the label and listed in `skipped`.
pub async fn create(workspace: &Workspace, label: &str, health: &str) -> Result<Checkpoint> {
    if workspace.is_wide() {
        return Err(Error::tool(format!(
            "{} is too wide to snapshot. Run Varuna in a project folder to be able to undo.",
            workspace.root().display()
        )));
    }
    let _guard = lock(workspace).await?;
    init(workspace).await?;
    let latest = match has_head(workspace).await? {
        true => Some(one(workspace, "HEAD").await?),
        false => None,
    };
    let held = latest.as_ref().map(|point| point.held.clone().all());
    let held = held.unwrap_or_default();
    let (tree, skipped) = snapshot(workspace, &held).await?;
    if let Some(latest) = latest
        && latest.held.here == held
        && line(workspace, &["rev-parse", "HEAD^{tree}"]).await? == tree
        && latest.skipped == skipped
        && (health == latest.health || health == "unknown")
    {
        return Ok(latest);
    }
    let mut label = label.replace('\0', " ");
    if !skipped.is_empty() {
        let more = if skipped.len() > 3 { ", ..." } else { "" };
        let names = skipped[..skipped.len().min(3)].join(", ");
        label.push_str(&format!(" (not saved: {names}{more})"));
    }
    let point = Checkpoint {
        id: String::new(),
        label,
        created_at: chrono::Utc::now(),
        health: health.into(),
        skipped,
        held: Held::of(held),
    };
    let point = commit(workspace, &tree, &point).await?;
    // Packs loose objects once there are thousands; until then it only counts them.
    let _ = git(workspace, &["gc", "--auto", "--quiet"]).await;
    Ok(point)
}

/// Makes this tree the newest checkpoint, with what `about` says of it.
pub(super) async fn commit(
    workspace: &Workspace,
    tree: &str,
    about: &Checkpoint,
) -> Result<Checkpoint> {
    let Checkpoint { label, health, .. } = about;
    let skipped = serde_json::to_string(&about.skipped)?;
    let held = serde_json::to_string(&about.held)?;
    let message = format!("{label}\n\n{SKIPPED}{skipped}\n{HELD}{held}\n{HEALTH}{health}");
    // Through stdin: a long list does not fit in an argument.
    let mut args = vec!["commit-tree", tree, "-F", "-"];
    if has_head(workspace).await? {
        args.extend(["-p", "HEAD"]);
    }
    let id = feed(workspace, &args, Some(message.as_bytes())).await?;
    let id = String::from_utf8_lossy(&id).trim().to_string();
    git(workspace, &["update-ref", "HEAD", &id]).await?;
    one(workspace, &id).await
}

/// Those of them that git ignores here.
pub(super) async fn ignored(workspace: &Workspace, paths: &[&String]) -> Result<HashSet<String>> {
    if paths.is_empty() {
        return Ok(HashSet::new());
    }
    let input = nul_list(paths.iter().copied());
    let args = ["check-ignore", "--no-index", "-z", "--stdin"];
    let out = run(workspace, &args, Some(&input)).await?.stdout;
    let paths = out.split(|b| *b == 0).filter(|p| !p.is_empty());
    Ok(paths
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect())
}

/// Newest first.
pub async fn list(workspace: &Workspace) -> Result<Vec<Checkpoint>> {
    if !shadow(workspace).join("HEAD").exists() {
        return Ok(Vec::new());
    }
    let _guard = lock(workspace).await?;
    if !has_head(workspace).await? {
        return Ok(Vec::new());
    }
    let mut points = log(workspace, &["HEAD"]).await?;
    let fuller = points.iter().filter_map(|p| p.held.instead_of.clone());
    let fuller: HashSet<String> = fuller.collect();
    points.retain(|point| !fuller.contains(&point.id));
    Ok(points)
}

/// Ids reach git as arguments, so only hex gets through.
pub(super) async fn verify_id(workspace: &Workspace, id: &str) -> Result<()> {
    let hex = (4..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit());
    let known = hex
        && shadow(workspace).join("HEAD").exists()
        && run(
            workspace,
            &["rev-parse", "-q", "--verify", &format!("{id}^{{commit}}")],
            None,
        )
        .await?
        .code
            == Some(0);
    if known {
        Ok(())
    } else {
        Err(Error::tool(
            "Unknown checkpoint id. List the checkpoints and use one of those ids.",
        ))
    }
}

/// What each of these snapshots holds, as one id: the same for two that hold the same.
pub(crate) async fn trees(workspace: &Workspace, ids: &[&str]) -> Result<HashMap<String, String>> {
    let asked: String = ids.iter().map(|id| format!("{id}^{{tree}}\n")).collect();
    let args = ["cat-file", "--batch-check=%(objectname) %(objecttype)"];
    let said = feed(workspace, &args, Some(asked.as_bytes())).await?;
    let said = String::from_utf8_lossy(&said);
    // One that is not there is answered with its name and `missing`.
    let found = ids.iter().zip(said.lines()).filter_map(|(id, line)| {
        let tree = line.strip_suffix(" tree")?;
        Some(((*id).to_owned(), tree.to_owned()))
    });
    Ok(found.collect())
}

struct Change {
    path: String,
    /// Absent in the destination.
    deleted: bool,
}

async fn changes(workspace: &Workspace, from: &str, to: &str) -> Result<Vec<Change>> {
    let args = ["diff", "--raw", "-z", "--no-renames", from, to];
    let (mut changes, _) = parse_raw(&git(workspace, &args).await?)?;
    // An older checkpoint can have some. They stay as they are, and that a later one lacks them says
    // nothing.
    changes.retain(|change| !is_secret(Path::new(&change.path)));
    Ok(changes)
}

/// Changed files, and nested repositories that changed.
fn parse_raw(out: &[u8]) -> Result<(Vec<Change>, Vec<String>)> {
    let mut fields = out.split(|b| *b == 0);
    let (mut changes, mut nested) = (Vec::new(), Vec::new());
    while let (Some(meta), Some(path)) = (fields.next(), fields.next()) {
        let meta = String::from_utf8_lossy(meta);
        let mut parts = meta.trim_start_matches(':').split(' ');
        let (old, new) = (parts.next(), parts.next());
        let deleted = meta.ends_with('D');
        if (deleted && old == Some(GITLINK)) || new == Some(GITLINK) {
            nested.push(String::from_utf8_lossy(path).into_owned());
            continue;
        }
        // shortcut: a non-UTF-8 file name fails the restore instead of being mangled.
        let path = String::from_utf8(path.to_vec())
            .map_err(|_| Error::tool("A file name is not UTF-8; restore it with git by hand."))?;
        changes.push(Change { path, deleted });
    }
    Ok((changes, nested))
}

fn nul_list(paths: impl IntoIterator<Item = impl AsRef<[u8]>>) -> Vec<u8> {
    let mut list = Vec::new();
    for path in paths {
        list.extend_from_slice(path.as_ref());
        list.push(0);
    }
    list
}

async fn check_out(workspace: &Workspace, id: &str, paths: &[&String]) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let input = nul_list(paths.iter().copied());
    // check-ignore rejects literal mode, so it is set per command.
    let args = [
        "--literal-pathspecs",
        "checkout",
        id,
        "--pathspec-from-file=-",
        "--pathspec-file-nul",
    ];
    match run(workspace, &args, Some(&input)).await?.code {
        Some(0) => Ok(()),
        _ => Err(Error::tool("git could not restore the files.")),
    }
}

/// Restore files to that state (including deleting files made since), then read back and verify.
/// Takes a checkpoint of the current state first, so undo can be undone. Returns changed paths.
/// What could not be saved is never touched; `uncovered` names it.
pub async fn restore(workspace: &Workspace, id: &str) -> Result<Vec<PathBuf>> {
    put_back(workspace, id, None).await
}

/// `restore` for these absolute paths alone. Everything else stays as it is.
pub async fn restore_only(
    workspace: &Workspace,
    id: &str,
    paths: &[PathBuf],
) -> Result<Vec<PathBuf>> {
    put_back(workspace, id, Some(paths)).await
}

async fn put_back(
    workspace: &Workspace,
    id: &str,
    only: Option<&[PathBuf]>,
) -> Result<Vec<PathBuf>> {
    let meant = |path: &str| only.is_none_or(|only| only.contains(&workspace.root().join(path)));
    verify_id(workspace, id).await?;
    let current = create(workspace, "before undo", "unknown").await?;
    let _guard = lock(workspace).await?;
    let target = one(workspace, id).await?;
    let mut unsaved = target.skipped;
    unsaved.extend(current.skipped);
    // Also what lies below: git would delete the file to make room for a directory.
    let untouched = |path: &str| unsaved.iter().any(|l| Path::new(path).starts_with(l));
    let mut changes = changes(workspace, &current.id, id).await?;
    changes.retain(|c| meant(&c.path) && !untouched(&c.path));
    let (ignores, rest): (Vec<&String>, Vec<&String>) = changes
        .iter()
        .filter(|c| !c.deleted)
        .map(|c| &c.path)
        .partition(|p| Path::new(p).file_name().is_some_and(|n| n == ".gitignore"));
    // Old ignore rules first: a file they cover was not "created since", only un-ignored.
    check_out(workspace, id, &ignores).await?;
    let created: Vec<&String> = changes
        .iter()
        .filter(|c| c.deleted)
        .map(|c| &c.path)
        .collect();
    let mut kept = ignored(workspace, &created).await?;
    // Of these it is known that they were not there.
    kept.retain(|path| !target.held.here.contains(path));
    let mut changed: Vec<PathBuf> = ignores.iter().map(PathBuf::from).collect();
    for path in created.iter().filter(|p| !kept.contains(p.as_str())) {
        let full = workspace.root().join(path);
        match std::fs::remove_file(&full) {
            Ok(()) => changed.push(PathBuf::from(path)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::tool(format!("Could not remove {path}: {e}"))),
        }
        // Drop directories that are now empty; a non-empty one refuses.
        for parent in full
            .ancestors()
            .skip(1)
            .take_while(|p| *p != workspace.root())
        {
            if std::fs::remove_dir(parent).is_err() {
                break;
            }
        }
    }
    for path in &rest {
        // git would delete a directory, ignored files included, to make room for a file.
        let full = workspace.root().join(path);
        if full.symlink_metadata().is_ok_and(|m| m.is_dir()) && std::fs::remove_dir(&full).is_err()
        {
            return Err(Error::tool(format!(
                "{path} is a directory with untracked files now. Move it away, then undo again."
            )));
        }
    }
    check_out(workspace, id, &rest).await?;
    changed.extend(rest.iter().map(PathBuf::from));

    if !kept.is_empty() {
        untrack(workspace, &kept.iter().cloned().collect::<Vec<_>>()).await?;
    }
    let (now, skipped) = snapshot(workspace, &current.held.here).await?;
    let mut wrong = self::changes(workspace, id, &now).await?;
    wrong.retain(|c| {
        meant(&c.path)
            && !kept.contains(&c.path)
            && !untouched(&c.path)
            && !skipped.contains(&c.path)
    });
    if let Some(first) = wrong.first() {
        return Err(Error::tool(format!(
            "Undo did not fully restore the checkpoint ({} paths differ, first {}).",
            wrong.len(),
            first.path
        )));
    }
    Ok(changed)
}

/// What a `restore` of `id` left as it is: files that were or are not saved, secrets that an older
/// version did save, and repositories inside this folder that changed or have uncommitted changes. Ask
/// right after the restore, and tell the user.
pub async fn uncovered(workspace: &Workspace, id: &str) -> Result<Vec<PathBuf>> {
    verify_id(workspace, id).await?;
    // The newest one is what `restore` took before it changed anything.
    let mut paths = one(workspace, id).await?.skipped;
    paths.extend(one(workspace, "HEAD").await?.skipped);
    let moved = ["diff", "--raw", "-z", "--no-renames", id, "HEAD"];
    let dirty = ["diff-files", "--raw", "-z", "--ignore-submodules=none"];
    for args in [&moved[..], &dirty[..]] {
        let (changes, nested) = parse_raw(&git(workspace, args).await?)?;
        let secret = changes.into_iter().map(|change| change.path);
        paths.extend(secret.filter(|path| is_secret(Path::new(path))));
        paths.extend(nested);
    }
    paths.sort();
    paths.dedup();
    Ok(paths.into_iter().map(PathBuf::from).collect())
}

/// Absolute paths that differ between two checkpoints, including created and deleted files.
pub async fn changed(workspace: &Workspace, from: &str, to: &str) -> Result<Vec<PathBuf>> {
    verify_id(workspace, from).await?;
    verify_id(workspace, to).await?;
    let changes = changes(workspace, from, to).await?;
    Ok(changes
        .into_iter()
        .map(|c| workspace.root().join(c.path))
        .collect())
}

/// Unified diff between two checkpoints, bounded.
pub async fn diff(workspace: &Workspace, from: &str, to: &str) -> Result<String> {
    verify_id(workspace, from).await?;
    verify_id(workspace, to).await?;
    // Models read it, and an older checkpoint can have secrets.
    let names = ["diff", "--name-only", "-z", "--no-renames", from, to];
    let names = git(workspace, &names).await?;
    let mut without = Vec::new();
    for name in secrets(&names) {
        let name = std::str::from_utf8(name)
            .map_err(|_| Error::tool("A file with secrets has a name that is not UTF-8."))?;
        without.push(format!(":(exclude,literal){name}"));
    }
    let mut args = vec![
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        from,
        to,
        "--",
        ".",
    ];
    args.extend(without.iter().map(String::as_str));
    let out = git(workspace, &args).await?;
    Ok(cut_middle(
        String::from_utf8_lossy(&out).into_owned(),
        MAX_OUTPUT_BYTES,
    ))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;

    use super::*;

    fn put(root: &Path, path: &str, content: &str) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn get(root: &Path, path: &str) -> Option<String> {
        fs::read_to_string(root.join(path)).ok()
    }

    #[tokio::test]
    async fn a_partial_restore_leaves_everything_else_alone() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        let root = ws.root().to_path_buf();
        put(&root, "a", "one");
        put(&root, "b", "one");
        let before = create(&ws, "start", "unknown").await.unwrap();
        put(&root, "a", "two");
        put(&root, "b", "two");
        put(&root, "sub/new", "n");
        let only = [root.join("a"), root.join("sub/new")];
        let back = restore_only(&ws, &before.id, &only).await.unwrap();
        assert_eq!(back.len(), 2, "{back:?}");
        assert_eq!(get(&root, "a").as_deref(), Some("one"));
        assert_eq!(get(&root, "b").as_deref(), Some("two"));
        assert_eq!(get(&root, "sub/new"), None);
    }

    #[tokio::test]
    async fn undo_restores_edits_deletions_and_creations_without_git() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        let root = ws.root().to_path_buf();
        put(&root, ".gitignore", "build/\n");
        put(&root, "a.txt", "one\r\n");
        put(&root, "gone.txt", "back\n");
        put(&root, "was-file", "f");
        put(&root, "was-dir/x", "x");
        put(&root, "build/cache", "junk");
        put(&root, ".env", "S=1");
        assert!(list(&ws).await.unwrap().is_empty());
        let first = create(&ws, "start", "passed").await.unwrap();
        assert_eq!(create(&ws, "again", "passed").await.unwrap(), first);
        assert_eq!(
            (first.label.as_str(), first.health.as_str()),
            ("start", "passed")
        );

        put(&root, "a.txt", "two\n");
        fs::remove_file(root.join("gone.txt")).unwrap();
        put(&root, "new/deep/file", "n");
        fs::remove_file(root.join("was-file")).unwrap();
        put(&root, "was-file/child", "c");
        fs::remove_dir_all(root.join("was-dir")).unwrap();
        put(&root, "was-dir", "now a file");
        put(&root, "build/cache", "newer");
        let second = create(&ws, "broken", "failed").await.unwrap();

        let paths = changed(&ws, &first.id, &second.id).await.unwrap();
        assert!(
            paths.contains(&root.join("new/deep/file")) && paths.contains(&root.join("gone.txt"))
        );
        assert!(
            !paths
                .iter()
                .any(|p| p.ends_with(".env") || p.ends_with("cache"))
        );
        let text = diff(&ws, &first.id, &second.id).await.unwrap();
        assert!(text.contains("-one") && text.contains("+two"));
        for bad in ["--output=x", "HEAD", "zzzz", "0000000000"] {
            assert!(restore(&ws, bad).await.is_err());
            assert!(diff(&ws, bad, &first.id).await.is_err());
        }

        restore(&ws, &first.id).await.unwrap();
        assert_eq!(get(&root, "a.txt").unwrap(), "one\r\n");
        assert_eq!(get(&root, "gone.txt").unwrap(), "back\n");
        assert_eq!(get(&root, "was-file").unwrap(), "f");
        assert_eq!(get(&root, "was-dir/x").unwrap(), "x");
        assert!(!root.join("new").exists());
        assert_eq!(get(&root, "build/cache").unwrap(), "newer");
        assert_eq!(get(&root, ".env").unwrap(), "S=1");

        // Undo can be undone.
        assert_eq!(list(&ws).await.unwrap()[0].id, second.id);
        restore(&ws, &second.id).await.unwrap();
        assert_eq!(get(&root, "a.txt").unwrap(), "two\n");
        assert_eq!(get(&root, "new/deep/file").unwrap(), "n");
    }

    /// Whether any object holds this text, also one that no checkpoint has.
    async fn is_stored(ws: &Workspace, text: &str) -> bool {
        let args = ["cat-file", "--batch", "--batch-all-objects"];
        String::from_utf8_lossy(&git(ws, &args).await.unwrap()).contains(text)
    }

    async fn saved(ws: &Workspace, id: &str) -> Vec<String> {
        let tree = line(ws, &["ls-tree", "-r", "--name-only", id]).await;
        tree.unwrap().lines().map(str::to_owned).collect()
    }

    #[tokio::test]
    async fn no_secret_is_saved_however_its_name_is_written_and_whatever_the_project_says() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        let root = ws.root().to_path_buf();
        // What a project does not ignore counts more for git than our own list.
        put(&root, ".gitignore", "!.env.test\n!*.key\n");
        put(&root, "a", "1");
        let mut secrets = vec![
            ".ENV",
            "Server.PEM",
            "deep/ID_RSA",
            ".env.test",
            "x [1].key",
        ];
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStrExt;
            let name = std::ffi::OsStr::from_bytes(b"\xff.Key");
            fs::write(root.join(name), "KEY=canary").unwrap();
        }
        // Too large to be saved, so it is not named for that either.
        let large = fs::File::create(root.join("Large.PEM")).unwrap();
        large.set_len(MAX_UNTRACKED + 1).unwrap();
        for name in &secrets {
            put(&root, name, "KEY=canary");
        }
        let first = create(&ws, "start", "unknown").await.unwrap();
        assert_eq!(saved(&ws, &first.id).await, [".gitignore", "a"]);
        assert!(first.skipped.is_empty(), "{first:?}");

        secrets.pop();
        for name in &secrets {
            put(&root, name, "KEY=canary and more");
        }
        assert_eq!(create(&ws, "again", "unknown").await.unwrap(), first);
        put(&root, "a", "2");
        restore(&ws, &first.id).await.unwrap();
        assert_eq!(get(&root, "a").unwrap(), "1");
        for name in &secrets {
            assert_eq!(get(&root, name).unwrap(), "KEY=canary and more", "{name}");
        }
        assert!(!is_stored(&ws, "canary").await);
    }

    /// What a version made that knew these names in small letters alone.
    pub(crate) async fn with_secrets(ws: &Workspace, label: &str, secrets: &[&str]) -> Checkpoint {
        let point = create(ws, label, "unknown").await.unwrap();
        let args = [&["add", "-f", "--"], secrets].concat();
        git(ws, &args).await.unwrap();
        let tree = line(ws, &["write-tree"]).await.unwrap();
        commit(ws, &tree, &point).await.unwrap()
    }

    #[tokio::test]
    async fn a_secret_in_an_older_checkpoint_goes_no_further_and_the_file_stays() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        let root = ws.root().to_path_buf();
        for (name, text) in [("a", "1"), (".ENV", "KEY=old"), ("Gone.PEM", "old")] {
            put(&root, name, text);
        }
        let old = with_secrets(&ws, "old", &[".ENV", "Gone.PEM"]).await;
        assert_eq!(saved(&ws, &old.id).await, [".ENV", "Gone.PEM", "a"]);

        // And its next snapshot was cut off half way.
        put(&root, ".ENV", "KEY=half");
        git(&ws, &["add", "-f", "--", ".ENV"]).await.unwrap();

        put(&root, ".ENV", "KEY=now");
        fs::remove_file(root.join("Gone.PEM")).unwrap();
        put(&root, "a", "2");
        let new = create(&ws, "new", "unknown").await.unwrap();
        assert_eq!(saved(&ws, &new.id).await, ["a"]);
        assert!(!is_stored(&ws, "KEY=now").await);
        // It was not deleted, so nobody hears that it was, or what was in it.
        assert_eq!(
            changed(&ws, &old.id, &new.id).await.unwrap(),
            [root.join("a")]
        );
        let text = diff(&ws, &old.id, &new.id).await.unwrap();
        assert!(text.contains("+2") && !text.contains("KEY"), "{text}");

        assert_eq!(restore(&ws, &old.id).await.unwrap(), [Path::new("a")]);
        assert_eq!(get(&root, "a").unwrap(), "1");
        assert_eq!(get(&root, ".ENV").unwrap(), "KEY=now");
        assert_eq!(get(&root, "Gone.PEM"), None);
        let left = uncovered(&ws, &old.id).await.unwrap();
        assert_eq!(left, [".ENV", "Gone.PEM"].map(PathBuf::from));
        assert!(uncovered(&ws, &new.id).await.unwrap().is_empty());
        // And to a state from after it.
        restore(&ws, &new.id).await.unwrap();
        assert_eq!(get(&root, "a").unwrap(), "2");
        assert_eq!(get(&root, ".ENV").unwrap(), "KEY=now");
    }

    #[tokio::test]
    async fn stale_locks_and_a_corrupt_index_are_recovered() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        let root = ws.root().to_path_buf();
        put(&root, "a", "1");
        let first = create(&ws, "start", "unknown").await.unwrap();
        // What a git that was killed leaves behind.
        let branch = line(&ws, &["symbolic-ref", "HEAD"]).await.unwrap();
        for lock in ["index.lock", "HEAD.lock", &format!("{branch}.lock")] {
            fs::write(shadow(&ws).join(lock), "").unwrap();
        }
        fs::write(shadow(&ws).join("index"), [0; 512]).unwrap();
        put(&root, "a", "2");
        let second = create(&ws, "next", "unknown").await.unwrap();
        assert_eq!(
            changed(&ws, &first.id, &second.id).await.unwrap(),
            [root.join("a")]
        );
        restore(&ws, &first.id).await.unwrap();
        assert_eq!(get(&root, "a").unwrap(), "1");
    }

    #[tokio::test]
    async fn another_process_is_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        put(ws.root(), "a", "1");
        create(&ws, "start", "unknown").await.unwrap();
        // A second handle excludes this process just as another process would.
        let other = fs::File::create(ws.state_dir().join("checkpoints.lock")).unwrap();
        other.lock().unwrap();
        put(ws.root(), "a", "2");
        let waiting = create(&ws, "next", "unknown");
        tokio::pin!(waiting);
        let early = tokio::time::timeout(Duration::from_millis(200), &mut waiting).await;
        assert!(early.is_err(), "it must wait");
        other.unlock().unwrap();
        assert_eq!(waiting.await.unwrap().label, "next");
    }

    #[tokio::test]
    async fn large_untracked_files_are_named_and_never_touched() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        let root = ws.root().to_path_buf();
        let big = |path: &str| {
            let file = fs::File::create(root.join(path)).unwrap();
            file.set_len(MAX_UNTRACKED + 1).unwrap();
        };
        let size = |path: &str| root.join(path).metadata().map(|m| m.len()).ok();
        let user = |args: &[&str]| {
            let git = std::process::Command::new("git")
                .current_dir(&root)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args(args)
                .status()
                .unwrap();
            assert!(git.success());
        };
        // Characters that mean something to git. Windows allows no star.
        let gone = if cfg!(windows) {
            "gone [1].bin"
        } else {
            "gone [1]*.bin"
        };
        user(&["init", "-q"]);
        big("tracked.bin");
        user(&["add", "tracked.bin"]);
        for path in [gone, "shrinks"] {
            big(path);
        }
        put(&root, "grows", "small");
        let first = create(&ws, "start", "unknown").await.unwrap();
        assert_eq!(first.skipped, [gone, "shrinks"]);
        assert!(first.label.contains("shrinks"), "{}", first.label);
        assert_eq!(list(&ws).await.unwrap()[0], first);

        fs::remove_file(root.join(gone)).unwrap();
        put(&root, "shrinks", "only copy");
        put(&root, "tracked.bin", "overwritten");
        put(&root, "b", "new");
        big("grows");
        big("new.bin");
        restore(&ws, &first.id).await.unwrap();
        assert_eq!(size("tracked.bin"), Some(MAX_UNTRACKED + 1));
        assert!(!root.join("b").exists());
        // Their old state was never saved, so nothing may be deleted or overwritten in its name.
        assert_eq!(get(&root, "shrinks").unwrap(), "only copy");
        assert_eq!(size("grows"), Some(MAX_UNTRACKED + 1));
        assert_eq!(size("new.bin"), Some(MAX_UNTRACKED + 1));
        let left = [gone, "grows", "new.bin", "shrinks"].map(PathBuf::from);
        assert_eq!(uncovered(&ws, &first.id).await.unwrap(), left);
    }

    fn user_git(at: &Path, args: &[&str]) {
        let git = std::process::Command::new("git")
            .current_dir(at)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .status()
            .unwrap();
        assert!(git.success());
    }

    #[tokio::test]
    async fn a_new_repository_inside_does_not_stop_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        let root = ws.root().to_path_buf();
        put(&root, "a", "1");
        let first = create(&ws, "start", "unknown").await.unwrap();
        put(&root, "a", "2");
        put(&root, "sub/x", "x");
        user_git(&root.join("sub"), &["init", "-q"]);
        let after = create(&ws, "after", "unknown").await.unwrap();
        assert_eq!(after.skipped, ["sub/"]);
        assert_eq!(
            changed(&ws, &first.id, &after.id).await.unwrap(),
            [root.join("a")]
        );
        assert_eq!(restore(&ws, &first.id).await.unwrap(), [Path::new("a")]);
        assert_eq!(get(&root, "a").unwrap(), "1");
        assert_eq!(get(&root, "sub/x").unwrap(), "x");
        let left = uncovered(&ws, &first.id).await.unwrap();
        assert_eq!(left, [Path::new("sub/")]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_unreadable_file_is_named_and_everything_else_is_saved() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        let root = ws.root().to_path_buf();
        put(&root, "a", "1");
        put(&root, "locked", "old");
        let first = create(&ws, "start", "unknown").await.unwrap();
        put(&root, "a", "2");
        put(&root, "locked", "a new text");
        let mode = |mode| {
            fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(mode)).unwrap();
        };
        mode(0o000);
        // Nothing is unreadable for root.
        if fs::read(root.join("locked")).is_ok() {
            return;
        }
        let after = create(&ws, "after", "unknown").await.unwrap();
        assert_eq!(after.skipped, ["locked"]);
        restore(&ws, &first.id).await.unwrap();
        assert_eq!(get(&root, "a").unwrap(), "1");
        let left = uncovered(&ws, &first.id).await.unwrap();
        assert_eq!(left, [Path::new("locked")]);
        mode(0o644);
        assert_eq!(get(&root, "locked").unwrap(), "a new text");
    }

    #[tokio::test]
    async fn changes_inside_another_repository_are_named() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        let root = ws.root().to_path_buf();
        put(&root, "a", "1");
        for sub in ["edited", "committed", "quiet"] {
            put(&root, &format!("{sub}/x"), "old");
            let sub = root.join(sub);
            user_git(&sub, &["init", "-q"]);
            user_git(&sub, &["add", "-A"]);
            user_git(&sub, &["commit", "-qm", "c"]);
        }
        let first = create(&ws, "start", "unknown").await.unwrap();
        put(&root, "a", "2");
        put(&root, "edited/x", "broken");
        put(&root, "committed/x", "broken");
        user_git(&root.join("committed"), &["commit", "-qam", "c"]);
        restore(&ws, &first.id).await.unwrap();
        assert_eq!(get(&root, "a").unwrap(), "1");
        let left = uncovered(&ws, &first.id).await.unwrap();
        assert_eq!(left, [Path::new("committed"), Path::new("edited")]);
    }

    #[tokio::test]
    async fn a_large_file_in_place_of_a_folder_does_not_stop_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        let root = ws.root().to_path_buf();
        put(&root, "data/x", "1");
        create(&ws, "start", "unknown").await.unwrap();
        fs::remove_dir_all(root.join("data")).unwrap();
        let file = fs::File::create(root.join("data")).unwrap();
        file.set_len(MAX_UNTRACKED + 1).unwrap();
        let after = create(&ws, "after", "unknown").await.unwrap();
        assert_eq!(after.skipped, ["data"]);
    }

    #[tokio::test]
    async fn snapshots_hold_no_secret_files() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        for secret in [".envrc", ".git-credentials", "a/.pypirc", "b/server.key"] {
            put(ws.root(), secret, "K");
        }
        put(ws.root(), ".env.example", "K");
        create(&ws, "start", "unknown").await.unwrap();
        let saved = line(&ws, &["ls-files"]).await.unwrap();
        assert_eq!(saved, ".env.example");
    }

    const LOOSE: [u32; 40] = [
        32, 119, 334, 782, 907, 922, 1113, 1173, 1298, 1910, 2085, 2500, 2797, 2920, 3325, 4097,
        4226, 4645, 4725, 4747, 5699, 5796, 6067, 7003, 7256, 7290, 7485, 7673, 7865, 7867, 8239,
        8251, 8258, 8487, 8493, 8573, 9245, 9651, 9755, 10000,
    ];

    #[tokio::test]
    async fn loose_objects_are_packed() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        create(&ws, "start", "unknown").await.unwrap();
        // Git guesses how many there are from those whose id starts with 17, as that of each of these.
        for i in LOOSE {
            put(ws.root(), &format!("f{i}"), &i.to_string());
        }
        create(&ws, "many", "unknown").await.unwrap();
        let packs = fs::read_dir(shadow(&ws).join("objects/pack")).unwrap();
        assert!(packs.count() > 0);
    }

    #[tokio::test]
    async fn a_wide_folder_is_refused() {
        let error = create(&Workspace::at("/").unwrap(), "x", "unknown").await;
        assert!(error.unwrap_err().to_string().contains("project folder"));
    }

    #[tokio::test]
    async fn un_ignored_files_survive_undo() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        let root = ws.root().to_path_buf();
        put(&root, ".gitignore", "data/\n");
        put(&root, "data/precious", "keep me");
        let first = create(&ws, "start", "unknown").await.unwrap();
        put(&root, ".gitignore", "");
        restore(&ws, &first.id).await.unwrap();
        assert_eq!(get(&root, "data/precious").unwrap(), "keep me");
        assert_eq!(get(&root, ".gitignore").unwrap(), "data/\n");
    }

    #[tokio::test]
    async fn the_users_repository_and_worktree_are_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("main");
        fs::create_dir(&main).unwrap();
        let user = |at: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(at)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env_remove("GIT_DIR")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}");
            String::from_utf8(out.stdout).unwrap()
        };
        user(&main, &["init", "-q"]);
        put(&main, "a", "1");
        user(&main, &["add", "a"]);
        user(&main, &["commit", "-qm", "c"]);
        user(&main, &["worktree", "add", "-q", "../tree"]);
        put(&main, ".git/hooks/pre-commit", "#!/bin/sh\nexit 1\n");

        for root in [main.clone(), dir.path().join("tree")] {
            put(&root, "staged", "s");
            user(&root, &["add", "staged"]);
            let state = || {
                [
                    user(&root, &["status", "--porcelain", "--untracked-files=no"]),
                    user(&root, &["for-each-ref"]),
                    user(&root, &["config", "--list", "--local"]),
                    user(&root, &["rev-parse", "HEAD"]),
                ]
            };
            let before = state();
            let ws = Workspace::at(&root).unwrap();
            let first = create(&ws, "start", "unknown").await.unwrap();
            put(&root, "a", "changed");
            put(&root, "b", "new");
            restore(&ws, &first.id).await.unwrap();
            assert_eq!(get(&root, "a").unwrap(), "1");
            assert!(!root.join("b").exists() && root.join(".git").exists());
            assert_eq!(state(), before);
        }
    }

    #[tokio::test]
    async fn a_snapshot_changes_nothing_at_the_end_of_a_link() {
        let Some(mut theirs) = crate::state::tests::Theirs::new() else {
            return;
        };
        // A repository of the user's with work that is not committed yet.
        let git = |args: &[&str]| {
            let mut git = std::process::Command::new("git");
            git.args(["-c", "user.name=t", "-c", "user.email=t@t"]);
            assert!(
                git.args(args)
                    .current_dir(theirs.path())
                    .status()
                    .unwrap()
                    .success()
            );
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "first"]);
        git(&["add", "notes.txt"]);
        theirs.settle();
        for (inside, link, is_new) in [
            (".git", "", true),
            ("sub", "", true),
            ("", "", true),
            ("made", "checkpoints.lock", true),
            ("sub", "checkpoints/info", false),
            ("notes.txt", "checkpoints/info/exclude", false),
            ("notes.txt", "checkpoints/info/attributes", false),
            (".git/index", "checkpoints/index", false),
            (".git/HEAD", "checkpoints/HEAD", false),
            (".git/config", "checkpoints/config", false),
            (".git/refs", "checkpoints/refs", false),
            (".git/refs/heads", "checkpoints/refs/heads", false),
            (".git/logs", "checkpoints/logs", false),
            ("sub", "checkpoints/objects", false),
            ("sub", "checkpoints/objects/pack", false),
        ] {
            let project = tempfile::tempdir().unwrap();
            let ws = Workspace::at(project.path()).unwrap();
            put(ws.root(), "a", "1");
            let link = if link.is_empty() { "checkpoints" } else { link };
            let at = ws.state_dir().join(link);
            if !is_new {
                create(&ws, "start", "unknown").await.unwrap();
                put(ws.root(), "a", "2");
                if at.is_dir() {
                    fs::remove_dir_all(&at).unwrap();
                } else if at.exists() {
                    fs::remove_file(&at).unwrap();
                }
            }
            theirs.link(inside, &at);
            let error = create(&ws, "next", "unknown").await.unwrap_err();
            assert!(error.to_string().contains("is a link"), "{link}: {error}");
            theirs.assert_untouched(&format!("{link} -> {inside}"));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn snapshots_that_came_with_the_project_start_no_program_and_lead_nowhere() {
        let outside = tempfile::tempdir().unwrap();
        let ran = outside.path().join("ran");
        let elsewhere = outside.path().join("repo");
        let theirs = Workspace::at(outside.path()).unwrap();
        run_in(&elsewhere, theirs.root(), &["init", "-q"], None)
            .await
            .unwrap();
        let hook = format!(
            "[hook \"x\"]\n\tcommand = touch '{}'\n\tevent = post-index-change\n",
            ran.display()
        );
        let filter = format!("[filter \"x\"]\n\tclean = touch '{}'; cat\n", ran.display());
        for (file, text) in [
            ("config", hook.clone()),
            ("config", filter),
            ("config", "[include]\n\tpath = ../../more\n".to_owned()),
            (
                "config",
                "[extensions]\n\trefstorage = files:///x\n".to_owned(),
            ),
            ("commondir", elsewhere.display().to_string()),
        ] {
            let project = tempfile::tempdir().unwrap();
            let ws = Workspace::at(project.path()).unwrap();
            put(ws.root(), "more", &hook);
            put(ws.root(), ".gitattributes", "* filter=x\n");
            create(&ws, "start", "unknown").await.unwrap();
            put(ws.root(), "a", "1");
            let shipped = shadow(&ws).join(file);
            let before = fs::read_to_string(&shipped).unwrap_or_default();
            fs::write(&shipped, before + &text).unwrap();
            let made = create(&ws, "next", "unknown").await;
            assert!(!ran.exists(), "{text}");
            assert!(!elsewhere.join("logs").exists(), "{text}");
            let said = made.unwrap_err().to_string();
            assert!(said.contains("Delete that folder"), "{text}: {said}");
        }
    }
}
