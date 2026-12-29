//! What the user has copied, for ctrl-v. A terminal passes on only text, so the system is asked for a
//! picture, with the programs that it has for this. As in opencode, a picture counts before text.

use std::ffi::OsString;
use std::io::ErrorKind;
use std::process::Stdio;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use super::clipboard::{is_far_away, is_set};
use crate::media::MAX_FILE;

/// The program that holds a large picture may have to write it first, and PowerShell starts slowly.
const LIMIT: Duration = Duration::from_secs(8);
/// Written as hexadecimal digits a picture takes twice its size.
const MAX_OUTPUT: u64 = 2 * MAX_FILE + 1_000;
const NO_PICTURE: &str = "what you copied could not be read as a picture";
/// The answer is one line: `P` and a PNG, or `T` and a text in UTF-8, both in base64.
const POWERSHELL: &str = "
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
$picture = [Windows.Forms.Clipboard]::GetImage()
if ($picture) {
  $out = New-Object IO.MemoryStream
  $picture.Save($out, [Drawing.Imaging.ImageFormat]::Png)
  'P' + [Convert]::ToBase64String($out.ToArray())
} else {
  'T' + [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes([Windows.Forms.Clipboard]::GetText()))
}";

#[derive(Debug, PartialEq, Eq)]
pub enum Copied {
    Picture(Vec<u8>),
    Text(String),
    Nothing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum System {
    Wayland,
    X11,
    Mac,
    /// Also the Windows around a Linux that runs in it.
    Windows,
}

fn system(env: impl Fn(&str) -> bool) -> Option<System> {
    match () {
        () if cfg!(windows) || env("WSL_DISTRO_NAME") => Some(System::Windows),
        () if cfg!(target_os = "macos") => Some(System::Mac),
        () if env("WAYLAND_DISPLAY") => Some(System::Wayland),
        () if env("DISPLAY") => Some(System::X11),
        () => None,
    }
}

/// The error says what the user can do instead.
pub async fn copied() -> Result<Copied, String> {
    // A test must not look at what the user has copied.
    if cfg!(test) {
        return Err("not in a test".into());
    }
    if is_far_away() {
        let text = "your clipboard is on the other computer. Copy the file here and type its path";
        return Err(text.into());
    }
    let Some(system) = system(is_set) else {
        return Err("there is no clipboard here. Type the path of the file".into());
    };
    let programs = Programs {
        path: None,
        limit: LIMIT,
    };
    programs.ask(system).await
}

/// How they are found, and how long one may take.
struct Programs {
    path: Option<OsString>,
    limit: Duration,
}

impl Programs {
    async fn ask(&self, system: System) -> Result<Copied, String> {
        match system {
            System::Wayland => {
                let kinds = self
                    .run(&["wl-paste", "--list-types"], "wl-clipboard")
                    .await?;
                let one = |kind| ["wl-paste", "--no-newline", "--type", kind];
                match kind(&kinds) {
                    Some(kind) => Ok(of(kind, self.run(&one(kind), "wl-clipboard").await?)),
                    None => Ok(Copied::Nothing),
                }
            }
            System::X11 => {
                let one = |kind| ["xclip", "-selection", "clipboard", "-o", "-t", kind];
                let kinds = self.run(&one("TARGETS"), "xclip").await?;
                match kind(&kinds) {
                    Some(kind) => Ok(of(kind, self.run(&one(kind), "xclip").await?)),
                    None => Ok(Copied::Nothing),
                }
            }
            System::Mac => {
                let script = "the clipboard as «class PNGf»";
                let picture = self.run(&["osascript", "-e", script], "osascript").await?;
                if !picture.is_empty() {
                    return Ok(Copied::Picture(hex(&picture).ok_or(NO_PICTURE)?));
                }
                Ok(text(self.run(&["pbpaste"], "pbpaste").await?))
            }
            System::Windows => {
                let options = [
                    "powershell.exe",
                    "-NoProfile",
                    "-NonInteractive",
                    "-STA",
                    "-Command",
                ];
                let said = self
                    .run(&[&options[..], &[POWERSHELL]].concat(), "PowerShell")
                    .await?;
                let (kind, content) = said.trim_ascii().split_at_checked(1).unwrap_or_default();
                let content = STANDARD.decode(content).map_err(|_| NO_PICTURE)?;
                Ok(match kind {
                    b"P" => Copied::Picture(content),
                    _ => text(content),
                })
            }
        }
    }

