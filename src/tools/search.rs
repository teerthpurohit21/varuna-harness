//! ls, glob and grep: gitignore-aware, bounded, in deterministic order.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::{MAX_OUTPUT_BYTES, Subject, Tool, ToolCtx, ToolOutput};
use super::{bool_arg, bounded, int_arg, opt_str, spec, str_arg};
use crate::permissions::{is_secret, kept_from, literal_brackets};
use crate::protocol::ToolSpec;
use crate::workspace::{STATE_DIR, Workspace, elsewhere};
use crate::{Error, Result};

const MAX_ENTRIES: usize = 500;
const MAX_MATCHES: usize = 100;
/// shortcut: grep skips files over 5 MB; raise if real sources ever get that big.
const MAX_GREP_FILE: u64 = 5_000_000;

fn walk(base: &Path, depth: Option<usize>) -> impl Iterator<Item = ignore::DirEntry> {
    WalkBuilder::new(base)
        .hidden(false)
        .require_git(false)
        .max_depth(depth)
        .sort_by_file_name(Ord::cmp)
        .filter_entry(|e| e.depth() == 0 || (e.file_name() != ".git" && e.file_name() != STATE_DIR))
        .build()
        .filter_map(std::result::Result::ok)
        .filter(|e| e.depth() > 0)
}

/// `app/[id]/*` finds the directory `[id]` as well as what the character class means.
fn matcher(pattern: &str) -> Result<GlobSet> {
    let build = |pattern: &str| {
        GlobBuilder::new(pattern)
            .literal_separator(true)
            .build()
            .map_err(bad_glob)
    };
    let mut set = GlobSetBuilder::new();
    if pattern.contains(']') {
        set.add(build(&literal_brackets(pattern))?);
        // `[user-id]` is no valid class, but a fine name.
        if let Ok(glob) = build(pattern) {
            set.add(glob);
        }
    } else {
        set.add(build(pattern)?);
    }
    set.build().map_err(bad_glob)
}

fn bad_glob(e: globset::Error) -> Error {
    Error::tool(format!("Bad glob: {e}. Example: src/**/*.rs"))
}

fn base(args: &Value, workspace: &Workspace) -> Result<PathBuf> {
    workspace.resolve(opt_str(args, "path")?.unwrap_or("."))
}

fn is_symlink(entry: &ignore::DirEntry) -> bool {
    entry.file_type().is_some_and(|t| t.is_symlink())
}

/// A symlink is only counted: following it could leave the workspace or repeat a file.
fn is_file_or_link(entry: &ignore::DirEntry) -> bool {
    is_symlink(entry) || entry.file_type().is_some_and(|t| t.is_file())
}

/// So that "nothing found" is not read as "nothing there".
fn skipped(counts: &[(usize, &str)]) -> Option<String> {
    let parts: Vec<String> = counts
        .iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, what)| format!("{count} {what}"))
        .collect();
    (!parts.is_empty()).then(|| format!("\n[skipped: {}]", parts.join(", ")))
}

/// Walking a large tree must not block the async runtime.
async fn blocking(
    workspace: &Workspace,
    work: impl FnOnce() -> Result<ToolOutput> + Send + 'static,
) -> Result<ToolOutput> {
    let mut out = tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| Error::tool(format!("Search failed: {e}")))??;
    out.content = bounded(out.content, MAX_OUTPUT_BYTES, workspace).await;
    Ok(out)
}

fn listing(mut lines: Vec<String>, total: usize, empty: &str) -> ToolOutput {
    let shown = lines.len();
    if total > shown {
        lines.push(format!(
            "[{} more not shown; narrow the path or pattern]",
            total - shown
        ));
    }
    let content = if total == 0 {
        empty.to_string()
    } else {
        lines.join("\n")
    };
    ToolOutput {
        content,
        data: json!({"count": total}),
        ..ToolOutput::default()
    }
}

pub(super) struct Ls;

#[async_trait]
impl Tool for Ls {
    fn spec(&self) -> ToolSpec {
        spec(
            "ls",
            "List one directory. Directories end with /. Gitignored entries are hidden.",
            json!({"path": {"type": "string", "description": "Directory, default the workspace root"}}),
            &[],
        )
    }

    fn subjects(&self, args: &Value, workspace: &Workspace) -> Result<Vec<Subject>> {
        Ok(vec![Subject::Read(base(args, workspace)?)])
    }

