//! Which events of a session still count. Going back takes nothing out of the history: an event says
//! from where on the conversation was taken back, and the ones after it say whether it came again.

use super::{Event, Session};

/// Everything from the event with the sequence number `to` was taken back.
pub const WENT_BACK: &str = "went_back";
/// The last of those came back.
pub const CAME_AGAIN: &str = "came_again";

/// The session as it is after all that was taken back.
pub struct Now<'a> {
    /// The events that count, in order. What it cost is not among the things that can be taken back,
    /// so costs are counted over all events of the session.
    pub events: Vec<&'a Event>,
    /// The events that do not.
    pub gone: Vec<&'a Event>,
    /// Each going back that can still be cancelled, the last one at the end.
    pub open: Vec<&'a Event>,
}

/// What going back and forward did to each event of a session.
struct Walk<'a> {
    /// It is part of the conversation.
    counts: Vec<bool>,
    /// What it did to the files is still there, for all that is known.
    in_files: Vec<bool>,
    /// Each going back that can still be cancelled, with the events that it took back.
    open: Vec<(&'a Event, Vec<usize>)>,
}

impl<'a> Walk<'a> {
    fn of(events: &'a [Event]) -> Self {
        let mut counts = vec![true; events.len()];
        let mut in_files = counts.clone();
        let mut open: Vec<(&Event, Vec<usize>)> = Vec::new();
        for (at, event) in events.iter().enumerate() {
            match event.kind.as_str() {
                WENT_BACK => {
                    let to = event.payload["to"].as_u64().unwrap_or(u64::MAX);
                    let taken = (0..at).filter(|at| counts[*at] && events[*at].sequence >= to);
                    let taken: Vec<usize> = taken.collect();
                    let left_files = event.payload["with_files"] == false || left_some(event);
                    for at in &taken {
                        (counts[*at], in_files[*at]) = (false, left_files);
                    }
                    open.push((event, taken));
                }
                CAME_AGAIN => {
                    let (_, taken) = open.pop().unzip();
                    for at in taken.into_iter().flatten() {
                        (counts[at], in_files[at]) = (true, true);
                    }
                }
                // The conversation goes on from here, on another way.
                "user_message" => open.clear(),
                _ => {}
            }
        }
        Self {
            counts,
            in_files,
            open,
        }
    }
}

/// Whether what each event did to the files is still in them, for all that is known: a conversation can
/// be taken back without the files, and a file that the user has changed as well stays as it is.
pub fn in_files(events: &[Event]) -> Vec<bool> {
    Walk::of(events).in_files
}

/// Whether some of the files stayed as they were when the conversation went back or came again.
pub fn left_some(event: &Event) -> bool {
    let left = event.payload["left"].as_array();
    left.is_some_and(|left| !left.is_empty())
}

impl<'a> Now<'a> {
    pub fn of(events: &'a [Event]) -> Self {
        let Walk { counts, open, .. } = Walk::of(events);
        let (events, gone): (Vec<_>, Vec<_>) =
            events.iter().zip(counts).partition(|(_, counts)| *counts);
        let only = |list: Vec<(&'a Event, bool)>| list.into_iter().map(|(event, _)| event);
        Self {
            events: only(events).collect(),
            gone: only(gone).collect(),
            open: open.into_iter().map(|(event, _)| event).collect(),
        }
    }
}

impl Session {
    pub fn now(&self) -> Now<'_> {
        Now::of(self.events())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    /// Each word is an event: `<3` goes back to number 3, `>` comes again, and the rest is a message.
    fn session(words: &str) -> Vec<Event> {
        let events = words.split(' ').zip(1..).map(|(word, sequence)| {
            let (kind, payload) = match (word, word.strip_prefix('<')) {
                (_, Some(to)) => (WENT_BACK, json!({"to": to.parse::<u64>().unwrap()})),
                (">", _) => (CAME_AGAIN, Value::Null),
                ("cost", _) => ("cost_recorded", Value::Null),
                _ => ("user_message", json!({"text": word})),
            };
            Event {
                schema_version: 1,
                event_id: String::new(),
                session_id: String::new(),
                sequence,
                recorded_at: chrono::Utc::now(),
                kind: kind.into(),
                payload,
            }
        });
        events.collect()
    }

    fn said(events: &[&Event]) -> String {
        let said = events.iter().filter_map(|e| e.payload["text"].as_str());
        said.collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn what_was_taken_back_counts_no_more_until_it_comes_again() {
        for (words, left, steps) in [
            ("a b c", "a b c", 0),
            ("a b c <3", "a b", 1),
            ("a b c <3 <2", "a", 2),
            ("a b c <3 <2 >", "a b", 1),
            ("a b c <3 <2 > >", "a b c", 0),
            ("a b c <3 <2 > > >", "a b c", 0),
            // All at once, and back in one step as well.
            ("a b c <1", "", 1),
            ("a b c <1 >", "a b c", 0),
        ] {
            let events = session(words);
            let now = Now::of(&events);
            assert_eq!(said(&now.events), left, "{words}");
            assert_eq!(now.open.len(), steps, "{words}");
        }
    }

    #[test]
    fn what_was_done_to_the_files_can_stay_when_the_conversation_goes() {
        let there = |words: &str, back: Value| {
            let mut events = session(words);
            let last = events.iter_mut().rfind(|e| e.kind == WENT_BACK).unwrap();
            last.payload["with_files"] = back["with_files"].clone();
            last.payload["left"] = back["left"].clone();
            let there = in_files(&events);
            let there = events.iter().zip(there).filter(|(_, there)| *there);
            said(&there.map(|(event, _)| event).collect::<Vec<_>>())
        };
        let whole = json!({"with_files": true, "left": []});
        assert_eq!(there("a b <2", whole.clone()), "a");
        assert_eq!(there("a b <2 >", whole.clone()), "a b");
        assert_eq!(there("a b <2 c", whole), "a c");
        assert_eq!(
            there("a b <2", json!({"with_files": false, "left": []})),
            "a b"
        );
        assert_eq!(
            there("a b <2", json!({"with_files": true, "left": ["x"]})),
            "a b"
        );
    }

    #[test]
    fn a_new_message_ends_the_way_forward() {
        let events = session("a b <2 c >");
        let now = Now::of(&events);
        assert_eq!(said(&now.events), "a c");
        assert_eq!(said(&now.gone), "b");
        assert!(now.open.is_empty());

        // The new message can be taken back too, and then only that one comes again.
        let events = session("a b <2 c <4 >");
        assert_eq!(said(&Now::of(&events).events), "a c");
        let events = session("a b <2 c <1");
        assert_eq!(said(&Now::of(&events).events), "");
    }

    #[test]
    fn what_came_after_going_back_stays_when_it_is_cancelled() {
        let events = session("a b <2 cost >");
        let now = Now::of(&events);
        assert_eq!(said(&now.events), "a b");
        assert!(now.events.iter().any(|e| e.kind == "cost_recorded"));
    }
}