    /// What it prints. Nothing when it failed, which is how they say that there is nothing of the kind.
    async fn run(&self, program: &[&str], package: &str) -> Result<Vec<u8>, String> {
        let (name, args) = program.split_first().ok_or(NO_PICTURE)?;
        let mut command = Command::new(name);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        crate::process::scrub(&mut command);
        if let Some(path) = &self.path {
            command.env("PATH", path);
        }
        let mut child = command.spawn().map_err(|error| match error.kind() {
            ErrorKind::NotFound => {
                format!("to paste pictures, install {package}. Or drop the file here")
            }
            _ => format!("{name} did not start: {error}"),
        })?;
        let read = async {
            let mut out = Vec::new();
            if let Some(stdout) = child.stdout.take() {
                let read = stdout.take(MAX_OUTPUT + 1).read_to_end(&mut out).await;
                read.map_err(|error| error.to_string())?;
            }
            if out.len() as u64 > MAX_OUTPUT {
                return Err("what you copied is too large".into());
            }
            let ended = child.wait().await.map_err(|error| error.to_string())?;
            Ok(if ended.success() { out } else { Vec::new() })
        };
        let read = tokio::time::timeout(self.limit, read).await;
        read.unwrap_or_else(
            |_| Err("the program that holds what you copied does not answer".into()),
        )
    }
}

/// The best of the kinds that are offered, one on each line.
fn kind(offered: &[u8]) -> Option<&'static str> {
    const KINDS: [&str; 8] = [
        "image/png",
        "image/jpeg",
        "image/webp",
        "image/gif",
        "text/plain;charset=utf-8",
        "UTF8_STRING",
        "text/plain",
        "STRING",
    ];
    let offered = String::from_utf8_lossy(offered);
    let is_offered = |kind: &&&str| offered.lines().any(|line| line.trim() == **kind);
    KINDS.iter().find(is_offered).copied()
}

fn of(kind: &str, content: Vec<u8>) -> Copied {
    match kind.starts_with("image/") {
        true if !content.is_empty() => Copied::Picture(content),
        true => Copied::Nothing,
        false => text(content),
    }
}

fn text(content: Vec<u8>) -> Copied {
    match content.is_empty() {
        true => Copied::Nothing,
        false => Copied::Text(String::from_utf8_lossy(&content).into_owned()),
    }
}

