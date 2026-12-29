//! Content-anchored edit and whole-file write. Both refuse to touch what the model has not seen.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde_json::{Value, json};
use similar::TextDiff;

use super::read::load;
use super::{MAX_OUTPUT_BYTES, Subject, Tool, ToolCtx, ToolOutput};
use super::{bool_arg, cut_middle, hash, lock, spec, str_arg};
use crate::protocol::ToolSpec;
use crate::workspace::Workspace;
use crate::{Error, Result};

/// Both texts line by line, as a patch for this file.
pub(crate) fn diff(shown: &Path, old: &str, new: &str) -> String {
    let name = shown.display();
    TextDiff::from_lines(old, new)
        .unified_diff()
        .context_radius(3)
        .header(&format!("a/{name}"), &format!("b/{name}"))
        .to_string()
}

/// Temp file plus rename, so a crash leaves the old content or the new one.
pub(super) fn write_atomic(path: &Path, content: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| Error::tool("Path has no parent directory."))?;
    std::fs::create_dir_all(dir)?;
    // tempfile defaults to 0600; a new source file should follow the umask.
    #[cfg(unix)]
    let mut file = tempfile::Builder::new()
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o666))
        .tempfile_in(dir)?;
    #[cfg(windows)]
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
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
    // Checked first: `read` does not show such a file, so "read it before" would go in circles.
    let text = String::from_utf8(load(path, shown)?)
        .map_err(|_| Error::tool(format!("{} is not UTF-8 text.", shown.display())))?;
    match lock(&ctx.state).seen.get(path) {
        None => Err(Error::tool(format!(
            "Read {} before changing it.",
            shown.display()
        ))),
        Some(seen) if *seen != hash(text.as_bytes()) => Err(Error::tool(format!(
            "{} changed since you read it. Read it again, then retry.",
            shown.display()
        ))),
        Some(_) => Ok(text),
    }
}

/// The text that a new one takes the place of. `None` when there is no such file yet.
fn replaced(path: &Path, shown: &Path, ctx: &ToolCtx) -> Result<Option<String>> {
    let exists = path.symlink_metadata().is_ok();
    exists.then(|| seen_text(path, shown, ctx)).transpose()
}

/// Puts `new` in the place of `old`, formatted as the project does it. Gives back what the file holds then,
/// and what the model has to know about it.
async fn commit(
    path: &Path,
    old: Option<&str>,
    new: String,
    ctx: &ToolCtx,
) -> Result<(String, String)> {
    let formatted = ctx.format.text(path, old, new, ctx).await?;
    // Formatting takes a while, and the user may have saved the file meanwhile.
    replaced(path, &ctx.workspace.relative(path), ctx)?;
    if old != Some(&formatted.text) {
        write_atomic(path, formatted.text.as_bytes())?;
    }
    let (text, note) = formatted.finish(path, ctx).await?;
    let seen = hash(text.as_bytes());
    lock(&ctx.state).seen.insert(path.to_path_buf(), seen);
    let note = match old == Some(&text) {
        true => " Formatted, the file is as it was before.".to_owned(),
        false if note.is_empty() => note,
        false => format!(" {note}"),
    };
    Ok((text, note))
}

/// Where `needle` starts, overlaps included: `aa` is in `aaa` twice. At most 20.
fn starts(text: &str, needle: &str) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::new();
    let mut from = 0;
    while out.len() < 20
        && let Some(at) = text[from..].find(needle)
    {
        out.push(from + at);
        from += at + needle.chars().next().map_or(1, char::len_utf8);
    }
    out
}

/// A text with LF line breaks only, that remembers which of them were CRLF.
struct Lines {
    text: String,
    /// Positions in `text`, ascending.
    crlf: Vec<usize>,
}

impl Lines {
    fn new(body: &str) -> Self {
        let crlf = body.match_indices("\r\n").enumerate();
        Self {
            crlf: crlf.map(|(before, (at, _))| at - before).collect(),
            text: body.replace("\r\n", "\n"),
        }
    }

