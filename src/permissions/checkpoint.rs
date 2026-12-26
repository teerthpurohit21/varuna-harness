//! Undo. Snapshots the workspace into a shadow git repo under `.varuna/`, never the user's own refs or index.
//!
//! shortcut: nested repositories are recorded as links, so their files are not restored.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::Mutex;

use crate::tools::{MAX_OUTPUT_BYTES, cut_middle};
use crate::workspace::Workspace;
use crate::{Error, Result};

/// Git allows one writer per index.
static LOCK: Mutex<()> = Mutex::const_new(());

const GIT_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_GIT_OUTPUT: u64 = 20_000_000;
const HEALTH: &str = "Varuna-Health: ";
const GITLINK: &str = "160000";
/// Never snapshot credentials or Varuna's own state.
const EXCLUDE: &str = ".varuna/\n.env\n.env.*\n!.env.example\n!.env.sample\n!.env.template\n*.pem\n*.p12\n*.pfx\nid_rsa\nid_ed25519\n.netrc\ncredentials.json\n.credentials.json\n";
/// Store bytes exactly: no line-ending conversion or filters.
const ATTRIBUTES: &str = "* -text -eol -ident -filter -working-tree-encoding\n";

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Checkpoint {
    /// Shadow commit id.
    pub id: String,
    pub label: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// Verification state when taken: "passed", "failed" or "unknown". Only "passed" is healthy.
    pub health: String,
}

fn shadow(workspace: &Workspace) -> PathBuf {
    workspace.state_dir().join("checkpoints")
}

struct Output {
    code: Option<i32>,
    stdout: Vec<u8>,
}

async fn run(workspace: &Workspace, args: &[&str], input: Option<&[u8]>) -> Result<Output> {
    let dir = shadow(workspace);
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    command
        .env("GIT_DIR", &dir)
        .env("GIT_WORK_TREE", workspace.root())
        .env("GIT_INDEX_FILE", dir.join("index"))
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .current_dir(workspace.root())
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
        ])
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn().map_err(|e| {
        Error::tool(format!(
            "Cannot run git ({e}). Install git to use checkpoints."
        ))
    })?;
    let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let work = async {
        let feed = async {
            if let (Some(mut pipe), Some(input)) = (stdin, input) {
                // git reports its own failure if it stops reading early.
                let _ = pipe.write_all(input).await;
            }
        };
        let read = |pipe: Option<Box<dyn tokio::io::AsyncRead + Unpin + Send>>, cap: u64| async move {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                (&mut pipe).take(cap).read_to_end(&mut bytes).await?;
                // Drain the rest so git can exit.
                tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await?;
            }
            Ok::<_, std::io::Error>(bytes)
        };
        let (_, out, err) = tokio::join!(
            feed,
            read(stdout.map(|p| Box::new(p) as _), MAX_GIT_OUTPUT),
            read(stderr.map(|p| Box::new(p) as _), 4_000),
        );
        let status = child.wait().await?;
        Ok::<_, Error>((status, out?, err?))
    };
    let (status, stdout, stderr) = tokio::time::timeout(GIT_TIMEOUT, work)
        .await
        .map_err(|_| Error::tool("git timed out while checkpointing."))??;
    // check-ignore and rev-parse use 1 for "no".
    if !matches!(status.code(), Some(0 | 1)) {
        return Err(Error::tool(format!(
            "Checkpoint git {} failed: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&stderr).trim()
        )));
    }
    Ok(Output {
        code: status.code(),
        stdout,
    })
}

async fn git(workspace: &Workspace, args: &[&str]) -> Result<Vec<u8>> {
    let output = run(workspace, args, None).await?;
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

async fn init(workspace: &Workspace) -> Result<()> {
    let dir = shadow(workspace);
    if !dir.join("HEAD").exists() {
        std::fs::create_dir_all(&dir)?;
        git(workspace, &["init", "-q"]).await?;
    }
    std::fs::create_dir_all(dir.join("info"))?;
    std::fs::write(dir.join("info/exclude"), EXCLUDE)?;
    std::fs::write(dir.join("info/attributes"), ATTRIBUTES)?;
    Ok(())
}

/// The tree of the workspace as it is now.
async fn snapshot(workspace: &Workspace) -> Result<String> {
    git(workspace, &["add", "-A"]).await?;
    line(workspace, &["write-tree"]).await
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
            let (label, health) = f[2]
                .trim_end()
                .rsplit_once(HEALTH)
                .unwrap_or((f[2], "unknown"));
            Checkpoint {
                id: f[0].to_string(),
                label: label.trim_end().to_string(),
                created_at: f[1]
                    .parse()
                    .ok()
                    .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
                    .unwrap_or_default(),
                health: health.to_string(),
            }
        })
        .collect())
}

