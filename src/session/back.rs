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

impl<'a> Now<'a> {
    pub fn of(events: &'a [Event]) -> Self {
        let mut counts = vec![true; events.len()];
        // With the events that it took back.
        let mut open: Vec<(&Event, Vec<usize>)> = Vec::new();
        for (at, event) in events.iter().enumerate() {
            match event.kind.as_str() {
                WENT_BACK => {
                    let to = event.payload["to"].as_u64().unwrap_or(u64::MAX);
                    let taken = (0..at).filter(|at| counts[*at] && events[*at].sequence >= to);
                    let taken: Vec<usize> = taken.collect();
                    taken.iter().for_each(|at| counts[*at] = false);
                    open.push((event, taken));
                }
                CAME_AGAIN => {
                    let (_, taken) = open.pop().unzip();
                    let taken = taken.into_iter().flatten();
                    taken.for_each(|at| counts[at] = true);
                }
                // The conversation goes on from here, on another way.
                "user_message" => open.clear(),
                _ => {}
            }
        }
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
