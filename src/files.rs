//! The pictures and PDFs that the user puts into the messages of a chat. In the text of a message a label
//! such as `[Image 1]` stands for each, so a message stays a text wherever it waits, is given back or is
//! looked up. The chat and the engine hold the same list.
//! The labels are those of opencode, `packages/cli-rs/crates/ui/src/prompt_input/attach.rs` (MIT).

use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::media::Media;
use crate::protocol::Attachment;
use crate::{pdf, session};

#[derive(Clone, Default)]
pub struct Files(Arc<Mutex<Vec<Held>>>);

/// One of them. Its label belongs to it for the whole chat.
#[derive(Clone)]
pub struct Held {
    pub file: Attachment,
    /// What names it in a message of another chat, where its label is none or that of another file.
    name: String,
    /// What the model is told about it.
    pub line: String,
    /// Its content, until it is in the store.
    pub content: Option<Arc<Media>>,
}

impl Files {
    fn list(&self) -> MutexGuard<'_, Vec<Held>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns the label. The same file under the same name keeps the one it has. `path` is empty when it
    /// has none, because it was copied.
    pub fn add(&self, media: Media, path: &str) -> String {
        let mut file = session::attachment(&media);
        let mut list = self.list();
        let is_same = |held: &&Held| (&held.file.file, &held.file.name) == (&file.file, &file.name);
        if let Some(known) = list.iter().find(is_same) {
            return known.file.label.clone();
        }
        let kind = if file.mime == pdf::MIME {
            "PDF "
        } else {
            "Image "
        };
        let number = |held: &Held| held.file.label.strip_prefix(kind)?.parse::<u32>().ok();
        let last = list.iter().filter_map(number).max().unwrap_or(0);
        file.label = format!("{kind}{}", last + 1);
        let label = file.label.clone();
        list.push(Held {
            line: format!("[{label} is {}{}]", file.name, media.size()),
            name: match path {
                "" => "(a pasted picture)".into(),
                _ if path.contains(char::is_whitespace) => format!("@\"{path}\""),
                _ => format!("@{path}"),
            },
            file,
            content: Some(Arc::new(media)),
        });
        label
    }

    /// Those of a chat that is opened again. They are in the store already.
    pub fn bring_back(&self, files: impl IntoIterator<Item = Attachment>) {
        let mut list = self.list();
        for file in files.into_iter().filter(|file| !file.label.is_empty()) {
            if !list.iter().any(|held| held.file.label == file.label) {
                list.push(Held {
                    line: format!("[{} is {}]", file.label, file.name),
                    name: file.name.clone(),
                    file,
                    content: None,
                });
            }
        }
    }

    /// Those whose label is in the text, in the order they come in it.
    pub fn named_in(&self, text: &str) -> Vec<Held> {
        let list = self.list();
        let place = |held: &Held| Some((text.find(&held.file.mark())?, held.clone()));
        let mut found: Vec<_> = list.iter().filter_map(place).collect();
        found.sort_by_key(|(at, _)| *at);
        found.into_iter().map(|(_, held)| held).collect()
    }

    /// The text for the history, which outlives this chat and its labels.
    pub fn unlabelled(&self, text: &str) -> String {
        let named = self.named_in(text).into_iter();
        named.fold(text.into(), |text, held| {
            text.replace(&held.file.mark(), &held.name)
        })
    }

    /// Another chat begins, whose labels mean other files.
    pub fn clear(&self) {
        self.list().clear();
    }

    /// The label that goes on at this place of the text, from its start to its end.
    pub fn around(&self, text: &str, at: usize) -> Option<Range<usize>> {
        let list = self.list();
        list.iter().find_map(|held| {
            let mark = held.file.mark();
            let mut places = text.match_indices(&mark);
            let places = places.find(|(from, _)| (from + 1..from + mark.len()).contains(&at));
            places.map(|(from, _)| from..from + mark.len())
        })
    }

    /// It is in the store now, so its content need not be held any longer.
    pub fn is_stored(&self, label: &str) {
        let mut list = self.list();
        let held = list.iter_mut().filter(|held| held.file.label == label);
        held.for_each(|held| held.content = None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn media(name: &str, content: &[u8], mime: &'static str) -> Media {
        Media {
            name: name.into(),
            bytes: content.to_vec(),
            mime,
            ..Media::default()
        }
    }

    #[test]
    fn each_kind_is_counted_and_the_same_file_keeps_its_label() {
        let files = Files::default();
        let add = |name, content, mime| files.add(media(name, content, mime), name);
        assert_eq!(add("a.png", b"a", "image/png"), "Image 1");
        assert_eq!(add("b.pdf", b"b", pdf::MIME), "PDF 1");
        assert_eq!(add("a.png", b"new", "image/png"), "Image 2");
        assert_eq!(add("a.png", b"a", "image/png"), "Image 1");
    }

    #[test]
    fn numbers_go_on_after_those_of_a_chat_that_is_opened_again() {
        let files = Files::default();
        let old = |label: &str| Attachment {
            label: label.into(),
            ..Attachment::default()
        };
        files.bring_back([old("Image 7"), old("PDF 2"), old("")]);
        assert_eq!(
            files.add(media("a.png", b"a", "image/png"), "a.png"),
            "Image 8"
        );
        assert_eq!(files.named_in("see [PDF 2] and [Image 7]").len(), 2);
    }

    #[test]
    fn a_place_inside_a_label_is_told_from_one_beside_it() {
        let files = Files::default();
        files.add(media("a.png", b"a", "image/png"), "a.png");
        let text = "x[Image 1][Image 1]";
        for (at, label) in [(1, None), (2, Some(1..10)), (9, Some(1..10)), (10, None)] {
            assert_eq!(files.around(text, at), label, "{at}");
        }
        assert_eq!(files.around("[Image 2]", 3), None, "there is none");
    }

    /// `[Image 1]` is another picture in the next chat.
    #[test]
    fn the_history_names_the_file_and_not_its_label() {
        let files = Files::default();
        files.add(media("a.png", b"a", "image/png"), "shots/a.png");
        files.add(media("b c.pdf", b"b", pdf::MIME), "/tmp/b c.pdf");
        files.add(media("pasted", b"c", "image/png"), "");
        assert_eq!(
            files.unlabelled("see [Image 1], [PDF 1] and [Image 2], not [Image 3]"),
            "see @shots/a.png, @\"/tmp/b c.pdf\" and (a pasted picture), not [Image 3]"
        );
    }
}