/// `«data PNGf89504E47…»`
fn hex(said: &[u8]) -> Option<Vec<u8>> {
    let said = std::str::from_utf8(said).ok()?.trim();
    let digits = said.strip_prefix("«data PNGf")?.strip_suffix('»')?;
    let digits: Option<Vec<u8>> = digits
        .chars()
        .map(|c| Some(c.to_digit(16)? as u8))
        .collect();
    let (pairs, rest) = digits.as_deref()?.as_chunks::<2>();
    rest.is_empty()
        .then(|| pairs.iter().map(|[high, low]| high << 4 | low).collect())
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// Programs that are only scripts of ours.
    fn programs(scripts: &[(&str, &str)]) -> (tempfile::TempDir, Programs) {
        let dir = tempfile::tempdir().unwrap();
        for (name, script) in scripts {
            let file = dir.path().join(name);
            std::fs::write(&file, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = std::env::join_paths([dir.path(), "/usr/bin".as_ref(), "/bin".as_ref()]);
        // The real ones of this computer must not be found.
        let path = if scripts.is_empty() {
            dir.path().into()
        } else {
            path.unwrap()
        };
        let limit = Duration::from_secs(20);
        (
            dir,
            Programs {
                path: Some(path),
                limit,
            },
        )
    }

    #[tokio::test]
    async fn a_picture_counts_before_text() {
        let wayland = r#"case "$*" in
            --list-types) printf 'text/plain\ntext/html\nimage/jpeg\nimage/png\n' ;;
            *image/png) printf 'a\0b' ;;
            esac"#;
        let x11 = r#"case "$*" in
            *TARGETS) printf 'TIMESTAMP\nTARGETS\nimage/png\nUTF8_STRING\n' ;;
            *image/png) printf 'a\0b' ;;
            esac"#;
        let mac = "printf '\u{ab}data PNGf610062\u{bb}\\n'";
        let windows = "echo PYQBi";
        for (system, name, script) in [
            (System::Wayland, "wl-paste", wayland),
            (System::X11, "xclip", x11),
            (System::Mac, "osascript", mac),
            (System::Windows, "powershell.exe", windows),
        ] {
            let (_dir, programs) = programs(&[(name, script)]);
            let copied = programs.ask(system).await;
            assert_eq!(copied, Ok(Copied::Picture(b"a\0b".to_vec())), "{system:?}");
        }
    }

    #[tokio::test]
    async fn text_is_taken_when_no_picture_was_copied() {
        let wayland = r#"case "$*" in
            --list-types) printf 'text/plain;charset=utf-8\ntext/plain\n' ;;
            *charset=utf-8) printf 'gr\303\274n' ;;
            esac"#;
        let x11 = r#"case "$*" in
            *TARGETS) printf 'STRING\nUTF8_STRING\n' ;;
            *UTF8_STRING) printf 'gr\303\274n' ;;
            esac"#;
        for (system, scripts) in [
            (System::Wayland, vec![("wl-paste", wayland)]),
            (System::X11, vec![("xclip", x11)]),
            (
                System::Mac,
                vec![
                    ("osascript", "exit 1"),
                    ("pbpaste", r"printf 'gr\303\274n'"),
                ],
            ),
            (System::Windows, vec![("powershell.exe", "echo TZ3LDvG4=")]),
        ] {
            let (_dir, programs) = programs(&scripts);
            assert_eq!(
                programs.ask(system).await,
                Ok(Copied::Text("grün".into())),
                "{system:?}"
            );
        }
    }

    #[tokio::test]
    async fn an_empty_clipboard_is_no_error() {
        for (system, scripts) in [
            (
                System::Wayland,
                vec![("wl-paste", "echo 'Nothing is copied' >&2; exit 1")],
            ),
            (System::X11, vec![("xclip", "exit 1")]),
            (System::Mac, vec![("osascript", "exit 1"), ("pbpaste", "")]),
            (System::Windows, vec![("powershell.exe", "echo T")]),
        ] {
            let (_dir, programs) = programs(&scripts);
            assert_eq!(
                programs.ask(system).await,
                Ok(Copied::Nothing),
                "{system:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_missing_program_is_named() {
        for (system, package) in [(System::Wayland, "wl-clipboard"), (System::X11, "xclip")] {
            let (_dir, programs) = programs(&[]);
            let why = programs.ask(system).await.unwrap_err();
            assert!(why.contains(&format!("install {package}.")), "{why}");
        }
    }

    #[tokio::test]
    async fn output_without_an_end_is_cut_off() {
        let endless = r#"case "$*" in --list-types) echo image/png ;; *) cat /dev/zero ;; esac"#;
        let (_dir, programs) = programs(&[("wl-paste", endless)]);
        let why = programs.ask(System::Wayland).await.unwrap_err();
        assert!(why.contains("too large"), "{why}");
    }

    #[tokio::test]
    async fn a_program_that_does_not_answer_is_ended() {
        let (dir, mut programs) = programs(&[("wl-paste", "echo $$ > \"$0.pid\"; exec sleep 600")]);
        programs.limit = Duration::from_millis(300);
        let why = programs.ask(System::Wayland).await.unwrap_err();
        assert!(why.contains("does not answer"), "{why}");
        let pid = std::fs::read_to_string(dir.path().join("wl-paste.pid")).unwrap();
        let pid: i32 = pid.trim().parse().unwrap();
        for _ in 0..200 {
            // SAFETY: signal 0 only asks whether the process is there.
            if unsafe { libc::kill(pid, 0) } != 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("it still runs");
    }

    #[test]
    fn the_system_is_known_by_its_variables() {
        let of = |set: &'static [&str]| system(|name| set.contains(&name));
        assert_eq!(
            of(&["WSL_DISTRO_NAME", "WAYLAND_DISPLAY"]),
            Some(System::Windows)
        );
        #[cfg(target_os = "linux")]
        {
            assert_eq!(of(&["WAYLAND_DISPLAY", "DISPLAY"]), Some(System::Wayland));
            assert_eq!(of(&["DISPLAY"]), Some(System::X11));
            assert_eq!(of(&[]), None);
        }
    }
}
