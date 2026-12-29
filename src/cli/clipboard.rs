//! Puts copied text where other programs on this computer find it.

use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// A tool that has not taken the text by now waits for a display that does not answer.
const LIMIT: Duration = Duration::from_secs(2);

/// The programs that can do it here. None when the user sits at another computer, whose clipboard they
/// do not reach. None on Windows either: its `clip` spoils every letter that is not English, and its
/// terminal does what `Screen::copy` asks.
fn tools(env: impl Fn(&str) -> bool) -> &'static [&'static [&'static str]] {
    if is_remote(&env) {
        return &[];
    }
    if cfg!(target_os = "macos") {
        return &[&["pbcopy"]];
    }
    if env("WAYLAND_DISPLAY") {
        return &[&["wl-copy"]];
    }
    if env("DISPLAY") {
        return &[
            &["xclip", "-selection", "clipboard"],
            &["xsel", "--clipboard", "--input"],
        ];
    }
    &[]
}

fn is_remote(env: impl Fn(&str) -> bool) -> bool {
    env("SSH_CONNECTION") || env("SSH_TTY")
}

pub(super) fn is_set(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|value| !value.is_empty())
}

/// Whether the user sits at another computer.
pub fn is_far_away() -> bool {
    is_remote(is_set)
}

/// Whether one of them took the text.
pub async fn copy(text: &str) -> bool {
    // A test must not write over what the user has copied.
    if cfg!(test) {
        return false;
    }
    for tool in tools(is_set) {
        if let Ok(true) = tokio::time::timeout(LIMIT, hand_over(tool, text)).await {
            return true;
        }
    }
    false
}

async fn hand_over(tool: &[&str], text: &str) -> bool {
    let Some((program, args)) = tool.split_first() else {
        return false;
    };
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    crate::process::scrub(&mut command);
    // Not installed is the usual case. The terminal is asked as well.
    let Ok(mut child) = command.spawn() else {
        return false;
    };
    let Some(mut input) = child.stdin.take() else {
        return false;
    };
    let written = input.write_all(text.as_bytes()).await.is_ok();
    drop(input);
    written && child.wait().await.is_ok_and(|status| status.success())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn the_tool_fits_the_display_and_there_is_none_from_afar() {
        let with = |set: &'static [&'static str]| {
            let tools = tools(|name| set.contains(&name));
            tools.iter().map(|tool| tool[0]).collect::<Vec<_>>()
        };
        assert_eq!(with(&["WAYLAND_DISPLAY", "DISPLAY"]), ["wl-copy"]);
        assert_eq!(with(&["DISPLAY"]), ["xclip", "xsel"]);
        assert!(with(&["DISPLAY", "SSH_CONNECTION"]).is_empty());
        assert!(with(&[]).is_empty());
    }
}
