//! Pictures and PDFs in the box: files that are dropped on it, whose path is pasted, or that are named with
//! `@`. The path stays until the file has been read, and then a label takes its place. A message is sent
//! only after that, so nothing goes along that the user has not seen.

use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::FuturesUnordered;

use super::chat::{Chat, Did, Seat};
use super::copied::{self, Copied};
use super::dropped;
use super::editor;
use super::input::{Typed, path_of};
use super::line::{Line, Lines};
use super::login;
use super::reply::MARGIN;
use super::text::{self, Row};
use super::ui::{Paint, plain};
use crate::engine::Gate;
use crate::media::{self, Media};
use crate::protocol::Attachment;
use crate::workspace::elsewhere;

/// So many files are listed below the box.
const MAX_LISTED: usize = 4;

/// Stands for what is being taken from the clipboard. Nobody can type it.
const COPIED: &str = "\0copied";
const PASTE_HERE: &str = "here, paste with the key of your terminal, such as ctrl-shift-v";

/// The files that are being read.
#[derive(Default)]
pub struct Reading {
    files: FuturesUnordered<BoxFuture<'static, (String, Found)>>,
    /// The text of each in the box, and what to call it meanwhile.
    texts: Vec<(String, String)>,
    /// The user has pressed Enter. `true` keeps the message for after what runs now.
    send: Option<bool>,
    /// Words with an `@` that are no file for us, so they stay as they are.
    other: Vec<String>,
}

pub(super) enum Found {
    /// Each with the path that the user gave.
    Files(Vec<(String, Media)>),
    /// From the clipboard.
    Picture(Media),
    Text(String),
    /// It names no file.
    Nothing,
    /// Why this file cannot go along.
    Refused(String),
}

impl Reading {
    /// Waits for the next one. Safe to drop at any time.
    pub async fn next(&mut self) -> (String, Found) {
        match self.files.next().await {
            Some(done) => done,
            None => std::future::pending().await,
        }
    }

    fn is_known(&self, word: &str) -> bool {
        let is_it = |text: &String| text == word;
        self.other.iter().any(is_it) || self.texts.iter().any(|(text, _)| is_it(text))
    }
}

/// Each reading of a text is a list of paths. The first one that names only files counts.
async fn read(gate: Gate, readings: Vec<Vec<String>>) -> Found {
    for paths in readings {
        let is_away = |path: &&String| elsewhere(Path::new(path), gate.root()).is_some();
        if let Some(path) = paths.iter().find(is_away) {
            let why = "it is on another computer. Copy it to this one first";
            return Found::Refused(format!("{}: {why}", name(path)));
        }
        if !are_files(&gate, &paths).await {
            continue;
        }
        let mut files = Vec::new();
        for path in paths {
            match gate.open_media(&gate.root().join(&path)).await {
                Ok(file) => files.push((path, file)),
                Err(why) => return Found::Refused(format!("{}: {why}", name(&path))),
            }
        }
        return Found::Files(files);
    }
    Found::Nothing
}

async fn take(copied: impl Future<Output = Result<Copied, String>>) -> Found {
    match copied.await {
        Ok(Copied::Picture(content)) => match media::prepare("pasted", content).await {
            Ok(picture) => Found::Picture(picture),
            Err(why) => Found::Refused(format!("what you copied: {why}")),
        },
        Ok(Copied::Text(text)) => Found::Text(text),
        Ok(Copied::Nothing) => Found::Refused("nothing was copied that can be pasted".into()),
        Err(why) => Found::Refused(why),
    }
}

async fn are_files(gate: &Gate, paths: &[String]) -> bool {
    for path in paths {
        let found = tokio::fs::metadata(gate.root().join(path)).await;
        if !found.is_ok_and(|found| found.is_file()) {
            return false;
        }
    }
    true
}

fn name(path: &str) -> String {
    let name = Path::new(path).file_name();
    plain(&name.map_or(path.into(), |name| name.to_string_lossy()))
}

impl Chat {
    /// Text that was pasted into the box, or typed there by a terminal on which a file was dropped.
    pub(super) fn paste(&mut self, text: &str) {
        let pasted = self.input.paste(text);
        if self.input.is_for_shell() {
            // The command opens the file itself, by its path.
            return;
        }
        let paths = dropped::paths(&pasted, cfg!(windows));
        self.read_files(pasted.trim(), paths);
    }

