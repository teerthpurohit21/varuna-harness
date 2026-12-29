//! What the user writes while work goes on. It waits here until whoever works has read it, or until the
//! work is over and it becomes the next message.
//! That one key tells it at the next step and another keeps it for later is as in opencode,
//! `packages/tui/src/component/prompt/index.tsx`.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::Notify;
use tokio::sync::mpsc::UnboundedSender;

/// The messages that wait, in the order they were written. The chat and the engine hold the same list.
#[derive(Clone, Default)]
pub struct Pending(Arc<Shared>);

#[derive(Default)]
struct Shared {
    list: Mutex<List>,
    changed: Notify,
}

#[derive(Default)]
struct List {
    messages: VecDeque<Message>,
    /// Somebody reads between two steps, and this says which messages are for them.
    reader: Option<Fits>,
}

type Fits = Box<dyn Fn(&str) -> bool + Send>;

struct Message {
    text: String,
    when: When,
    /// An agent is being told, and its program has not said yes yet.
    on_its_way: bool,
    /// Written before the message that is worked on now.
    older: bool,
}

/// When a message is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// At the next step of whoever works.
    NextStep,
    /// As a message of its own, once this work is over.
    Afterwards,
}

impl List {
    fn is_next(&self, message: &Message) -> bool {
        let fits = |fits: &Fits| fits(&message.text);
        message.when == When::NextStep && self.reader.as_ref().is_some_and(fits)
    }

    fn next(&self) -> Option<usize> {
        self.messages.iter().position(|m| self.is_next(m))
    }

    /// The oldest one that was kept for later although it could be read now.
    fn kept(&self) -> Option<usize> {
        let fits = self.reader.as_ref()?;
        let kept = |m: &Message| m.when == When::Afterwards && fits(&m.text);
        self.messages.iter().position(kept)
    }

    fn on_its_way(&self) -> Option<usize> {
        self.messages.iter().position(|m| m.on_its_way)
    }
}

impl Pending {
    fn list(&self) -> MutexGuard<'_, List> {
        self.0.list.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn add(&self, text: &str, when: When) {
        self.list().messages.push_back(Message {
            text: text.into(),
            when,
            on_its_way: false,
            older: false,
        });
        self.0.changed.notify_waiters();
    }

    /// A newer message is worked on while these still wait.
    pub fn passed(&self) {
        self.list().messages.iter_mut().for_each(|m| m.older = true);
    }

    /// Where it was written: before all that came during its turn, and behind what waited already. It is
    /// not read in the middle of other work.
    pub fn put_back(&self, text: &str) {
        let mut list = self.list();
        let older = list.messages.iter().rposition(|m| m.older);
        let message = Message {
            text: text.into(),
            when: When::Afterwards,
            on_its_way: false,
            older: false,
        };
        list.messages.insert(older.map_or(0, |at| at + 1), message);
    }

    /// The oldest one, for a turn of its own.
    pub fn take_first(&self) -> Option<String> {
        let mut list = self.list();
        let first = list.messages.pop_front()?;
        list.messages.iter_mut().for_each(|m| m.older = false);
        Some(first.text)
    }

    /// The first one with these words is no message any more: the user has it in the box again.
    pub fn forget(&self, text: &str) {
        let mut list = self.list();
        let same = |m: &Message| !m.on_its_way && m.text == text;
        if let Some(at) = list.messages.iter().position(same) {
            list.messages.remove(at);
        }
    }

    /// The newest one that nobody has read yet.
    pub fn take_back(&self) -> Option<String> {
        let mut list = self.list();
        let at = list.messages.iter().rposition(|m| !m.on_its_way)?;
        list.messages.remove(at).map(|m| m.text)
    }

    /// Whether there is one for `hurry`.
    pub fn can_hurry(&self) -> bool {
        self.list().kept().is_some()
    }

    /// The oldest one that was kept for later is read at the next step after all, if somebody reads.
    pub fn hurry(&self) {
        let mut list = self.list();
        let kept = list.kept();
        if let Some(message) = kept.and_then(|at| list.messages.get_mut(at)) {
            message.when = When::NextStep;
        }
        drop(list);
        self.0.changed.notify_waiters();
    }

    /// The work is over. Whatever is left was for that work, so each gets a turn of its own.
    pub fn settle(&self) {
        let mut list = self.list();
        let left = list.messages.iter_mut();
        left.for_each(|message| message.when = When::Afterwards);
    }

    pub fn is_empty(&self) -> bool {
        self.list().messages.is_empty()
    }

    /// Whether somebody reads between two steps now.
    pub fn is_read(&self) -> bool {
        self.list().reader.is_some()
    }