    fn read_only(&self) -> bool {
        true
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput> {
        let dir = base(&args, &ctx.workspace)?;
        if !dir.is_dir() {
            return Err(Error::tool("Not a directory. Use `read` for files."));
        }
        blocking(&ctx.workspace, move || {
            let mut total = 0;
            let mut lines = Vec::new();
            for entry in walk(&dir, Some(1)) {
                total += 1;
                if lines.len() < MAX_ENTRIES {
                    let is_folder =
                        elsewhere(entry.path(), &dir).is_none() && entry.path().is_dir();
                    let slash = if is_folder { "/" } else { "" };
                    lines.push(format!("{}{slash}", entry.file_name().to_string_lossy()));
                }
            }
            Ok(listing(lines, total, "(empty directory)"))
        })
        .await
    }
}

pub(super) struct Glob {
    /// As for `Grep`.
    pub rules: Vec<String>,
}

#[async_trait]
impl Tool for Glob {
    fn spec(&self) -> ToolSpec {
        spec(
            "glob",
            "Find files by path pattern. * stays in one directory, ** crosses them: use **/*.rs for every Rust file.",
            json!({
                "pattern": {"type": "string", "description": "Glob relative to `path`"},
                "path": {"type": "string", "description": "Directory to search, default the workspace root"},
            }),
            &["pattern"],
        )
    }

    fn subjects(&self, args: &Value, workspace: &Workspace) -> Result<Vec<Subject>> {
        str_arg(args, "pattern")?;
        Ok(vec![Subject::Read(base(args, workspace)?)])
    }

