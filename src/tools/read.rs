use std::path::Path;

use async_trait::async_trait;
use serde_json::{Value, json};

use super::{MAX_OUTPUT_BYTES, Subject, Tool, ToolCtx, ToolOutput};
use super::{hash, int_arg, lock, spec, str_arg};
use crate::picture;
use crate::protocol::ToolSpec;
use crate::workspace::Workspace;
use crate::{Error, Result};

/// shortcut: larger files are refused rather than streamed; grep or `sed -n` covers them.
const MAX_FILE_BYTES: u64 = 20_000_000;
const MAX_LINE_CHARS: usize = 2_000;

/// Load a regular file, refusing pipes, devices and huge files before reading.
pub(super) fn load(path: &Path, shown: &Path) -> Result<Vec<u8>> {
    let shown = shown.display();
    let meta = std::fs::metadata(path).map_err(|e| {
        Error::tool(format!(
            "Cannot read {shown}: {e}. Check the path with `ls`."
        ))
    })?;
    if !meta.is_file() {
        return Err(Error::tool(format!(
            "{shown} is not a regular file. Use `ls` for directories."
        )));
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(Error::tool(format!(
            "{shown} is {} bytes, too large to load. Use `grep`, or `bash` with `sed -n`.",
            meta.len()
        )));
    }
    Ok(std::fs::read(path)?)
}

pub(super) struct Read;

#[async_trait]
impl Tool for Read {
    fn spec(&self) -> ToolSpec {
        spec(
            "read",
            "Read a text file with line numbers, or look at a picture (PNG, JPEG, GIF, WebP). Read a file before editing or replacing it. For long files pass offset and limit.",
            json!({
                "path": {"type": "string", "description": "File path, relative to the workspace root"},
                "offset": {"type": "integer", "minimum": 1, "description": "First line to return (1-based)"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 2000, "description": "Lines to return, default 2000"},
            }),
            &["path"],
        )
    }

    fn subjects(&self, args: &Value, workspace: &Workspace) -> Result<Vec<Subject>> {
        Ok(vec![Subject::Read(
            workspace.resolve(str_arg(args, "path")?)?,
        )])
    }

    fn read_only(&self) -> bool {
        true
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput> {
        let path = ctx.workspace.resolve(str_arg(&args, "path")?)?;
        let offset = int_arg(&args, "offset", 1, 1, u64::MAX)? as usize;
        let limit = int_arg(&args, "limit", 2000, 1, 2000)? as usize;
        let shown = &ctx.workspace.relative(&path);
        let bytes = load(&path, shown)?;
        if picture::is_picture(&bytes) {
            let name = shown.display().to_string();
            let picture = picture::prepare(&name, bytes).await;
            let picture = picture.map_err(|why| {
                Error::tool(format!("{name} cannot be shown as a picture: {why}."))
            })?;
            return Ok(ToolOutput {
                content: picture.label(),
                data: json!({"width": picture.original.0, "height": picture.original.1}),
                pictures: vec![picture],
                ..ToolOutput::default()
            });
        }
        let text = match std::str::from_utf8(&bytes) {
            Ok(text) if !bytes.contains(&0) => text.strip_prefix('\u{feff}').unwrap_or(text),
            _ => {
                return Ok(ToolOutput::text(format!(
                    "{} is binary or not UTF-8 ({} bytes); not shown.",
                    shown.display(),
                    bytes.len()
                )));
            }
        };
        lock(&ctx.state).seen.insert(path.clone(), hash(&bytes));

        let total = text.lines().count();
        let mut out = String::new();
        let mut next = offset;
        for (number, line) in text.lines().enumerate().skip(offset - 1).take(limit) {
            let mut row = format!("{:>6}\t", number + 1);
            match line.char_indices().nth(MAX_LINE_CHARS) {
                Some((end, _)) => {
                    row.push_str(&line[..end]);
                    row.push_str(" [line cut]");
                }
                None => row.push_str(line),
            }
            row.push('\n');
            if out.len() + row.len() > MAX_OUTPUT_BYTES - 200 {
                break;
            }
            out.push_str(&row);
            next = number + 2;
        }
        if total == 0 {
            out = "(empty file)".into();
        } else if offset > total {
            out = format!("Offset {offset} is past the end; the file has {total} lines.");
        } else if next <= total {
            out.push_str(&format!(
                "[{total} lines total; continue with offset={next}]"
            ));
        }
        Ok(ToolOutput {
            content: out,
            data: json!({"total_lines": total}),
            ..ToolOutput::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::test_ctx;

    #[tokio::test]
    async fn numbers_pages_records_hash_and_handles_odd_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\nthree\n").unwrap();
        std::fs::write(dir.path().join("bin"), [0u8, 1, 2]).unwrap();
        std::fs::write(dir.path().join("long"), "x".repeat(100_000)).unwrap();
        std::fs::File::create(dir.path().join("huge"))
            .unwrap()
            .set_len(MAX_FILE_BYTES + 1)
            .unwrap();
        let ctx = test_ctx(dir.path());

        let out = Read
            .run(json!({"path": "a.txt", "offset": 2, "limit": 1}), &ctx)
            .await
            .unwrap();
        assert!(out.content.contains("     2\ttwo") && out.content.contains("offset=3"));
        assert_eq!(lock(&ctx.state).seen.len(), 1);
        let binary = Read.run(json!({"path": "bin"}), &ctx).await.unwrap();
        assert!(binary.content.contains("binary"));
        let long = Read.run(json!({"path": "long"}), &ctx).await.unwrap();
        assert!(long.content.len() < 3000);
        for bad in [
            json!({"path": "huge"}),
            json!({"path": "nope"}),
            json!({"path": "."}),
            json!({}),
        ] {
            assert!(Read.run(bad, &ctx).await.is_err());
        }
        assert!(
            Read.run(json!({"path": "a.txt", "limit": 0}), &ctx)
                .await
                .is_err()
        );
        assert!(
            Read.subjects(&json!({"path": "../x"}), &ctx.workspace)
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_picture_is_told_by_its_content_and_not_by_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let png = crate::picture::tests::png(40, 30);
        std::fs::write(dir.path().join("a.txt"), png).unwrap();
        std::fs::write(dir.path().join("b.png"), "only text\n").unwrap();
        std::fs::write(dir.path().join("c.png"), b"\x89PNG\r\n\x1a\nbroken").unwrap();
        let ctx = test_ctx(dir.path());
        let seen = Read.run(json!({"path": "a.txt"}), &ctx).await.unwrap();
        assert_eq!(seen.content, "[Picture a.txt, 40x30]");
        assert_eq!(seen.pictures.len(), 1);
        let text = Read.run(json!({"path": "b.png"}), &ctx).await.unwrap();
        assert!(text.content.contains("only text") && text.pictures.is_empty());
        let broken = Read.run(json!({"path": "c.png"}), &ctx).await;
        let why = broken.unwrap_err().to_string();
        assert!(why.contains("c.png cannot be shown as a picture"), "{why}");
    }
}