    /// Every message, and when it is read as things are now.
    pub fn all(&self) -> Vec<(String, When)> {
        let list = self.list();
        let when = |message| match list.is_next(message) {
            true => When::NextStep,
            false => When::Afterwards,
        };
        let messages = list.messages.iter();
        messages.map(|m| (m.text.clone(), when(m))).collect()
    }

    /// Somebody works, and reads the messages that fit between two steps until this is dropped.
    pub fn read_by(&self, fits: impl Fn(&str) -> bool + Send + 'static) -> Reader {
        self.list().reader = Some(Box::new(fits));
        Reader(self.clone())
    }
}

pub struct Reader(Pending);

impl Reader {
    pub fn next(&self) -> Option<String> {
        let mut list = self.0.list();
        let at = list.next()?;
        list.messages.remove(at).map(|m| m.text)
    }

    /// The same for an agent, which reads by itself while it works. `read` is told what it has read.
    pub fn inbox(&self, read: UnboundedSender<String>) -> Inbox {
        let pending = self.0.clone();
        Inbox(Arc::new(Reading { pending, read }))
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.0.list().reader = None;
    }
}

/// What the user says to an agent in the middle of its work.
#[derive(Clone)]
pub struct Inbox(Arc<Reading>);

struct Reading {
    pending: Pending,
    read: UnboundedSender<String>,
}

impl Inbox {
    /// Waits for the next message. It is still the user's until `taken`: a run that ends before leaves
    /// it to the next one. Safe to drop at any time.
    pub async fn next(&self) -> String {
        let pending = &self.0.pending;
        loop {
            // Made before the look, so nothing that arrives in between is missed.
            let changed = pending.0.changed.notified();
            {
                let mut list = pending.list();
                if list.on_its_way().is_none()
                    && let Some(at) = list.next()
                    && let Some(message) = list.messages.get_mut(at)
                {
                    message.on_its_way = true;
                    return message.text.clone();
                }
            }
            changed.await;
        }
    }

    /// The agent's program has accepted the message that `next` gave. Call it before anything that the
    /// agent says in return is passed on, because this puts the message into the conversation.
    pub fn taken(&self) {
        let Reading { pending, read } = &*self.0;
        let mut list = pending.list();
        let Some(at) = list.on_its_way() else {
            return;
        };
        if read.is_closed() {
            // The turn is over, and no conversation would have it.
            drop(list);
            return self.refused();
        }
        let Some(Message { text, .. }) = list.messages.remove(at) else {
            return;
        };
        drop(list);
        // Open a moment ago, and the engine reads what is left in there after the run.
        let _ = read.send(text);
        pending.0.changed.notify_waiters();
    }

    /// The agent's program did not accept the message that `next` gave. It waits for the end of the run.
    pub fn refused(&self) {
        let mut list = self.0.pending.list();
        for message in list.messages.iter_mut().filter(|m| m.on_its_way) {
            message.on_its_way = false;
            message.when = When::Afterwards;
        }
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        let mut list = self.pending.list();
        for message in &mut list.messages {
            message.on_its_way = false;
        }
    }
}

impl fmt::Debug for Inbox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Inbox")
    }
}

#[cfg(test)]
mod tests {
    use futures::FutureExt;
    use tokio::sync::mpsc::unbounded_channel;

    use super::*;

    fn pending(messages: &[(&str, When)]) -> Pending {
        let pending = Pending::default();
        messages
            .iter()
            .for_each(|(text, when)| pending.add(text, *when));
        pending
    }

    fn texts(pending: &Pending) -> Vec<String> {
        pending.all().into_iter().map(|(text, _)| text).collect()
    }

    use When::{Afterwards, NextStep};

    #[test]
    fn a_reader_gets_what_is_for_the_next_step_and_nothing_else() {
        let pending = pending(&[
            ("later", Afterwards),
            ("/verify", NextStep),
            ("one", NextStep),
            ("two", NextStep),
        ]);
        let reader = pending.read_by(|text| !text.starts_with('/'));
        let read: Vec<String> = std::iter::from_fn(|| reader.next()).collect();
        assert_eq!(read, ["one", "two"]);
        assert_eq!(texts(&pending), ["later", "/verify"]);
    }

    #[test]
    fn without_a_reader_everything_is_for_afterwards() {
        let pending = pending(&[("one", NextStep)]);
        assert_eq!(pending.all(), [("one".to_owned(), Afterwards)]);
        assert!(!pending.is_read());
        let reader = pending.read_by(|_| true);
        assert_eq!(pending.all(), [("one".to_owned(), NextStep)]);
        drop(reader);
        assert_eq!(pending.all(), [("one".to_owned(), Afterwards)]);
    }

    #[test]
    fn what_is_left_when_the_work_ends_is_not_read_by_the_next_work() {
        let pending = pending(&[("one", NextStep), ("two", NextStep)]);
        pending.settle();
        let reader = pending.read_by(|_| true);
        assert_eq!(reader.next(), None);
        assert_eq!(pending.take_first().as_deref(), Some("one"));
    }

