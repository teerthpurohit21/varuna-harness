//! Content-anchored edit and whole-file write. Both refuse to touch what the model has not seen.

use std::io::Write as _;
use std::path::Path;

use async_trait::async_trait;
use serde_json::{Value, json};
use similar::TextDiff;

use super::read::load;
use super::{MAX_OUTPUT_BYTES, Subject, Tool, ToolCtx, ToolOutput};
use super::{bool_arg, cut_middle, hash, lock, spec, str_arg};
use crate::protocol::ToolSpec;
use crate::workspace::Workspace;
use crate::{Error, Result};

fn diff(shown: &Path, old: &str, new: &str) -> String {
    let name = shown.display();
    TextDiff::from_lines(old, new)
        .unified_diff()
        .context_radius(3)
        .header(&format!("a/{name}"), &format!("b/{name}"))
        .to_string()
}

/// Temp file plus rename, so a crash leaves the old content or the new one.
fn write_atomic(path: &Path, content: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| Error::tool("Path has no parent directory."))?;
    std::fs::create_dir_all(dir)?;
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // tempfile defaults to 0600; a new source file should follow the umask.
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    let mut file = builder.tempfile_in(dir)?;
    file.write_all(content)?;
    if let Ok(meta) = std::fs::metadata(path) {
        file.as_file().set_permissions(meta.permissions())?;
    }
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| Error::Io(e.error))?;
    Ok(())
}

/// The current text, only if it is exactly what the model last saw.
fn seen_text(path: &Path, shown: &Path, ctx: &ToolCtx) -> Result<String> {
    let bytes = load(path, shown)?;
    match lock(&ctx.state).seen.get(path) {
        None => Err(Error::tool(format!(
            "Read {} before changing it.",
            shown.display()
        ))),
        Some(seen) if *seen != hash(&bytes) => Err(Error::tool(format!(
            "{} changed since you read it. Read it again, then retry.",
            shown.display()
        ))),
        Some(_) => String::from_utf8(bytes)
            .map_err(|_| Error::tool(format!("{} is not UTF-8 text.", shown.display()))),
    }
}

fn commit(path: &Path, content: &str, ctx: &ToolCtx) -> Result<()> {
    write_atomic(path, content.as_bytes())?;
    lock(&ctx.state)
        .seen
        .insert(path.to_path_buf(), hash(content.as_bytes()));
    Ok(())
}

fn line_of(text: &str, byte: usize) -> usize {
    text[..byte].matches('\n').count() + 1
}

/// The file lines most like the first meaningful line of the missing anchor.
fn closest(text: &str, anchor: &str) -> String {
    let wanted = anchor
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    let lines: Vec<&str> = text.lines().collect();
    // shortcut: only the first 5000 lines are scored; enough for a hint.
    let best = lines
        .iter()
        .take(5000)
        .enumerate()
        .map(|(i, l)| (TextDiff::from_chars(wanted, l.trim()).ratio(), i))
        .max_by(|a, b| a.0.total_cmp(&b.0).then(b.1.cmp(&a.1)));
    let Some((_, at)) = best else {
        return "The file is empty.".into();
    };
    let span = anchor.lines().count().clamp(1, 10);
    lines
        .iter()
        .enumerate()
        .skip(at.saturating_sub(1))
        .take(span + 2)
        .map(|(i, l)| format!("{:>6}\t{}", i + 1, l.chars().take(200).collect::<String>()))
        .collect::<Vec<_>>()
        .join("\n")
}

fn path_subject(args: &Value, workspace: &Workspace) -> Result<Vec<Subject>> {
    Ok(vec![Subject::Write(
        workspace.resolve(str_arg(args, "path")?)?,
    )])
}

pub(super) struct Edit;

#[async_trait]
impl Tool for Edit {
    fn spec(&self) -> ToolSpec {
        spec(
            "edit",
            "Replace exact text in a file you have read. `old` must match the file exactly (without line numbers) and be unique unless replace_all is true. Include enough surrounding lines to make it unique.",
            json!({
                "path": {"type": "string"},
                "old": {"type": "string", "description": "Exact text to replace"},
                "new": {"type": "string", "description": "Replacement text"},
                "replace_all": {"type": "boolean", "description": "Replace every occurrence"},
            }),
            &["path", "old", "new"],
        )
    }

