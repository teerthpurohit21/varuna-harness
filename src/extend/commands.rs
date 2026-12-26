//! Markdown slash commands from `.claude/commands/` and the user's config dir.

use std::collections::BTreeMap;
use std::path::Path;

use crate::workspace::Workspace;

use super::skills::Dirs;
use super::{frontmatter, read_small};

struct Command {
    description: String,
    body: String,
}

/// Expand `/name args` into a prompt (`$ARGUMENTS`, `$1`...). `None` when no such command exists.
pub fn expand(workspace: &Workspace, name: &str, args: &str, trusted: bool) -> Option<String> {
    let commands = collect(&Dirs::from_env(), workspace, trusted);
    Some(substitute(
        &commands.get(name.trim_start_matches('/'))?.body,
        args.trim(),
    ))
}

/// `(name, description)`, sorted.
pub fn list(workspace: &Workspace, trusted: bool) -> Vec<(String, String)> {
    collect(&Dirs::from_env(), workspace, trusted)
        .into_iter()
        .map(|(name, c)| (name, c.description))
        .collect()
}

fn collect(dirs: &Dirs, workspace: &Workspace, trusted: bool) -> BTreeMap<String, Command> {
    let mut found = BTreeMap::new();
    if trusted {
        walk(
            &workspace.root().join(".claude/commands"),
            "",
            0,
            &mut found,
        );
    }
    for dir in dirs.claude_dirs() {
        walk(&dir.join("commands"), "", 0, &mut found);
    }
    found
}

/// Subdirectories namespace the name: `git/pr.md` is `git:pr`. First definition wins.
fn walk(dir: &Path, prefix: &str, depth: u8, found: &mut BTreeMap<String, Command>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let file = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            // The depth limit stops symlink loops.
            if depth < 4 && !file.starts_with('.') {
                walk(&path, &format!("{prefix}{file}:"), depth + 1, found);
            }
        } else if let Some(stem) = file.strip_suffix(".md")
            && let Some(text) = read_small(&path)
            && let Some((meta, body)) = frontmatter(&text)
        {
            let description = meta
                .get("description")
                .and_then(|v| v.as_str())
                .or_else(|| {
                    body.lines()
                        .map(|l| l.trim_start_matches('#').trim())
                        .find(|l| !l.is_empty())
                })
                .unwrap_or_default()
                .to_string();
            found.entry(format!("{prefix}{stem}")).or_insert(Command {
                description,
                body: body.to_string(),
            });
        }
    }
}

/// Single pass, so arguments containing `$1` are never expanded again.
fn substitute(body: &str, args: &str) -> String {
    let words = split_words(args);
    let mut out = String::new();
    let mut used = false;
    let mut rest = body;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let digit = rest
            .chars()
            .next()
            .and_then(|c| c.to_digit(10))
            .filter(|d| *d > 0);
        if let Some(after) = rest.strip_prefix("ARGUMENTS") {
            out.push_str(args);
            (rest, used) = (after, true);
        } else if let Some(n) = digit
            && !rest[1..].starts_with(|c: char| c.is_ascii_digit())
        {
            out.push_str(words.get(n as usize - 1).map_or("", String::as_str));
            (rest, used) = (&rest[1..], true);
        } else {
            out.push('$');
        }
    }
    out.push_str(rest);
    // A command with no placeholder must not silently drop what the user typed.
    if !used && !args.is_empty() {
        out.push_str(&format!("\n\nARGUMENTS: {args}"));
    }
    out
}

/// Whitespace split; quotes group words.
fn split_words(args: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for c in args.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.get_or_insert_default().push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if c.is_whitespace() => words.extend(word.take()),
            None => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn substitutes_once_and_keeps_shell_and_includes_as_text() {
        let body = "a=$1 b=$2 c=$3 all=$ARGUMENTS $10 $x !`ls` @file";
        assert_eq!(
            substitute(body, r#""one two" $1"#),
            r#"a=one two b=$1 c= all="one two" $1 $10 $x !`ls` @file"#
        );
        assert_eq!(substitute("plain", "x"), "plain\n\nARGUMENTS: x");
        assert_eq!(substitute("plain $", ""), "plain $");
    }

    #[test]
    fn project_commands_need_trust_and_win_over_user_ones() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let put = |root: &Path, path: &str, text: &str| {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        put(
            project.path(),
            ".claude/commands/fix.md",
            "---\ndescription: project fix\n---\nP $1",
        );
        put(home.path(), ".claude/commands/fix.md", "U $1");
        put(home.path(), ".claude/commands/git/pr.md", "# Open a PR\n");
        let dirs = Dirs {
            home: Some(home.path().into()),
            ..Dirs::default()
        };
        let ws = Workspace::at(project.path()).unwrap();
        let trusted = collect(&dirs, &ws, true);
        assert_eq!(trusted["fix"].body, "P $1");
        assert_eq!(trusted["fix"].description, "project fix");
        assert_eq!(trusted["git:pr"].description, "Open a PR");
        assert_eq!(collect(&dirs, &ws, false)["fix"].body, "U $1");
    }
}