/// Cheap when nothing changed: returns the latest checkpoint instead of a new one.
pub async fn create(workspace: &Workspace, label: &str, health: &str) -> Result<Checkpoint> {
    let _guard = LOCK.lock().await;
    init(workspace).await?;
    let tree = snapshot(workspace).await?;
    let parent = has_head(workspace).await?;
    if parent
        && line(workspace, &["rev-parse", "HEAD^{tree}"]).await? == tree
        && let Some(latest) = log(workspace, &["-1", "HEAD"]).await?.pop()
        && (health == latest.health || health == "unknown")
    {
        return Ok(latest);
    }
    let message = format!("{}\n\n{HEALTH}{health}", label.replace('\0', " "));
    let mut args = vec!["commit-tree", &tree, "-m", &message];
    if parent {
        args.extend(["-p", "HEAD"]);
    }
    let id = line(workspace, &args).await?;
    git(workspace, &["update-ref", "HEAD", &id]).await?;
    log(workspace, &["-1", &id])
        .await?
        .pop()
        .ok_or_else(|| Error::tool("The new checkpoint could not be read back."))
}

/// Newest first.
pub async fn list(workspace: &Workspace) -> Result<Vec<Checkpoint>> {
    if !shadow(workspace).join("HEAD").exists() {
        return Ok(Vec::new());
    }
    let _guard = LOCK.lock().await;
    if !has_head(workspace).await? {
        return Ok(Vec::new());
    }
    log(workspace, &["HEAD"]).await
}

/// Ids reach git as arguments, so only hex gets through.
async fn verify_id(workspace: &Workspace, id: &str) -> Result<()> {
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

struct Change {
    path: String,
    /// Absent in the destination.
    deleted: bool,
}

async fn changes(workspace: &Workspace, from: &str, to: &str) -> Result<Vec<Change>> {
    let out = git(
        workspace,
        &["diff", "--raw", "-z", "--no-renames", from, to],
    )
    .await?;
    let mut fields = out.split(|b| *b == 0);
    let mut changes = Vec::new();
    while let (Some(meta), Some(path)) = (fields.next(), fields.next()) {
        let meta = String::from_utf8_lossy(meta);
        let mut parts = meta.trim_start_matches(':').split(' ');
        let (old, new) = (parts.next(), parts.next());
        let deleted = meta.ends_with('D');
        if (deleted && old == Some(GITLINK)) || new == Some(GITLINK) {
            continue;
        }
        // shortcut: a non-UTF-8 file name fails the restore instead of being mangled.
        let path = String::from_utf8(path.to_vec())
            .map_err(|_| Error::tool("A file name is not UTF-8; restore it with git by hand."))?;
        changes.push(Change { path, deleted });
    }
    Ok(changes)
}

fn nul_list<'a>(paths: impl IntoIterator<Item = &'a String>) -> Vec<u8> {
    paths
        .into_iter()
        .flat_map(|p| p.bytes().chain([0]))
        .collect()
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
pub async fn restore(workspace: &Workspace, id: &str) -> Result<Vec<PathBuf>> {
    verify_id(workspace, id).await?;
    let current = create(workspace, "before undo", "unknown").await?;
    let _guard = LOCK.lock().await;
    let changes = changes(workspace, &current.id, id).await?;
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
    let mut kept = HashSet::new();
    if !created.is_empty() {
        let input = nul_list(created.iter().copied());
        let out = run(
            workspace,
            &["check-ignore", "--no-index", "-z", "--stdin"],
            Some(&input),
        )
        .await?
        .stdout;
        kept.extend(
            out.split(|b| *b == 0)
                .filter(|p| !p.is_empty())
                .map(|p| String::from_utf8_lossy(p).into_owned()),
        );
    }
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
        let input = nul_list(&kept);
        let args = [
            "--literal-pathspecs",
            "rm",
            "--cached",
            "-q",
            "--ignore-unmatch",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ];
        run(workspace, &args, Some(&input)).await?;
    }
    let now = snapshot(workspace).await?;
    let wrong = self::changes(workspace, id, &now).await?;
    if let Some(first) = wrong.iter().find(|c| !kept.contains(&c.path)) {
        return Err(Error::tool(format!(
            "Undo did not fully restore the checkpoint ({} paths differ, first {}).",
            wrong.len(),
            first.path
        )));
    }
    Ok(changed)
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
    let args = [
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        from,
        to,
    ];
    let out = git(workspace, &args).await?;
    Ok(cut_middle(
        String::from_utf8_lossy(&out).into_owned(),
        MAX_OUTPUT_BYTES,
    ))
}

#[cfg(test)]
mod tests {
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
}
