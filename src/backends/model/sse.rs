//! Server-sent events, decoded from bytes that may be split anywhere.

/// An event larger than this is a broken server, not an answer.
const MAX_PENDING: usize = 16 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Sse {
    line: Vec<u8>,
    data: Option<String>,
    /// The last byte was a CR, so an LF right after it belongs to the same line end.
    after_cr: bool,
    started: bool,
}

impl Sse {
    /// Returns the data of every event this chunk completed. `None` when an event grew past the limit.
    pub(super) fn push(&mut self, chunk: &[u8]) -> Option<Vec<String>> {
        let mut events = Vec::new();
        for &byte in chunk {
            if std::mem::take(&mut self.after_cr) && byte == b'\n' {
                continue;
            }
            match byte {
                b'\n' | b'\r' => {
                    self.after_cr = byte == b'\r';
                    self.end_line(&mut events);
                }
                _ => self.line.push(byte),
            }
        }
        let pending = self.line.len() + self.data.as_ref().map_or(0, String::len);
        (pending <= MAX_PENDING).then_some(events)
    }

    /// The body ended. Servers that skip the last blank line still get their event delivered.
    pub(super) fn finish(&mut self) -> Vec<String> {
        let mut events = Vec::new();
        self.end_line(&mut events);
        events.extend(self.data.take());
        events
    }

    fn end_line(&mut self, events: &mut Vec<String>) {
        // A complete line never ends inside a character, so this only replaces truly invalid bytes.
        let line = String::from_utf8_lossy(&self.line).into_owned();
        self.line.clear();
        let mut line = line.as_str();
        if !std::mem::replace(&mut self.started, true) {
            line = line.strip_prefix('\u{feff}').unwrap_or(line);
        }
        if line.is_empty() {
            events.extend(self.data.take());
            return;
        }
        // Event names repeat what the JSON says, and a line starting with ':' is a comment.
        let value = match line.strip_prefix("data") {
            Some("") => "",
            Some(rest) => match rest.strip_prefix(':') {
                Some(value) => value.strip_prefix(' ').unwrap_or(value),
                None => return,
            },
            None => return,
        };
        match &mut self.data {
            Some(data) => {
                data.push('\n');
                data.push_str(value);
            }
            None => self.data = Some(value.to_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIRE: &str = "\u{feff}: keep-alive\r\nevent: a\r\ndata: {\"t\":\"नमस्ते 🦀\"}\r\n\r\n\
                        id: 7\ndata: one\ndata:two\n\n: ping\n\ndatabase: no\n\rdata\r\r";

    fn expected() -> Vec<String> {
        vec!["{\"t\":\"नमस्ते 🦀\"}".into(), "one\ntwo".into(), "".into()]
    }

    #[test]
    fn every_split_point_gives_the_same_events() {
        let wire = WIRE.as_bytes();
        for at in 0..=wire.len() {
            let mut sse = Sse::default();
            let mut events = sse.push(&wire[..at]).unwrap();
            events.extend(sse.push(&wire[at..]).unwrap());
            assert_eq!(events, expected(), "split at {at}");
        }
    }

    #[test]
    fn one_byte_at_a_time() {
        let mut sse = Sse::default();
        let events: Vec<_> = WIRE
            .bytes()
            .flat_map(|byte| sse.push(&[byte]).unwrap())
            .collect();
        assert_eq!(events, expected());
    }

    #[test]
    fn an_event_without_its_blank_line_survives_the_end() {
        let mut sse = Sse::default();
        assert!(sse.push(b"data: a\ndata: b").unwrap().is_empty());
        assert_eq!(sse.finish(), ["a\nb"]);
        assert!(sse.finish().is_empty());
    }

    #[test]
    fn an_endless_line_is_refused() {
        let mut sse = Sse::default();
        assert!(sse.push(&vec![b'x'; MAX_PENDING + 1]).is_none());
    }
}
