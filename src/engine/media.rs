//! Which pictures and PDFs of a conversation go along with a request.
//!
//! The history keeps all of them. What a model does not get is named in its place, so that it neither
//! guesses nor asks why, and the user hears it once.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use tokio_util::sync::CancellationToken;

use super::Engine;
use super::context::tokens;
use super::model::Tier;
use super::size::Room;
use super::team::Gate;
use crate::files::Files;
use crate::media::{self, Media};
use crate::permissions::{Decision, Policy};
use crate::protocol::{Attachment, Enclosed, Message, Takes};
use crate::session::SessionStore;
use crate::tools::Subject;
use crate::workspace::{Workspace, real_path};
use crate::{Error, Result, pdf};

/// Why a file does not go along.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Why {
    /// The model takes none of its kind.
    Kind,
    Room,
    /// What was stored is missing, or is something else now.
    Gone,
}

pub(super) type LeftOut = Vec<(Why, Attachment)>;

/// Leaves the files in `messages` that the model gets, and returns their content by name in the store.
/// `most` is their number. `asked` came with what is worked on. Those always go along, and
/// `Engine::check_attached` has seen to it that they fit.
pub(super) fn gather(
    messages: &mut [Message],
    asked: &[Attachment],
    takes: Takes,
    most: usize,
    load: impl Fn(&Attachment) -> Option<Vec<u8>>,
) -> (HashMap<String, Vec<u8>>, LeftOut) {
    let is_taken = |one: &Attachment| takes.takes(one);
    let room = takes.room.saturating_sub(in_base64(asked));
    let fit = most.saturating_sub(asked.len());
    let own = places(messages, asked);
    let others = all(messages).enumerate();
    let others = others.filter(|(at, one)| !own.contains(at) && is_taken(one));
    let sizes: Vec<usize> = others.map(|(_, one)| in_base64([one])).collect();
    let mut old = match most {
        0 => 0,
        _ => left_out(&sizes, room, fit),
    };
    let (mut contents, mut left) = (HashMap::new(), Vec::new());
    let mut place = 0;
    for message in messages {
        let parts = match message {
            Message::User { text, attachments } => vec![(text, attachments)],
            Message::Tool { results } => results
                .iter_mut()
                .map(|result| (&mut result.content, &mut result.attachments))
                .collect(),
            Message::Assistant { .. } => Vec::new(),
        };
        for (text, attachments) in parts {
            attachments.retain(|one| {
                let is_own = own.contains(&place);
                place += 1;
                let why = if !is_taken(one) || (most == 0 && !is_own) {
                    Why::Kind
                } else if old > 0 && !is_own {
                    old -= 1;
                    Why::Room
                } else if contents.contains_key(&one.file) {
                    return true;
                } else if let Some(bytes) = load(one) {
                    contents.insert(one.file.clone(), bytes);
                    return true;
                } else {
                    Why::Gone
                };
                let name = one.title();
                text.push_str(&match why {
                    Why::Kind => format!(
                        "\n[{name} was not sent, because this model takes no {}. Do not guess what is in \
                         it. Tell the user, who can pick another model with /model or --model.]",
                        kind(one)
                    ),
                    Why::Room => format!(
                        "\n[{name} was left out to save room. Do not describe it from memory; look at it \
                         again if you need to.]"
                    ),
                    Why::Gone => format!("\n[{name} is no longer here.]"),
                });
                left.push((why, one.clone()));
                false
            });
        }
    }
    (contents, left)
}

/// Where these are among all files of the conversation. Of the same file twice it is the later one.
fn places(messages: &[Message], files: &[Attachment]) -> HashSet<usize> {
    let mut left = files.to_vec();
    let mut places = HashSet::new();
    let known: Vec<&Attachment> = all(messages).collect();
    for (at, one) in known.into_iter().enumerate().rev() {
        if let Some(found) = left.iter().position(|wanted| wanted == one) {
            left.swap_remove(found);
            places.insert(at);
        }
    }
    places
}

pub(super) fn count(messages: &[Message]) -> usize {
    all(messages).count()
}

pub(super) fn all(messages: &[Message]) -> impl Iterator<Item = &Attachment> {
    messages.iter().flat_map(attached)
}

pub(super) fn names<'a>(files: impl IntoIterator<Item = &'a Attachment>) -> String {
    let names = files.into_iter().map(Attachment::title);
    names.collect::<Vec<_>>().join(", ")
}

fn attached(message: &Message) -> impl Iterator<Item = &Attachment> {
    let (own, results) = match message {
        Message::User { attachments, .. } => (&attachments[..], &[][..]),
        Message::Tool { results } => (&[][..], &results[..]),
        Message::Assistant { .. } => (&[][..], &[][..]),
    };
    let results = results.iter().flat_map(|result| &result.attachments);
    own.iter().chain(results)
}

