//! Skills, hooks and slash commands in the existing Claude Code formats.

pub mod builtin;
pub mod commands;
pub mod hooks;
pub mod skills;

use std::io::Read;
use std::path::Path;

/// A third-party child (hook, MCP server): own process group, and no inherited secrets.
/// A server that needs a token names it in its `env`, which is applied after this.
pub(crate) fn child_command(program: &str) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program);
    for (key, _) in std::env::vars_os() {
        let upper = key.to_string_lossy().to_uppercase();
        if ["KEY", "SECRET", "TOKEN", "PASSWORD", "CREDENTIAL"]
            .iter()
            .any(|m| upper.contains(m))
        {
            command.env_remove(&key);
        }
    }
    command.process_group(0).kill_on_drop(true);
    command
}

/// Kills the child's whole process group when dropped.
pub(crate) struct KillGroup(pub Option<u32>);

impl Drop for KillGroup {
    fn drop(&mut self) {
        if let Some(pid) = self
            .0
            .and_then(|p| i32::try_from(p).ok())
            .filter(|p| *p > 1)
        {
            // SAFETY: killpg only sends a signal; a gone group is a harmless ESRCH.
            unsafe { libc::killpg(pid, libc::SIGKILL) };
        }
    }
}

/// Cut the middle out of text longer than `max` bytes.
pub(crate) fn clip(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let keep = max.saturating_sub(64) / 2;
    let head = floor(text, keep);
    let tail = floor(text, text.len() - keep);
    format!(
        "{}\n[... {} bytes cut ...]\n{}",
        &text[..head],
        tail - head,
        &text[tail..]
    )
}

/// Waits for something another process does asynchronously (a signal, a write).
#[cfg(test)]
pub(crate) async fn eventually(mut done: impl FnMut() -> bool) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !done() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("condition not reached");
}

#[cfg(test)]
pub(crate) fn process_gone(pid: &str) -> bool {
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", pid.trim())).unwrap_or_default();
    stat.is_empty() || stat.contains(") Z") || stat.contains(") X")
}

/// The largest char boundary not past `at`.
pub(crate) fn floor(text: &str, at: usize) -> usize {
    (0..=at.min(text.len()))
        .rev()
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(0)
}

/// A regular file's text without its byte order mark, if it is at most 1 MiB.
pub(crate) fn read_small(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    file.take(1024 * 1024 + 1).read_to_string(&mut text).ok()?;
    if text.starts_with('\u{feff}') {
        text.remove(0);
    }
    (text.len() <= 1024 * 1024).then_some(text)
}

/// `(frontmatter, body)`. `None` when the frontmatter is not valid YAML.
pub(crate) fn frontmatter(text: &str) -> Option<(serde_yaml_ng::Value, &str)> {
    let text = text.trim_start_matches('\u{feff}');
    let empty = serde_yaml_ng::Value::Null;
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return Some((empty, text));
    };
    let mut at = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            let yaml = &rest[..at];
            let meta = serde_yaml_ng::from_str(yaml).ok().or_else(|| loose(yaml))?;
            return Some((
                meta,
                rest[at + line.len()..].trim_start_matches(['\r', '\n']),
            ));
        }
        at += line.len();
    }
    None
}

/// Real skills often leave a colon unquoted (`description: Triggers on: x`), which is not
/// YAML but which Claude Code accepts. Plain `key: value` lines only; anything else stays bad.
fn loose(yaml: &str) -> Option<serde_yaml_ng::Value> {
    let mut map = serde_yaml_ng::Mapping::new();
    for line in yaml
        .lines()
        .filter(|l| !l.starts_with([' ', '\t', '#', '-']) && !l.trim().is_empty())
    {
        let (key, value) = line.split_once(':')?;
        let value = value.trim();
        if value.starts_with(['[', '{', '"', '\'']) {
            return None;
        }
        map.insert(key.into(), value.into());
    }
    Some(serde_yaml_ng::Value::Mapping(map))
}