    fn ending(&self, newline: usize) -> &'static str {
        match self.crlf.binary_search(&newline) {
            Ok(_) => "\r\n",
            Err(_) => "\n",
        }
    }

    /// `text[from..to]` with its own endings.
    fn original(&self, from: usize, to: usize) -> String {
        let mut out = String::new();
        for (i, c) in self.text[from..to].char_indices() {
            match c {
                '\n' => out.push_str(self.ending(from + i)),
                c => out.push(c),
            }
        }
        out
    }

    /// `new` for the place `from..to`: each line break keeps the ending it had, and added ones
    /// take the ending of the line where the change starts.
    fn adapted(&self, new: &str, from: usize, to: usize) -> String {
        let text = &self.text;
        let line_end = text[from..]
            .find('\n')
            .map(|i| from + i)
            .or_else(|| text[..from].rfind('\n'));
        let usual = line_end.map_or("\n", |at| self.ending(at));
        let mut had = text[from..to].match_indices('\n');
        let mut out = String::new();
        for c in new.chars() {
            match c {
                '\n' => out.push_str(had.next().map_or(usual, |(i, _)| self.ending(from + i))),
                c => out.push(c),
            }
        }
        out
    }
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

/// What an edit makes of a file.
struct Edited {
    path: PathBuf,
    before: String,
    after: String,
    replaced: usize,
}