fn in_base64<'a>(files: impl IntoIterator<Item = &'a Attachment>) -> usize {
    let sizes = files.into_iter().map(|one| one.bytes.div_ceil(3) * 4);
    sizes.sum()
}

/// How many of the oldest stay behind. Each cut goes lower than it must, so that the next picture does
/// not move it again: what comes before it stays the same, and with it the provider's cache. This is
/// `bound` in opencode's `packages/core/src/session/model-request.ts` (MIT), with its proportions.
fn left_out(sizes: &[usize], room: usize, most: usize) -> usize {
    if most == 0 {
        return sizes.len();
    }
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

/// The files whose labels are in this text, with what a model is told about each. They are stored first.
pub(super) fn named_in(
    text: &str,
    files: &Files,
    store: &SessionStore,
) -> Result<Vec<(String, Attachment)>> {
    let held = files.named_in(text).into_iter();
    held.map(|held| {
        if let Some(content) = &held.content {
            store.put_media(content)?;
            files.is_stored(&held.file.label);
        }
        Ok((held.line, held.file))
    })
    .collect()
}

/// They end the text of the message that the files go with, or of the `task` that has their labels in it.
/// An agent of another vendor is given the place of our copy in `store`, which it can open itself.
pub(super) fn attached_lines(
    attached: &[(String, Attachment)],
    task: Option<&str>,
    store: Option<&SessionStore>,
) -> String {
    let its = attached.iter().filter(|(_, one)| belongs(one, task));
    let lines = its.map(|(line, one)| match store {
        Some(store) => format!(
            "\n\n{line}\nLook at it first. It is this file: {}",
            store.media_path(one).display()
        ),
        None => format!("\n\n{line}"),
    });
    lines.collect()
}

/// Our copies of those that go with this `task`.
pub(super) fn enclosed(
    attached: &[(String, Attachment)],
    task: &str,
    store: &SessionStore,
) -> Vec<Enclosed> {
    let its = attached.iter().map(|(_, one)| one);
    let its = its.filter(|one| belongs(one, Some(task)));
    let copy = |one: &Attachment| Enclosed {
        path: store.media_path(one),
        mime: one.mime.clone(),
    };
    its.map(copy).collect()
}

/// One without a label goes with every task.
fn belongs(one: &Attachment, task: Option<&str>) -> bool {
    one.label.is_empty() || task.is_none_or(|task| task.contains(&one.mark()))
}

/// The user named the file, which is a yes for this one. A rule that denies it still holds.
async fn open(
    policy: Policy,
    workspace: Workspace,
    given: PathBuf,
) -> std::result::Result<Media, String> {
    let name = given.file_name().unwrap_or_default().to_string_lossy();
    let name = name.into_owned();
    // A folder on another computer can take its time.
    let read = tokio::task::spawn_blocking(move || read(&policy, &workspace, &given));
    let bytes = read.await.map_err(|error| error.to_string())??;
    media::prepare(&name, bytes).await
}

fn read(
    policy: &Policy,
    workspace: &Workspace,
    given: &Path,
) -> std::result::Result<Vec<u8>, String> {
    let path = real_path(given).map_err(|error| error.to_string())?;
    let subject = [Subject::Read(path.clone())];
    if let Decision::Deny(why) = policy.decide("read", &subject, workspace) {
        return Err(why.trim_start_matches("read: ").into());
    }
    let found = path.metadata().map_err(|error| error.to_string())?;
    if !found.is_file() {
        return Err("it is no file".into());
    }
    media::check_size(found.len())?;
    let bytes = std::fs::read(&path).map_err(|error| error.to_string())?;
    if !media::is_media(&bytes) {
        return Err(
            "it is no picture (PNG, JPEG, GIF, WebP) and no PDF. Name other files in the task: the \
             model reads them itself"
                .into(),
        );
    }
    Ok(bytes)
}

impl Gate {
    pub fn root(&self) -> &Path {
        self.consent.workspace.root()
    }

    /// Our copy of a file in the chat, if it is still what it was.
    pub fn copy_of(&self, file: &Attachment) -> Option<PathBuf> {
        let store = SessionStore::new(self.consent.workspace.state_dir(), Vec::new());
        store.whole_media(file)
    }

    /// A picture or a PDF that the user wants in a message. The error says why it cannot go along.
    pub async fn open_media(&self, path: &Path) -> std::result::Result<Media, String> {
        let consent = &self.consent;
        let workspace = consent.workspace.clone();
        open(consent.policy.clone(), workspace, path.to_owned()).await
    }
}

impl Engine {
    /// The files with a label in this chat, for one that is opened again.
    pub fn labelled(&self) -> Vec<Attachment> {
        let events = self.session.events().iter();
        let messages = events.filter(|event| event.kind == "user_message");
        let files = messages.flat_map(|event| super::attachments(&event.payload));
        files.filter(|file| !file.label.is_empty()).collect()
    }

    /// A text for agents that are started without this engine: with the places of the files in it.
    pub fn with_files(&self, text: &str) -> Result<String> {
        let files = named_in(text, &self.files, self.session.store())?;
        Ok(text.to_owned() + &attached_lines(&files, None, Some(self.session.store())))
    }

    /// The inner error says why it cannot go along.
    pub(super) async fn open_media(
        &self,
        path: &Path,
        cancel: &CancellationToken,
    ) -> Result<std::result::Result<Media, String>> {
        let one = open(self.policy.clone(), self.workspace.clone(), path.to_owned());
        let one = cancel.run_until_cancelled(one).await;
        one.ok_or(Error::Cancelled)
    }

    /// Files for the next message of the user. An error names the first one that cannot go along, and
    /// then none does.
    pub async fn attach_files(
        &mut self,
        paths: &[PathBuf],
        cancel: &CancellationToken,
    ) -> Result<()> {
        let mut made = Vec::new();
        for path in paths {
            let one = self.open_media(path, cancel).await?;
            made.push(one.map_err(|why| Error::Attached(format!("{}: {why}", path.display())))?);
        }
        let kept = made.iter().map(|one| {
            let stored = self.session.put_media(one)?;
            Ok((one.line(), stored))
        });
        self.attached = kept.collect::<Result<_>>()?;
        Ok(())
    }

    /// Before anything is sent: the model must be able to take what the user attached.
    pub(super) fn check_attached(&self, tier: &Tier) -> Result<()> {
        self.fits(tier, &self.own)
    }

    pub(super) fn fits(&self, tier: &Tier, own: &[Attachment]) -> Result<()> {
        let (spec, takes) = (&tier.spec, tier.backend.takes());
        if own.is_empty() {
            return Ok(());
        }
        if let Some(one) = own.iter().find(|one| !takes.takes(one)) {
            return Err(Error::Attached(format!(
                "{spec} takes no {}, so nothing was sent. Pick another model with /model or --model.",
                kind(one)
            )));
        }
        let (size, room) = (in_base64(own), takes.room);
        if size > room {
            // What a file has on disk, because nobody counts in base64.
            let megabytes = |size: usize| size / 4 * 3 / 1_000_000;
            return Err(Error::Attached(format!(
                "The attached files have {} MB together, and {spec} takes at most {} MB at once. Nothing \
                 was sent.",
                megabytes(size).max(megabytes(room) + 1),
                megabytes(room)
            )));
        }
        let limit = Room::of(&tier.backend.capabilities()).limit;
        if self.overhead + tokens(own) >= limit {
            return Err(too_long(tier, own));
        }
        Ok(())
    }

    /// Says which of `before` the model has no longer in front of it.
    pub(super) fn tell_gone(&mut self, before: Vec<Attachment>) {
        let now: HashSet<&str> = all(&self.messages).map(|one| &one.file[..]).collect();
        let gone = before
            .into_iter()
            .filter(|one| !now.contains(&one.file[..]));
        let gone = gone.map(|one| (Why::Room, one)).collect();
        self.tell_left_out("", &gone);
    }

    /// Once for each file, or for each model that takes none of its kind.
    pub(super) fn tell_left_out(&mut self, spec: &str, left: &LeftOut) {
        for why in [Why::Kind, Why::Room, Why::Gone] {
            let mut new = Vec::new();
            for (_, one) in left.iter().filter(|(other, _)| *other == why) {
                let key = match why {
                    Why::Kind => format!("{spec} {}", kind(one)),
                    _ => one.file.clone(),
                };
                if self.told.insert((why, key)) {
                    new.push(one);
                }
            }
            if why == Why::Kind {
                for one in new {
                    let text = format!(
                        "{spec} takes no {}. It only hears that there are some.",
                        kind(one)
                    );
                    self.live.notice(text);
                }
                continue;
            }
            if !new.is_empty() {
                let names = names(new);
                self.live.notice(match why {
                    Why::Room => format!("The model no longer sees {names}, to save room."),
                    _ => format!(
                        "The model no longer sees {names}: the stored copy is gone or was changed."
                    ),
                });
            }
        }
    }
}

pub(super) fn too_long(tier: &Tier, files: &[Attachment]) -> Error {
    Error::Attached(format!(
        "Too long for {}: {}, with about {} tokens. It can hold {}, and the instructions and tools need a \
         part of that. Attach less, or pick a model with a larger context.",
        tier.spec,
        names(files),
        tokens(files),
        tier.backend.capabilities().context_window
    ))
}

fn kind(one: &Attachment) -> &'static str {
    match one.mime.as_str() {
        pdf::MIME => "PDFs",
        _ => "pictures",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Outcome, ToolResult};

    fn takes(room: usize) -> Takes {
        Takes {
            room,
            ..Takes::default()
        }
    }

    fn attachment(name: &str, bytes: usize) -> Attachment {
        Attachment {
            file: format!("{name}.png"),
            name: name.into(),
            mime: "image/png".into(),
            bytes,
            ..Attachment::default()
        }
    }

    fn shown(name: &str, bytes: usize) -> Message {
        Message::Tool {
            results: vec![ToolResult {
                call_id: name.into(),
                outcome: Outcome::Success,
                content: "[Picture]".into(),
                diff: None,
                data: serde_json::Value::Null,
                attachments: vec![attachment(name, bytes)],
            }],
        }
    }

    fn asked(name: &str, bytes: usize) -> Message {
        Message::User {
            text: "[Picture]".into(),
            attachments: vec![attachment(name, bytes)],
        }
    }

    fn texts(messages: &[Message]) -> Vec<&str> {
        let texts = messages.iter().map(|message| match message {
            Message::Tool { results } => results[0].content.as_str(),
            Message::User { text, .. } => text,
            Message::Assistant { .. } => "",
        });
        texts.collect()
    }

    /// Everything can be read.
    fn load(one: &Attachment) -> Option<Vec<u8>> {
        Some(one.name.clone().into_bytes())
    }

    #[test]
    fn a_model_that_takes_no_pictures_is_told_so_and_gets_none() {
        let blind = Takes {
            pictures: false,
            ..Takes::default()
        };
        for (takes, most) in [(blind, usize::MAX), (takes(100), 0)] {
            let mut messages = [shown("a", 3)];
            let (sent, left) = gather(&mut messages, &[], takes, most, |_| panic!("not needed"));
            assert!(sent.is_empty() && count(&messages) == 0);
            assert!(texts(&messages)[0].contains("[a was not sent, because this model takes no"));
            assert_eq!(left, [(Why::Kind, attachment("a", 3))]);
        }
    }

    #[test]
    fn the_newest_go_along_and_the_oldest_are_named() {
        let mut messages = ["a", "b", "c", "d"].map(|name| shown(name, 30));
        // Each takes 40, so the fourth is too much, and only two fit below three fifths.
        let (sent, left) = gather(&mut messages, &[], takes(150), usize::MAX, load);
        assert_eq!(sent.len(), 2);
        assert_eq!(sent["d.png"], b"d");
        assert_eq!(count(&messages), 2);
        let texts = texts(&messages);
        assert!(texts[1].contains("[b was left out to save room."));
        assert_eq!(texts[2], "[Picture]");
        assert!(left.iter().all(|(why, _)| *why == Why::Room) && left.len() == 2);
    }

    #[test]
    fn what_the_user_asks_about_goes_along_before_anything_else() {
        // It takes 40 of 100, and each of the last three 20.
        let all = || {
            [
                asked("old", 30),
                shown("a", 15),
                asked("own", 30),
                shown("b", 15),
                shown("c", 15),
                shown("d", 15),
            ]
        };
        let own = [attachment("own", 30)];
        let sent = |room: usize, most: usize| {
            let mut sent: Vec<_> = gather(&mut all(), &own, takes(room), most, load)
                .0
                .into_keys()
                .collect();
            sent.sort();
            sent
        };
        assert_eq!(sent(100, 99), ["b.png", "c.png", "d.png", "own.png"]);
        assert_eq!(sent(100, 1), ["own.png"]);
        assert_eq!(sent(10, 0), ["own.png"]);
    }

    #[test]
    fn the_cut_stays_where_it_is_for_the_next_pictures() {
        let cuts: Vec<_> = (1..=9).map(|n| left_out(&vec![40; n], 200, 99)).collect();
        assert_eq!(cuts, [0, 0, 0, 0, 0, 3, 3, 3, 6]);
        let cuts: Vec<_> = (1..=9).map(|n| left_out(&vec![1; n], 200, 4)).collect();
        assert_eq!(cuts, [0, 0, 0, 0, 2, 2, 4, 4, 6]);
        assert_eq!(left_out(&[1, 1, 1], 200, 1), 2, "the newest stays");
        assert_eq!(left_out(&[1, 1, 1], 200, 0), 3);
    }

    #[test]
    fn a_picture_that_is_gone_is_named_and_stops_nothing() {
        let mut messages = [shown("a", 3), shown("b", 3)];
        let load = |one: &Attachment| (one.name == "b").then(|| vec![1]);
        let (sent, left) = gather(&mut messages, &[], takes(100), 9, load);
        assert_eq!(sent.into_keys().collect::<Vec<_>>(), ["b.png"]);
        assert!(texts(&messages)[0].ends_with("[a is no longer here.]"));
        assert_eq!(left, [(Why::Gone, attachment("a", 3))]);
    }
}
