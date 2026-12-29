//! Which pictures of a conversation go along with a request.
//!
//! The history keeps all of them. What a model does not get is named in its place, so that it neither
//! guesses nor asks why.

use std::collections::HashMap;

use crate::protocol::{Attachment, Message};

/// Leaves the pictures in `messages` that the model gets, and returns their content by file. `room` is
/// for all together in base64, and `most` is their number.
pub(super) fn gather(
    messages: &mut [Message],
    room: usize,
    most: usize,
    load: impl Fn(&Attachment) -> Option<Vec<u8>>,
) -> HashMap<String, Vec<u8>> {
    let sizes: Vec<usize> = all(messages).map(|one| in_base64(one.bytes)).collect();
    let mut old = left_out(&sizes, room, most);
    let mut pictures = HashMap::new();
    let results = messages.iter_mut().filter_map(|message| match message {
        Message::Tool { results } => Some(results),
        _ => None,
    });
    for result in results.flatten() {
        let content = &mut result.content;
        result.attachments.retain(|picture| {
            let note = if room == 0 || most == 0 {
                "was not sent, because this model takes no pictures. Do not guess what it shows. \
                 Tell the user, who can pick another model with /model or --model"
            } else if old > 0 {
                old -= 1;
                "was left out to save room. Do not describe it from memory; call the tool again if \
                 you need to see it"
            } else if pictures.contains_key(&picture.file) {
                return true;
            } else if let Some(bytes) = load(picture) {
                pictures.insert(picture.file.clone(), bytes);
                return true;
            } else {
                "is no longer here"
            };
            content.push_str(&format!("\n[{} {note}.]", picture.name));
            false
        });
    }
    pictures
}

pub(super) fn count(messages: &[Message]) -> usize {
    all(messages).count()
}

fn all(messages: &[Message]) -> impl Iterator<Item = &Attachment> {
    let results = messages.iter().filter_map(|message| match message {
        Message::Tool { results } => Some(results),
        _ => None,
    });
    results.flatten().flat_map(|result| &result.attachments)
}

fn in_base64(bytes: usize) -> usize {
    bytes.div_ceil(3) * 4
}

/// How many of the oldest stay behind. Each cut goes lower than it must, so that the next picture does
/// not move it again: what comes before it stays the same, and with it the provider's cache. This is
/// `bound` in opencode's `packages/core/src/session/model-request.ts` (MIT), with its proportions.
fn left_out(sizes: &[usize], room: usize, most: usize) -> usize {
    let fewer = (most / 4 * 3 + most % 4 * 3 / 4).max(1);
    let (mut cut, mut kept) = (0, 0);
    for (index, size) in sizes.iter().enumerate() {
        kept += size;
        if kept <= room && index + 1 - cut <= most {
            continue;
        }
        while kept > room / 5 * 3 || index + 1 - cut > fewer {
            kept -= sizes[cut];
            cut += 1;
        }
    }
    cut
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Outcome, ToolResult};

    fn shown(name: &str, bytes: usize) -> Message {
        Message::Tool {
            results: vec![ToolResult {
                call_id: name.into(),
                outcome: Outcome::Success,
                content: "[Picture]".into(),
                diff: None,
                data: serde_json::Value::Null,
                attachments: vec![Attachment {
                    file: format!("{name}.png"),
                    name: name.into(),
                    mime: "image/png".into(),
                    bytes,
                    width: 1,
                    height: 1,
                }],
            }],
        }
    }

    fn texts(messages: &[Message]) -> Vec<&str> {
        let texts = messages.iter().map(|message| match message {
            Message::Tool { results } => results[0].content.as_str(),
            _ => "",
        });
        texts.collect()
    }

    #[test]
    fn a_model_that_takes_no_pictures_is_told_so_and_gets_none() {
        for (room, most) in [(0, usize::MAX), (100, 0)] {
            let mut messages = [shown("a", 3)];
            let pictures = gather(&mut messages, room, most, |_| panic!("not needed"));
            assert!(pictures.is_empty() && count(&messages) == 0);
            assert!(texts(&messages)[0].contains("[a was not sent, because this model takes no"));
        }
    }

    #[test]
    fn the_newest_go_along_and_the_oldest_are_named() {
        let mut messages = ["a", "b", "c", "d"].map(|name| shown(name, 30));
        // Each takes 40, so the fourth is too much, and only two fit below three fifths.
        let pictures = gather(&mut messages, 150, usize::MAX, |one| {
            Some(one.name.clone().into_bytes())
        });
        assert_eq!(pictures.len(), 2);
        assert_eq!(pictures["d.png"], b"d");
        assert_eq!(count(&messages), 2);
        let texts = texts(&messages);
        assert!(texts[1].contains("[b was left out to save room."));
        assert_eq!(texts[2], "[Picture]");
    }

    #[test]
    fn the_cut_stays_where_it_is_for_the_next_pictures() {
        let cuts: Vec<_> = (1..=9).map(|n| left_out(&vec![40; n], 200, 99)).collect();
        assert_eq!(cuts, [0, 0, 0, 0, 0, 3, 3, 3, 6]);
        let cuts: Vec<_> = (1..=9).map(|n| left_out(&vec![1; n], 200, 4)).collect();
        assert_eq!(cuts, [0, 0, 0, 0, 2, 2, 4, 4, 6]);
        assert_eq!(left_out(&[1, 1, 1], 200, 1), 2, "the newest stays");
    }

    #[test]
    fn a_picture_that_is_gone_is_named_and_stops_nothing() {
        let mut messages = [shown("a", 3), shown("b", 3)];
        let load = |one: &Attachment| (one.name == "b").then(|| vec![1]);
        let pictures = gather(&mut messages, 100, 9, load);
        assert_eq!(pictures.into_keys().collect::<Vec<_>>(), ["b.png"]);
        assert!(texts(&messages)[0].ends_with("[a is no longer here.]"));
    }
}