    #[test]
    fn a_message_that_failed_stands_where_it_was_written() {
        let pending = pending(&[("one", Afterwards)]);
        for failed in ["two", "three"] {
            pending.passed();
            pending.put_back(failed);
        }
        assert_eq!(texts(&pending), ["one", "two", "three"]);

        let first = pending.take_first().unwrap();
        pending.add("four", NextStep);
        pending.put_back(&first);
        assert_eq!(texts(&pending), ["one", "two", "three", "four"]);
    }

    #[test]
    fn what_was_read_in_a_failed_turn_stands_between_the_older_and_the_newer() {
        let pending = pending(&[("older", Afterwards)]);
        pending.passed();
        pending.add("newer", Afterwards);
        // The last one that was read comes back first, and the message of the turn at the end.
        for read in ["second", "first", "turn"] {
            pending.put_back(read);
        }
        let all = ["older", "turn", "first", "second", "newer"];
        assert_eq!(texts(&pending), all);
    }

    #[test]
    fn a_message_kept_for_later_can_be_hurried() {
        let pending = pending(&[("/undo", Afterwards), ("one", Afterwards)]);
        assert!(!pending.can_hurry(), "nobody reads");
        let reader = pending.read_by(|text| !text.starts_with('/'));
        assert!(pending.can_hurry());
        pending.hurry();
        assert_eq!(reader.next().as_deref(), Some("one"));
        assert!(!pending.can_hurry(), "a command is not for a model");
    }

    #[tokio::test]
    async fn an_agent_has_a_message_only_once_its_program_took_it() {
        let pending = pending(&[("one", NextStep), ("two", NextStep)]);
        let reader = pending.read_by(|_| true);
        let (read, mut told) = unbounded_channel();
        let inbox = reader.inbox(read);
        assert_eq!(inbox.next().await, "one");
        assert_eq!(inbox.next().now_or_never(), None, "one after the other");
        assert!(told.try_recv().is_err());
        assert_eq!(pending.take_back().as_deref(), Some("two"));
        assert_eq!(pending.take_back(), None, "one is on its way");
        inbox.taken();
        assert_eq!(told.try_recv().unwrap(), "one");
        assert!(pending.is_empty());
    }

    #[tokio::test]
    async fn a_message_that_an_agent_did_not_take_stays_with_the_user() {
        let pending = pending(&[("one", NextStep)]);
        let reader = pending.read_by(|_| true);
        let inbox = reader.inbox(unbounded_channel().0);
        inbox.next().await;
        drop(inbox);
        assert_eq!(pending.take_back().as_deref(), Some("one"));
    }

    #[test]
    fn a_message_that_is_in_the_box_again_does_not_wait_as_well() {
        let pending = pending(&[("one", Afterwards), ("two", NextStep), ("one", Afterwards)]);
        pending.forget("one");
        pending.forget("not there");
        let waits = pending.all().into_iter().map(|(text, _)| text);
        assert_eq!(
            waits.collect::<Vec<_>>(),
            ["two", "one"],
            "the user wrote it twice"
        );
    }

    #[tokio::test]
    async fn a_refused_message_waits_for_the_end_and_the_next_one_is_offered() {
        let pending = pending(&[("one", NextStep), ("two", NextStep)]);
        let reader = pending.read_by(|_| true);
        let inbox = reader.inbox(unbounded_channel().0);
        inbox.next().await;
        inbox.refused();
        let waits = [("one".to_owned(), Afterwards), ("two".to_owned(), NextStep)];
        assert_eq!(pending.all(), waits);
        assert_eq!(inbox.next().now_or_never().as_deref(), Some("two"));
        assert_eq!(pending.take_back().as_deref(), Some("one"));
    }

    #[tokio::test]
    async fn a_message_taken_after_the_turn_stays_with_the_user() {
        let pending = pending(&[("one", NextStep)]);
        let reader = pending.read_by(|_| true);
        let (read, turn) = unbounded_channel();
        let inbox = reader.inbox(read);
        inbox.next().await;
        drop(turn);
        inbox.taken();
        assert_eq!(pending.take_back().as_deref(), Some("one"));
    }

    #[tokio::test]
    async fn an_agent_that_waits_is_told_as_soon_as_something_is_written() {
        let pending = Pending::default();
        let reader = pending.read_by(|_| true);
        let inbox = reader.inbox(unbounded_channel().0);
        let mut next = Box::pin(inbox.next());
        assert_eq!((&mut next).now_or_never(), None);
        pending.add("one", NextStep);
        assert_eq!(next.now_or_never().as_deref(), Some("one"));
    }
}
