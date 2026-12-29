//! Writing a message in the user's own editor.
//! Translated from opencode, `packages/cli-rs/crates/ui/src/prompt_input/editor.rs`.

use std::io::Write;

use super::chat::Chat;
use super::repl::refusal;
use crate::{Error, Result, process};

/// Sent alone, or with the words to begin with.
const EDITOR: &str = "/editor";

/// The words to begin with, if this message asks for the editor.
pub(super) fn asked(message: &str) -> Option<String> {
    let words = message.strip_prefix(EDITOR)?;
    let is_other = |c: char| !c.is_whitespace();
    (!words.starts_with(is_other)).then(|| words.trim().to_owned())
}

/// The command that the user has set for this.
fn chosen(get: impl Fn(&str) -> Option<String>) -> Result<String> {
    let set = ["VISUAL", "EDITOR"].into_iter().find_map(get);
    set.filter(|command| !command.trim().is_empty())
        .ok_or_else(|| {
            Error::Config(
                "set $VISUAL or $EDITOR to the editor you like, for example: export EDITOR=nano"
                    .into(),
            )
        })
}

/// What the user made of `text`. `None` when nothing is left of it.
async fn edit(command: &str, text: &str) -> Result<Option<String>> {
    // Only its owner can read it, because somebody may have pasted a secret. It goes with this value.
    let mut draft = tempfile::Builder::new();
    let mut draft = draft.prefix("varuna-").suffix(".md").tempfile()?;
    draft.write_all(text.as_bytes())?;
    // An editor on Windows could not write it while it is open here.
    let draft = draft.into_temp_path();
    let mut words = command.split_whitespace();
    let mut editor = process::program(words.next().unwrap_or_default());
    editor.args(words).arg(&draft).kill_on_drop(true);
    let failed = |what: String| Error::Other(format!("{command}: {what}"));
    let status = editor
        .status()
        .await
        .map_err(|error| failed(error.to_string()))?;
    if !status.success() {
        return Err(failed(format!(
            "it ended with {status}, so nothing was taken over"
        )));
    }
    let text = std::fs::read_to_string(&draft)?;
    Ok((!text.trim().is_empty()).then_some(text))
}

impl Chat {
    /// Open the editor with what is in the box, or with `text`.
    pub(super) async fn write_in_editor(&mut self, text: Option<String>) {
        let text = text.unwrap_or_else(|| self.input.text().to_owned());
        let edited = match chosen(|name| std::env::var(name).ok()) {
            Ok(command) => {
                let work = edit(&command, &text);
                self.lend(&command, work).await.and_then(|edited| edited)
            }
            Err(error) => Err(error),
        };
        match edited {
            Ok(Some(text)) => self.input.rewrite(&text),
            Ok(None) => {}
            Err(error) => {
                self.input.rewrite(&text);
                self.say(&refusal(self.paint, &error));
            }
        }
    }

    /// The same while `work` goes on behind it. What it came to, if it is over.
    pub(super) async fn write_beside<T>(
        &mut self,
        text: Option<String>,
        mut work: impl Future<Output = T> + Unpin,
    ) -> Option<T> {
        let mut result = None;
        let editing = self.write_in_editor(text);
        tokio::pin!(editing);
        loop {
            tokio::select! {
                () = &mut editing => return result,
                done = &mut work, if result.is_none() => result = Some(done),
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// An editor that does this to the file `$1`.
    fn editor(script: &str) -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("editor");
        std::fs::write(&file, format!("shift; {script}\n")).unwrap();
        let command = format!("sh {} --wait", file.display());
        (dir, command)
    }

    #[tokio::test]
    async fn what_the_editor_leaves_is_the_message() {
        let (_dir, command) = editor("echo 'and more' >> \"$1\"");
        let edited = edit(&command, "one\n").await.unwrap();
        assert_eq!(edited.as_deref(), Some("one\nand more\n"));
        let (_dir, empties) = editor(": > \"$1\"");
        assert_eq!(edit(&empties, "one").await.unwrap(), None);
    }

    #[tokio::test]
    async fn an_editor_that_fails_is_named_and_the_file_is_gone_and_was_private() {
        let (dir, command) = editor("ls -l \"$1\" > \"$0.seen\"; exit 3");
        let error = edit(&command, "secret").await.unwrap_err().to_string();
        assert!(error.contains("--wait") && error.contains('3'), "{error}");
        let seen = std::fs::read_to_string(dir.path().join("editor.seen")).unwrap();
        assert!(seen.starts_with("-rw-------"), "{seen}");
        let file = seen.split_whitespace().last().unwrap();
        assert!(!std::path::Path::new(file).exists());
        assert!(edit("no-such-editor-here", "x").await.is_err());
    }

    #[test]
    fn only_the_whole_word_asks_for_the_editor() {
        assert_eq!(asked("/editor").as_deref(), Some(""));
        assert_eq!(asked("/editor fix the").as_deref(), Some("fix the"));
        assert_eq!((asked("/editors"), asked("use /editor")), (None, None));
    }

    #[test]
    fn visual_goes_before_editor_and_without_both_the_user_hears_what_to_set() {
        let both = |name: &str| Some(format!("my {name}"));
        assert_eq!(chosen(both).unwrap(), "my VISUAL");
        assert_eq!(
            chosen(|name| both(name).filter(|_| name == "EDITOR")).unwrap(),
            "my EDITOR"
        );
        let error = chosen(|_| None).unwrap_err().to_string();
        assert!(error.contains("export EDITOR"), "{error}");
    }
}