fn edited(args: &Value, ctx: &ToolCtx) -> Result<Edited> {
    let path = ctx.workspace.resolve(str_arg(args, "path")?)?;
    let shown = &ctx.workspace.relative(&path);
    let (mut old, mut new) = (
        str_arg(args, "old")?.to_string(),
        str_arg(args, "new")?.to_string(),
    );
    let replace_all = bool_arg(args, "replace_all")?;
    let differ = |old: &str, new: &str| match old.is_empty() || old == new {
        true => Err(Error::tool(
            "`old` must be non-empty and differ from `new`. Line endings are kept as they are.",
        )),
        false => Ok(()),
    };
    differ(&old, &new)?;
    let text = seen_text(&path, shown, ctx)?;
    let body = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let bom = &text[..text.len() - body.len()];

    // Models send LF; match without the file's endings and write them back.
    let lines = Lines::new(body);
    if !lines.crlf.is_empty() {
        old = old.replace("\r\n", "\n");
        new = new.replace("\r\n", "\n");
        differ(&old, &new)?;
    }
    let found = starts(&lines.text, &old);
    if found.is_empty() {
        let done = match lines.text.find(&new) {
            Some(at) if !new.trim().is_empty() => format!(
                " `new` is already there at line {}, so this edit may already be applied.",
                line_of(&lines.text, at)
            ),
            _ => String::new(),
        };
        return Err(Error::tool(format!(
            "`old` was not found in {}.{done} Closest lines:\n{}\nCopy the text exactly and retry.",
            shown.display(),
            closest(&lines.text, &old)
        )));
    }
    if found.len() > 1 && !replace_all {
        let numbers: Vec<String> = found
            .iter()
            .map(|at| line_of(&lines.text, *at).to_string())
            .collect();
        return Err(Error::tool(format!(
            "`old` matches more than once in {} (lines {}). Add surrounding lines or set replace_all.",
            shown.display(),
            numbers.join(", ")
        )));
    }
    let mut next = bom.to_string();
    let (mut done, mut count) = (0, 0);
    for (at, _) in lines.text.match_indices(&old) {
        let end = at + old.len();
        next.push_str(&lines.original(done, at));
        next.push_str(&lines.adapted(&new, at, end));
        (done, count) = (end, count + 1);
    }
    next.push_str(&lines.original(done, lines.text.len()));
    Ok(Edited {
        path,
        before: text,
        after: next,
        replaced: count,
    })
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

    fn check(&self, args: &Value, ctx: &ToolCtx) -> Result<()> {
        edited(args, ctx).map(drop)
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput> {
        let change = edited(&args, ctx)?;
        let (after, note) = commit(&change.path, Some(&change.before), change.after, ctx).await?;
        let (shown, count) = (&ctx.workspace.relative(&change.path), change.replaced);
        let diff = (after != change.before).then(|| diff(shown, &change.before, &after));
        Ok(ToolOutput {
            content: format!("Edited {} ({count} replacement(s)).{note}", shown.display()),
            diff: diff.map(|diff| cut_middle(diff, MAX_OUTPUT_BYTES)),
            data: json!({"replacements": count}),
            ..ToolOutput::default()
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

    fn check(&self, args: &Value, ctx: &ToolCtx) -> Result<()> {
        let path = ctx.workspace.resolve(str_arg(args, "path")?)?;
        replaced(&path, &ctx.workspace.relative(&path), ctx).map(drop)
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput> {
        let path = ctx.workspace.resolve(str_arg(&args, "path")?)?;
        let shown = &ctx.workspace.relative(&path);
        let mut content = str_arg(&args, "content")?.to_string();
        let before = replaced(&path, shown, ctx)?;
        let exists = before.is_some();
        // `read` hides the BOM, so the model cannot know that it has to send one.
        if before
            .as_ref()
            .is_some_and(|before| before.starts_with('\u{feff}'))
            && !content.starts_with('\u{feff}')
        {
            content.insert(0, '\u{feff}');
        }
        if before.as_ref() == Some(&content) {
            return Ok(ToolOutput {
                content: format!("No change: {} already has that content.", shown.display()),
                data: json!({"changed": false}),
                ..ToolOutput::default()
            });
        }
        let (content, note) = commit(&path, before.as_deref(), content, ctx).await?;
        let verb = if exists { "Replaced" } else { "Created" };
        let changed = before.as_ref() != Some(&content);
        let diff = changed.then(|| diff(shown, &before.unwrap_or_default(), &content));
        Ok(ToolOutput {
            content: format!(
                "{verb} {} ({} bytes).{note}",
                shown.display(),
                content.len()
            ),
            diff: diff.map(|diff| cut_middle(diff, MAX_OUTPUT_BYTES)),
            data: json!({"changed": changed, "created": !exists}),
            ..ToolOutput::default()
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

    #[tokio::test]
    async fn overlapping_matches_are_ambiguous() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), "aaa\n").unwrap();
        let ctx = test_ctx(dir.path());
        read(&ctx, "a").await;
        let args = json!({"path": "a", "old": "aa", "new": "b"});
        assert!(error(Edit.run(args, &ctx).await).contains("more than once"));
        assert_eq!(std::fs::read(dir.path().join("a")).unwrap(), b"aaa\n");
    }

    #[tokio::test]
    async fn a_repeated_edit_is_recognised() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), "x\nlet a = 1;\n").unwrap();
        let ctx = test_ctx(dir.path());
        read(&ctx, "a").await;
        let args = json!({"path": "a", "old": "let a = 1;", "new": "let b = 2;"});
        Edit.run(args.clone(), &ctx).await.unwrap();
        let again = error(Edit.run(args, &ctx).await);
        assert!(
            again.contains("line 2") && again.contains("already"),
            "{again}"
        );
        let args = json!({"path": "a", "old": "let c = 3;", "new": " "});
        assert!(!error(Edit.run(args, &ctx).await).contains("already"));
    }

    #[tokio::test]
    async fn every_line_keeps_its_own_ending() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("m");
        let ctx = test_ctx(dir.path());
        for (before, old, new, after) in [
            // Only the matched region counts, not what the rest of the file uses.
            ("a\r\nb\nc\n", "b\nc", "1\n2", "a\r\n1\n2\n"),
            ("a\nb\r\nc\r\n", "b\nc", "1\n2", "a\n1\r\n2\r\n"),
            // A region with both kinds.
            ("a\r\nb\nc\r\n", "a\nb\nc", "1\n2\n3", "1\r\n2\n3\r\n"),
            // A fragment without a line break takes the ending of its line.
            ("a\r\nb\n", "a", "1\n2", "1\r\n2\r\nb\n"),
            ("a\r\nb\n", "b", "1\n2", "a\r\n1\n2\n"),
            ("a\r\nb", "b", "1\n2", "a\r\n1\r\n2"),
            ("a\r\nb\r\n", "a\r\nb", "1\r\n2", "1\r\n2\r\n"),
        ] {
            std::fs::write(&file, before).unwrap();
            read(&ctx, "m").await;
            let args = json!({"path": "m", "old": old, "new": new});
            Edit.run(args, &ctx).await.unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), after, "{before:?}");
        }
        std::fs::write(&file, "x\r\nx\n").unwrap();
        read(&ctx, "m").await;
        let args = json!({"path": "m", "old": "x", "new": "1\n2", "replace_all": true});
        Edit.run(args, &ctx).await.unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"1\r\n2\r\n1\n2\n");
        let args = json!({"path": "m", "old": "1\r\n2", "new": "1\n2"});
        assert!(error(Edit.run(args, &ctx).await).contains("differ"));
    }

    #[tokio::test]
    async fn write_keeps_exactly_one_bom() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("b");
        let ctx = test_ctx(dir.path());
        for content in ["new\n", "\u{feff}new\n"] {
            std::fs::write(&file, "\u{feff}old\n").unwrap();
            read(&ctx, "b").await;
            let args = json!({"path": "b", "content": content});
            Write.run(args.clone(), &ctx).await.unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "\u{feff}new\n");
            let same = Write.run(args, &ctx).await.unwrap();
            assert!(same.content.contains("No change"));
        }
    }

    #[tokio::test]
    async fn a_file_that_is_not_utf8_is_never_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("latin1");
        std::fs::write(&file, b"caf\xe9\n").unwrap();
        let ctx = test_ctx(dir.path());
        read(&ctx, "latin1").await;
        let edit = json!({"path": "latin1", "old": "caf", "new": "x"});
        assert!(error(Edit.run(edit, &ctx).await).contains("not UTF-8"));
        let write = json!({"path": "latin1", "content": "x"});
        assert!(error(Write.run(write, &ctx).await).contains("not UTF-8"));
        assert_eq!(std::fs::read(&file).unwrap(), b"caf\xe9\n");
    }

    #[tokio::test]
    async fn a_change_during_approval_stops_the_edit() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a");
        std::fs::write(&file, "one\n").unwrap();
        let ctx = test_ctx(dir.path());
        read(&ctx, "a").await;
        let args = json!({"path": "a", "old": "one", "new": "two"});
        // The user is asked between these two.
        Edit.subjects(&args, &ctx.workspace).unwrap();
        std::fs::write(&file, "one more\n").unwrap();
        assert!(error(Edit.run(args, &ctx).await).contains("changed since"));
        assert_eq!(std::fs::read(&file).unwrap(), b"one more\n");
    }

    #[tokio::test]
    async fn a_refusal_does_not_tell_whether_the_text_matched() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a");
        std::fs::write(&file, "one\n").unwrap();
        let ctx = test_ctx(dir.path());
        let call = |old: &str| json!({"path": "a", "old": old, "new": "x"});
        // The policy sees only this, before the file is opened.
        let seen = Edit.subjects(&call("one"), &ctx.workspace).unwrap();
        assert_eq!(seen, Edit.subjects(&call("zzz"), &ctx.workspace).unwrap());
        for changed in [false, true] {
            if changed {
                read(&ctx, "a").await;
                std::fs::write(&file, "one\ntwo\n").unwrap();
            }
            let hit = error(Edit.run(call("one"), &ctx).await);
            assert_eq!(hit, error(Edit.run(call("zzz"), &ctx).await));
        }
    }
}