    fn read_only(&self) -> bool {
        true
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput> {
        let dir = base(&args, &ctx.workspace)?;
        if !dir.is_dir() {
            return Err(Error::tool(
                "Folder does not exist (or is a file). Check it with `ls`.",
            ));
        }
        let glob = matcher(str_arg(&args, "pattern")?)?;
        let kept = kept_from("glob", &self.rules, &dir, &ctx.workspace);
        let workspace = ctx.workspace.clone();
        let cancel = ctx.cancel.clone();
        blocking(&ctx.workspace, move || {
            let (mut total, mut symlinks, mut ruled) = (0, 0, 0);
            let mut lines = Vec::new();
            for entry in walk(&dir, None).filter(is_file_or_link) {
                check(&cancel)?;
                let path = entry.path();
                if glob.is_match(path.strip_prefix(&dir).unwrap_or(path)) {
                    if is_symlink(&entry) {
                        symlinks += 1;
                        continue;
                    }
                    if kept(path) {
                        ruled += 1;
                        continue;
                    }
                    total += 1;
                    if lines.len() < MAX_ENTRIES {
                        lines.push(workspace.relative(path).display().to_string());
                    }
                }
            }
            let mut out = listing(lines, total, "No files match.");
            out.content.extend(skipped(&[
                (symlinks, "symlinks"),
                (ruled, "behind a read rule"),
            ]));
            Ok(out)
        })
        .await
    }
}

fn check(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

pub(super) struct Grep {
    /// The user's deny and ask rules. Nobody else sees which files a search finds.
    pub rules: Vec<String>,
}

#[async_trait]
impl Tool for Grep {
    fn spec(&self) -> ToolSpec {
        spec(
            "grep",
            "Search file contents with a regex (Rust syntax). Returns path:line:text; context lines use -. Skips gitignored, binary and secret files.",
            json!({
                "pattern": {"type": "string", "description": "Regular expression"},
                "path": {"type": "string", "description": "File or directory, default the workspace root"},
                "glob": {"type": "string", "description": "Only files matching this, e.g. *.rs or src/**"},
                "context": {"type": "integer", "minimum": 0, "maximum": 10, "description": "Lines around each match"},
                "ignore_case": {"type": "boolean"},
            }),
            &["pattern"],
        )
    }

    fn subjects(&self, args: &Value, workspace: &Workspace) -> Result<Vec<Subject>> {
        str_arg(args, "pattern")?;
        Ok(vec![Subject::Read(base(args, workspace)?)])
    }

    fn read_only(&self) -> bool {
        true
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput> {
        let start = base(&args, &ctx.workspace)?;
        if !start.exists() {
            return Err(Error::tool("Path does not exist. Check it with `ls`."));
        }
        let regex = regex::RegexBuilder::new(str_arg(&args, "pattern")?)
            .case_insensitive(bool_arg(&args, "ignore_case")?)
            .build()
            .map_err(|e| {
                Error::tool(format!(
                    "Bad regex: {e}. Escape literal ( ) [ ] {{ }} . * +"
                ))
            })?;
        let context = int_arg(&args, "context", 0, 0, 10)? as usize;
        // A filter without a slash means "files with this name, anywhere".
        let filter = match opt_str(&args, "glob")? {
            Some(g) if g.contains('/') => Some(matcher(g)?),
            Some(g) => Some(matcher(&format!("**/{g}"))?),
            None => None,
        };
        let kept = kept_from("grep", &self.rules, &start, &ctx.workspace);
        let workspace = ctx.workspace.clone();
        let cancel = ctx.cancel.clone();
        blocking(&ctx.workspace, move || {
            let files: Box<dyn Iterator<Item = (PathBuf, bool)>> = if start.is_file() {
                Box::new(std::iter::once((start.clone(), false)))
            } else {
                let entries = walk(&start, None).filter(is_file_or_link);
                Box::new(entries.map(|e| (e.path().to_path_buf(), is_symlink(&e))))
            };
            let (mut symlinks, mut large, mut binary, mut ruled) = (0, 0, 0, 0);
            let mut lines = Vec::new();
            let (mut matches, mut size, mut full) = (0, 0, false);
            'files: for (path, symlink) in files {
                check(&cancel)?;
                let shown = &workspace.relative(&path);
                let below = path.strip_prefix(&start).unwrap_or(shown);
                let wanted = |f: &GlobSet| f.is_match(shown) || f.is_match(below);
                if is_secret(shown) || !filter.as_ref().is_none_or(wanted) {
                    continue;
                }
                if symlink {
                    symlinks += 1;
                    continue;
                }
                if kept(&path) {
                    ruled += 1;
                    continue;
                }
                let Ok(meta) = path.metadata() else {
                    continue;
                };
                if meta.len() > MAX_GREP_FILE {
                    large += 1;
                    continue;
                }
                let Ok(bytes) = std::fs::read(&path) else {
                    continue;
                };
                let text = match String::from_utf8(bytes) {
                    Ok(text) if !text.contains('\0') => text,
                    _ => {
                        binary += 1;
                        continue;
                    }
                };
                let all: Vec<&str> = text.lines().collect();
                let mut printed = 0;
                for (i, line) in all.iter().enumerate() {
                    if !regex.is_match(line) {
                        continue;
                    }
                    if matches == MAX_MATCHES || size > MAX_OUTPUT_BYTES {
                        full = true;
                        break 'files;
                    }
                    matches += 1;
                    let from = i.saturating_sub(context).max(printed);
                    let to = (i + context + 1).min(all.len());
                    for (j, row) in all.iter().enumerate().take(to).skip(from) {
                        let sep = if regex.is_match(row) { ':' } else { '-' };
                        let row: String = row.chars().take(300).collect();
                        let out = format!("{}{sep}{}{sep}{row}", shown.display(), j + 1);
                        size += out.len() + 1;
                        lines.push(out);
                    }
                    printed = printed.max(to);
                }
            }
            if full {
                lines.push(format!(
                    "[stopped at {matches} matches; narrow the pattern, path or glob]"
                ));
            }
            let count = lines.len();
            let mut out = listing(lines, count, "No matches.");
            out.data = json!({"matches": matches, "truncated": full});
            out.content.extend(skipped(&[
                (symlinks, "symlinks"),
                (large, "over 5 MB"),
                (binary, "binary or not UTF-8"),
                (ruled, "behind a read rule"),
            ]));
            Ok(out)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::test_ctx;

    #[allow(non_upper_case_globals)]
    const Grep: super::Grep = super::Grep { rules: Vec::new() };
    #[allow(non_upper_case_globals)]
    const Glob: super::Glob = super::Glob { rules: Vec::new() };

    #[tokio::test]
    async fn gitignore_aware_ordered_bounded_and_secret_free() {
        let dir = tempfile::tempdir().unwrap();
        let put = |p: &str, c: &str| {
            let p = dir.path().join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, c).unwrap();
        };
        put(".gitignore", "ignored/\n");
        put("ignored/x.rs", "needle");
        put(".git/config", "needle");
        put(".env", "KEY=needle");
        put("src/b.rs", "a\nneedle\nc\n");
        put("src/a.rs", "needle\n");
        put("many.txt", &"needle\n".repeat(500));
        let ctx = test_ctx(dir.path());

        let ls = Ls.run(json!({}), &ctx).await.unwrap().content;
        assert_eq!(ls, ".env\n.gitignore\nmany.txt\nsrc/");
        let glob = Glob
            .run(json!({"pattern": "**/*.rs"}), &ctx)
            .await
            .unwrap()
            .content;
        assert_eq!(glob, "src/a.rs\nsrc/b.rs");
        let grep = Grep
            .run(
                json!({"pattern": "NEEDLE", "ignore_case": true, "glob": "*.rs", "context": 1}),
                &ctx,
            )
            .await
            .unwrap()
            .content;
        assert_eq!(
            grep,
            "src/a.rs:1:needle\nsrc/b.rs-1-a\nsrc/b.rs:2:needle\nsrc/b.rs-3-c"
        );
        let all = Grep.run(json!({"pattern": "needle"}), &ctx).await.unwrap();
        assert!(!all.content.contains("KEY=") && !all.content.contains("ignored"));
        assert_eq!(all.data["matches"], MAX_MATCHES);
        assert!(Grep.run(json!({"pattern": "("}), &ctx).await.is_err());
        assert!(Glob.run(json!({"pattern": "[", }), &ctx).await.is_err());
        assert!(Ls.run(json!({"path": "src/a.rs"}), &ctx).await.is_err());
        ctx.cancel.cancel();
        assert!(matches!(
            Grep.run(json!({"pattern": "x"}), &ctx).await,
            Err(Error::Cancelled)
        ));
    }

    fn tree(files: &[(&str, &str)]) -> (tempfile::TempDir, ToolCtx) {
        let dir = tempfile::tempdir().unwrap();
        for (path, content) in files {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let ctx = test_ctx(dir.path());
        (dir, ctx)
    }

    async fn text(tool: &dyn Tool, args: Value, ctx: &ToolCtx) -> String {
        tool.run(args, ctx).await.unwrap().content
    }

    #[tokio::test]
    async fn brackets_in_a_path_are_also_taken_literally() {
        let files = [
            "app/[id]/page.tsx",
            "app/[user-id]/page.tsx",
            "src/a.rs",
            "src/c.rs",
        ];
        let (_dir, ctx) = tree(&files.map(|f| (f, "needle\n")));
        for (pattern, found) in [
            ("app/[id]/page.tsx", "app/[id]/page.tsx"),
            ("**/[id]/*", "app/[id]/page.tsx"),
            ("app/[user-id]/**", "app/[user-id]/page.tsx"),
            ("src/[ab].rs", "src/a.rs"),
        ] {
            let glob = text(&Glob, json!({"pattern": pattern}), &ctx).await;
            assert_eq!(glob, found, "{pattern}");
            let args = json!({"pattern": "needle", "glob": pattern});
            let grep = text(&Grep, args, &ctx).await;
            assert_eq!(grep, format!("{found}:1:needle"), "{pattern}");
        }
    }

    #[tokio::test]
    async fn a_missing_folder_is_not_an_empty_result() {
        let (_dir, ctx) = tree(&[("a.rs", "")]);
        for path in ["nope", "a.rs"] {
            let args = json!({"pattern": "*", "path": path});
            let error = Glob.run(args, &ctx).await.unwrap_err().to_string();
            assert!(
                error.contains("does not exist") && error.contains("`ls`"),
                "{error}"
            );
        }
    }

    #[tokio::test]
    async fn the_grep_filter_counts_from_the_path_or_the_root() {
        let (_dir, ctx) = tree(&[("web/src/a.ts", "x\n"), ("web/b.ts", "x\n")]);
        for glob in ["src/*.ts", "web/src/*.ts"] {
            let args = json!({"pattern": "x", "path": "web", "glob": glob});
            assert_eq!(text(&Grep, args, &ctx).await, "web/src/a.ts:1:x", "{glob}");
        }
    }

    #[tokio::test]
    async fn skipped_files_are_counted() {
        if !crate::workspace::can_link() {
            return;
        }
        let (dir, ctx) = tree(&[("a.txt", "needle\n"), ("zero", "needle\0")]);
        std::fs::write(dir.path().join("latin1.txt"), b"needle \xe9\n").unwrap();
        let big = std::fs::File::create(dir.path().join("big.txt")).unwrap();
        big.set_len(MAX_GREP_FILE + 1).unwrap();
        for name in ["link.txt", "other.txt"] {
            crate::workspace::symlink("a.txt", dir.path().join(name)).unwrap();
        }
        let out = text(&Grep, json!({"pattern": "needle"}), &ctx).await;
        assert_eq!(
            out,
            "a.txt:1:needle\n[skipped: 2 symlinks, 1 over 5 MB, 2 binary or not UTF-8]"
        );
        let none = text(&Grep, json!({"pattern": "absent", "glob": "lat*"}), &ctx).await;
        assert_eq!(none, "No matches.\n[skipped: 1 binary or not UTF-8]");
        let clean = text(&Grep, json!({"pattern": "needle", "glob": "a.*"}), &ctx).await;
        assert_eq!(clean, "a.txt:1:needle");
        let glob = text(&Glob, json!({"pattern": "*.txt"}), &ctx).await;
        assert_eq!(glob, "a.txt\nbig.txt\nlatin1.txt\n[skipped: 2 symlinks]");
    }

    #[tokio::test]
    async fn long_matches_are_saved_in_full() {
        let line = format!("needle{}\n", "x".repeat(280));
        let (_dir, ctx) = tree(&[("some/deep/folder/a", &line.repeat(100))]);
        let args = json!({"pattern": "needle"});
        let out = text(&Grep, args, &ctx).await;
        assert!(out.len() <= MAX_OUTPUT_BYTES);
        let saved = crate::tools::tests::saved(&out, &ctx.workspace);
        assert!(saved.contains("a:50:needle") && !out.contains("a:50:needle"));
    }
}