    /// Ctrl-v. A terminal passes on only text, so what was copied is asked for here. While a question is
    /// open it waits for the answer, like a file that is dropped then.
    pub(super) fn paste_copied(&mut self) {
        match &self.seat {
            Seat::Picking(..) => {}
            Seat::Asked(asked) if asked.panel.is_writing() => self.hint(PASTE_HERE),
            _ => self.take_copied(copied::copied()),
        }
    }

    fn take_copied(
        &mut self,
        copied: impl Future<Output = Result<Copied, String>> + Send + 'static,
    ) {
        if self.reading.is_known(COPIED) {
            return;
        }
        let what = "what you copied".into();
        self.reading.texts.push((COPIED.into(), what));
        let work = async { (COPIED.to_owned(), take(copied).await) };
        self.reading.files.push(Box::pin(work));
    }

    /// `text` in the box names these files, if they exist.
    fn read_files(&mut self, text: &str, paths: Vec<Vec<String>>) {
        let (Some(gate), Some(first)) = (&self.gate, paths.first()) else {
            return;
        };
        let what = match &first[..] {
            [path] => name(path),
            paths => format!("{} files", paths.len()),
        };
        self.reading.texts.push((text.into(), what));
        let work = read(gate.clone(), paths);
        let text = text.to_owned();
        let work = async move { (text, work.await) };
        self.reading.files.push(Box::pin(work));
    }

    /// Words such as `@shot.png`. One that the user may still be typing counts only when `all` do.
    pub(super) fn read_mentions(&mut self, all: bool) {
        for word in self.input.mentions(all) {
            self.read_mention(&word);
        }
    }

    /// The same for a name from the list, which can have blanks in it.
    pub(super) fn read_mention(&mut self, word: &str) {
        let path = path_of(word);
        if media::is_ours(path) && !self.reading.is_known(word) {
            self.read_files(word, vec![vec![path.into()]]);
        }
    }

    fn refused(&mut self, text: &str, why: &str) {
        self.reading.other.push(text.into());
        self.reading.send = None;
        let line = format!("{MARGIN}not attached, so it stays text: {why}");
        self.say(&self.paint.yellow(&line));
    }

    /// Send what is in the box, or keep it for after what runs now. `None` when there is nothing to send
    /// yet: a file is still being read, or the box is empty.
    pub(super) fn send(&mut self, kept: bool) -> Option<Did> {
        self.popup = None;
        if self.input.is_for_shell() {
            // What was pasted before the user began a command.
            self.stop_reading();
        }
        self.read_mentions(true);
        if !self.reading.texts.is_empty() {
            self.reading.send = Some(kept);
            return None;
        }
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        let Typed::Send(message) = self.input.key(&enter) else {
            return None;
        };
        self.reading.other.clear();
        if kept {
            return Some(Did::Kept(message));
        }
        if let Some(words) = editor::asked(&message) {
            return Some(Did::Edit(Some(words)));
        }
        if !self.busy {
            self.pending.passed();
        }
        Some(Did::Sent(message))
    }

    /// Another key after Enter: the message is not finished after all.
    pub(super) fn go_on_writing(&mut self) {
        self.reading.send = None;
    }

    /// Whether something was being read. What names it stays as text.
    pub(super) fn stop_reading(&mut self) -> bool {
        let reading = &mut self.reading;
        reading.send = None;
        reading.files.clear();
        let was_reading = !reading.texts.is_empty();
        let texts = reading.texts.drain(..).map(|(text, _)| text);
        reading.other.extend(texts.filter(|text| text != COPIED));
        was_reading
    }

