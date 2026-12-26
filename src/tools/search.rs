//! ls, glob and grep: gitignore-aware, bounded, in deterministic order.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use globset::{GlobBuilder, GlobMatcher};
use ignore::WalkBuilder;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::{MAX_OUTPUT_BYTES, Subject, Tool, ToolCtx, ToolOutput};
use super::{bool_arg, cut_middle, int_arg, opt_str, spec, str_arg};
use crate::permissions::is_secret;
use crate::protocol::ToolSpec;
use crate::workspace::{STATE_DIR, Workspace};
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

fn matcher(pattern: &str) -> Result<GlobMatcher> {
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .map(|g| g.compile_matcher())
        .map_err(|e| Error::tool(format!("Bad glob: {e}. Example: src/**/*.rs")))
}

fn base(args: &Value, workspace: &Workspace) -> Result<PathBuf> {
    workspace.resolve(opt_str(args, "path")?.unwrap_or("."))
}

fn is_file(entry: &ignore::DirEntry) -> bool {
    entry.file_type().is_some_and(|t| t.is_file())
}

/// Walking a large tree must not block the async runtime.
async fn blocking(
    work: impl FnOnce() -> Result<ToolOutput> + Send + 'static,
) -> Result<ToolOutput> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| Error::tool(format!("Search failed: {e}")))?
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
        content: cut_middle(content, MAX_OUTPUT_BYTES),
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
        blocking(move || {
            let mut total = 0;
            let mut lines = Vec::new();
            for entry in walk(&dir, Some(1)) {
                total += 1;
                if lines.len() < MAX_ENTRIES {
                    let slash = if entry.path().is_dir() { "/" } else { "" };
                    lines.push(format!("{}{slash}", entry.file_name().to_string_lossy()));
                }
            }
            Ok(listing(lines, total, "(empty directory)"))
        })
        .await
    }
}

pub(super) struct Glob;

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
        let glob = matcher(str_arg(&args, "pattern")?)?;
        let workspace = ctx.workspace.clone();
        let cancel = ctx.cancel.clone();
        blocking(move || {
            let mut total = 0;
            let mut lines = Vec::new();
            for entry in walk(&dir, None).filter(is_file) {
                check(&cancel)?;
                let path = entry.path();
                if glob.is_match(path.strip_prefix(&dir).unwrap_or(path)) {
                    total += 1;
                    if lines.len() < MAX_ENTRIES {
                        lines.push(workspace.relative(path).display().to_string());
                    }
                }
            }
            Ok(listing(lines, total, "No files match."))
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

pub(super) struct Grep;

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
        let workspace = ctx.workspace.clone();
        let cancel = ctx.cancel.clone();
        blocking(move || {
            let files: Box<dyn Iterator<Item = PathBuf>> = if start.is_file() {
                Box::new(std::iter::once(start.clone()))
            } else {
                Box::new(walk(&start, None).filter(is_file).map(|e| e.into_path()))
            };
            let mut lines = Vec::new();
            let (mut matches, mut size, mut full) = (0, 0, false);
            'files: for path in files {
                check(&cancel)?;
                let shown = workspace.relative(&path);
                if is_secret(shown)
                    || filter.as_ref().is_some_and(|f| !f.is_match(shown))
                    || path.metadata().map_or(true, |m| m.len() > MAX_GREP_FILE)
                {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                if text.contains('\0') {
                    continue;
                }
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
            Ok(out)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::test_ctx;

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
}