    fn subjects(&self, args: &Value, workspace: &Workspace) -> Result<Vec<Subject>> {
        str_arg(args, "old")?;
        str_arg(args, "new")?;
        path_subject(args, workspace)
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput> {
        let path = ctx.workspace.resolve(str_arg(&args, "path")?)?;
        let shown = ctx.workspace.relative(&path);
        let (mut old, mut new) = (
            str_arg(&args, "old")?.to_string(),
            str_arg(&args, "new")?.to_string(),
        );
        let replace_all = bool_arg(&args, "replace_all")?;
        if old.is_empty() || old == new {
            return Err(Error::tool(
                "`old` must be non-empty and differ from `new`.",
            ));
        }
        let text = seen_text(&path, shown, ctx)?;
        let body = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let bom = &text[..text.len() - body.len()];

        // Models send LF; match and write the file's own endings.
        if body.contains("\r\n") {
            let crlf = |s: &str| s.replace("\r\n", "\n").replace('\n', "\r\n");
            if !body.contains(&old) {
                old = crlf(&old);
            }
            new = crlf(&new);
        }
        let at: Vec<usize> = body.match_indices(&old).map(|(i, _)| i).collect();
        if at.is_empty() {
            return Err(Error::tool(format!(
                "`old` was not found in {}. Closest lines:\n{}\nCopy the text exactly and retry.",
                shown.display(),
                closest(body, &old)
            )));
        }
        if at.len() > 1 && !replace_all {
            let lines: Vec<String> = at
                .iter()
                .take(20)
                .map(|i| line_of(body, *i).to_string())
                .collect();
            return Err(Error::tool(format!(
                "`old` matches {} times in {} (lines {}). Add surrounding lines or set replace_all.",
                at.len(),
                shown.display(),
                lines.join(", ")
            )));
        }
        let next = format!("{bom}{}", body.replace(&old, &new));
        commit(&path, &next, ctx)?;
        Ok(ToolOutput {
            content: format!("Edited {} ({} replacement(s)).", shown.display(), at.len()),
            diff: Some(cut_middle(diff(shown, &text, &next), MAX_OUTPUT_BYTES)),
            data: json!({"replacements": at.len()}),
            is_error: false,
        })
    }
}

pub(super) struct Write;

#[async_trait]
impl Tool for Write {
    fn spec(&self) -> ToolSpec {
        spec(
            "write",
            "Create a file, or replace the whole content of a file you have read. Prefer `edit` for changes to existing files.",
            json!({
                "path": {"type": "string"},
                "content": {"type": "string", "description": "Full file content"},
            }),
            &["path", "content"],
        )
    }

    fn subjects(&self, args: &Value, workspace: &Workspace) -> Result<Vec<Subject>> {
        str_arg(args, "content")?;
        path_subject(args, workspace)
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput> {
        let path = ctx.workspace.resolve(str_arg(&args, "path")?)?;
        let shown = ctx.workspace.relative(&path);
        let content = str_arg(&args, "content")?;
        let exists = path.symlink_metadata().is_ok();
        let before = if exists {
            seen_text(&path, shown, ctx)?
        } else {
            String::new()
        };
        if exists && before == content {
            return Ok(ToolOutput {
                content: format!("No change: {} already has that content.", shown.display()),
                data: json!({"changed": false}),
                ..ToolOutput::default()
            });
        }
        commit(&path, content, ctx)?;
        let verb = if exists { "Replaced" } else { "Created" };
        Ok(ToolOutput {
            content: format!("{verb} {} ({} bytes).", shown.display(), content.len()),
            diff: Some(cut_middle(diff(shown, &before, content), MAX_OUTPUT_BYTES)),
            data: json!({"changed": true, "created": !exists}),
            is_error: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::read::Read;
    use crate::tools::test_ctx;

    async fn read(ctx: &ToolCtx, path: &str) {
        Read.run(json!({"path": path}), ctx).await.unwrap();
    }

    fn error(result: Result<ToolOutput>) -> String {
        result.unwrap_err().to_string()
    }

    #[tokio::test]
    async fn refuses_unread_stale_missing_and_ambiguous() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.rs");
        std::fs::write(&file, "let a = 1;\nlet b = 2;\nlet a = 1;\n").unwrap();
        let ctx = test_ctx(dir.path());
        let call = |old: &str| json!({"path": "a.rs", "old": old, "new": "x"});

        assert!(error(Edit.run(call("let b"), &ctx).await).contains("Read a.rs"));
        read(&ctx, "a.rs").await;
        assert!(error(Edit.run(call("let b = 3;"), &ctx).await).contains("     2\tlet b = 2;"));
        assert!(error(Edit.run(call("let a = 1;"), &ctx).await).contains("lines 1, 3"));
        assert!(error(Edit.run(call(""), &ctx).await).contains("non-empty"));
        std::fs::write(&file, "changed\n").unwrap();
        assert!(error(Edit.run(call("changed"), &ctx).await).contains("changed since"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "changed\n");
    }

    #[tokio::test]
    async fn keeps_crlf_bom_and_mode_and_returns_a_diff() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("w.sh");
        std::fs::write(&file, "\u{feff}one\r\ntwo\r\ntwo\r\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o751)).unwrap();
        }
        let ctx = test_ctx(dir.path());
        read(&ctx, "w.sh").await;
        let args = json!({"path": "w.sh", "old": "one\ntwo\n", "new": "1\n2\n"});
        let out = Edit.run(args, &ctx).await.unwrap();
        assert!(out.diff.unwrap().contains("+2"));
        let args = json!({"path": "w.sh", "old": "two", "new": "2", "replace_all": true});
        Edit.run(args, &ctx).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "\u{feff}1\r\n2\r\n2\r\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o751);
        }
    }

    #[tokio::test]
    async fn write_creates_replaces_only_read_files_and_reports_no_change() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("old"), "keep\n").unwrap();
        let ctx = test_ctx(dir.path());
        let call = |p: &str, c: &str| json!({"path": p, "content": c});

        let made = Write.run(call("new/deep.txt", "hi\n"), &ctx).await.unwrap();
        assert!(made.diff.unwrap().contains("+hi"));
        assert!(error(Write.run(call("old", "lost"), &ctx).await).contains("Read old"));
        read(&ctx, "old").await;
        let same = Write.run(call("old", "keep\n"), &ctx).await.unwrap();
        assert!(same.diff.is_none() && same.content.contains("No change"));
        Write.run(call("old", "new\n"), &ctx).await.unwrap();
        Write.run(call("old", "newer\n"), &ctx).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("old")).unwrap(),
            "newer\n"
        );
        assert!(
            Write
                .subjects(&call("../out", "x"), &ctx.workspace)
                .is_err()
        );
    }
}