    pub(super) fn has_read(&mut self, text: &str, found: Found) -> Option<Did> {
        let texts = &mut self.reading.texts;
        if let Some(at) = texts.iter().position(|(other, _)| other == text) {
            texts.remove(at);
        }
        match found {
            // The user may have deleted it meanwhile.
            Found::Files(files)
                if self.input.text().contains(text) && !self.input.is_for_shell() =>
            {
                let held = &self.input.files;
                let labels = files.into_iter().map(|(path, file)| held.add(file, &path));
                let labels: Vec<String> = labels.map(|label| format!("[{label}]")).collect();
                self.input.replace(text, &labels.join(" "));
                self.popup = None;
                // The same word can be there twice.
                let sends = self.reading.send.is_some();
                self.read_mentions(sends);
            }
            Found::Files(_) => {}
            Found::Picture(_) if self.input.is_for_shell() => {
                self.hint("a command takes only text, so the picture was not pasted");
            }
            Found::Picture(picture) => {
                let label = self.input.files.add(picture, "");
                self.input.paste(&format!("[{label}] "));
                self.popup = None;
            }
            Found::Text(text) => {
                self.paste(&text);
                self.suggest();
            }
            Found::Refused(why) if text == COPIED => {
                self.reading.send = None;
                self.say(&self.paint.yellow(&format!("{MARGIN}{why}")));
            }
            Found::Nothing => self.reading.other.push(text.into()),
            Found::Refused(why) => self.refused(text, &why),
        }
        if !self.reading.texts.is_empty() {
            return None;
        }
        self.reading.send.take().and_then(|kept| self.send(kept))
    }

    /// Below the box: the files that go along with what is in it.
    pub(super) fn file_rows(&self, wide: usize, most: usize) -> Vec<Row> {
        let held = match self.input.is_for_shell() {
            true => Vec::new(),
            false => self.input.files.named_in(self.input.text()),
        };
        let held = held.iter().map(|held| facts(&held.file));
        let reading = self.reading.texts.iter();
        let reading = reading.map(|(_, what)| format!("reading {what}"));
        let all: Vec<String> = held.chain(reading).collect();
        let most = most.min(MAX_LISTED);
        let shown = if all.len() > most {
            most.saturating_sub(1)
        } else {
            all.len()
        };
        let more = all.len() - shown;
        let more = (more > 0 && most > 0).then(|| format!("and {more} more"));
        let rows = all.into_iter().take(shown).chain(more);
        let row = |row| Row::new(self.paint.dim(&text::cut(&format!("{MARGIN}{row}"), wide)));
        rows.map(row).collect()
    }

    /// Show our copy of a file with the program that the user has for it.
    pub(super) fn open_file(&mut self, file: &Attachment) {
        let Some(path) = self.gate.as_ref().and_then(|gate| gate.copy_of(file)) else {
            return self.hint("the copy of this file is not here any more");
        };
        if super::clipboard::is_far_away() {
            let line = format!("{MARGIN}it is on the other computer: {}", path.display());
            return self.say(&self.paint.dim(&line));
        }
        login::show(&path.to_string_lossy());
        self.hint(&format!("opening {}", file.name));
    }

    /// The label of a file in a message that was not sent yet.
    pub(super) fn waiting_file(&self) -> Option<String> {
        let waiting = self.pending.all().into_iter().map(|(message, _)| message);
        let mut texts = waiting.chain([self.input.text().to_owned()]);
        texts.find_map(|text| Some(self.input.files.named_in(&text).first()?.file.mark()))
    }
}

/// Below the message they came with, or the step that looked at them.
pub fn lines(paint: Paint, files: &[Attachment]) -> Lines {
    let line = |file: &Attachment| {
        let line = Line::words(paint.dim(&facts(file)));
        line.behind(MARGIN, MARGIN).of_file(file)
    };
    files.iter().map(line).collect()
}

/// `Image 1  bug.png  1440×900  210 KB`
fn facts(file: &Attachment) -> String {
    let parts = [
        plain(&file.label),
        plain(&file.name),
        size(file),
        on_disk(file.bytes),
    ];
    let parts = parts.into_iter().filter(|part| !part.is_empty());
    parts.collect::<Vec<_>>().join("  ")
}

/// `picture 1440×900`
pub fn kind_and_size(file: &Attachment) -> String {
    let kind = if file.width == 0 { "PDF" } else { "picture" };
    format!("{kind} {}", size(file)).trim_end().into()
}

fn size(file: &Attachment) -> String {
    match (file.width, file.pages) {
        (0, 0) => String::new(),
        (0, 1) => "1 page".into(),
        (0, pages) => format!("{pages} pages"),
        (width, _) => format!("{width}×{}", file.height),
    }
}

fn on_disk(bytes: usize) -> String {
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{} KB", bytes / 1_000),
        _ => format!("{:.1} MB", bytes as f64 / 1_000_000.0),
    }
}

#[cfg(test)]
#[path = "attach_tests.rs"]
mod tests;
