//! Context economics: drop what can be fetched again first, then rebuild from a typed packet.

use crate::picture;
use crate::protocol::{Attachment, Message, ToolResult};

/// Of a PDF. Providers count its text and a picture of each page: 1,500 to 4,600 together. Too low is
/// better than too high, which would drop the file before anybody has seen it.
const TOKENS_OF_A_PAGE: usize = 1_500;
/// Keep this many of the newest messages untouched.
const KEEP_RECENT: usize = 8;
const DROPPED: &str = "[output dropped to save space; run the tool again if you need it]";
const MIN_DROP_BYTES: usize = 400;

/// About four characters per token. Real usage from the provider corrects it.
pub fn estimate(messages: &[Message]) -> usize {
    messages.iter().map(size).sum::<usize>() / 4
}

fn size(message: &Message) -> usize {
    match message {
        Message::User { text, attachments } => text.len() + seen(attachments),
        Message::Assistant {
            text,
            calls,
            native,
        } => {
            text.len()
                + calls
                    .iter()
                    .map(|c| c.name.len() + c.arguments.to_string().len())
                    .sum::<usize>()
                + native.as_ref().map_or(0, |n| n.value.to_string().len())
        }
        Message::Tool { results } => results
            .iter()
            .map(|result| result.content.len() + seen(&result.attachments))
            .sum(),
    }
}

/// In characters, like the text.
fn seen(attachments: &[Attachment]) -> usize {
    4 * tokens(attachments)
}

pub(super) fn tokens(files: &[Attachment]) -> usize {
    let each = files
        .iter()
        .map(|one| picture::tokens(one.width, one.height) + one.pages as usize * TOKENS_OF_A_PAGE);
    each.sum()
}

/// Replace old tool output with a marker. Returns the calls whose output was dropped.
pub fn evict(messages: &mut [Message]) -> Vec<String> {
    let end = messages.len().saturating_sub(KEEP_RECENT);
    let mut dropped = Vec::new();
    for message in &mut messages[..end] {
        let Message::Tool { results } = message else {
            continue;
        };
        for result in results
            .iter_mut()
            .filter(|r| r.content.len() > MIN_DROP_BYTES || !r.attachments.is_empty())
        {
            result.content = DROPPED.into();
            result.attachments.clear();
            dropped.push(result.call_id.clone());
        }
    }
    dropped
}

pub const COMPACT_PROMPT: &str = "\
Write a handoff for a fresh worker who cannot see this conversation. Use exactly these headings and only facts seen here:
## Goal
## Done (with the evidence for each)
## Files changed
## Decisions and constraints
## Known failures and risks
## Next action
Keep exact paths, names and commands. Do not guess. Under 600 words.";

/// Most of a message that is not an answer, unless there is room to spare.
const SHARE: usize = 4_000;
/// What `cut` adds to a text.
const CUT_MARK: usize = 40;
/// For the line that says how much is left out.
const LEFT_OUT: usize = 60;

/// A plain-text rendering, newest kept when it must be cut. An answer is whole as long as it fits; a
/// long request or tool output does not push it out.
pub fn transcript(messages: &[Message], max_bytes: usize) -> String {
    let mut room = max_bytes.saturating_sub(LEFT_OUT);
    let mut parts: Vec<String> = Vec::new();
    let mut shortened: Vec<(usize, String)> = Vec::new();
    let mut left_out = messages.len();
    for message in messages.iter().rev() {
        let text = render(message);
        let share = match message {
            Message::Assistant { .. } => room,
            _ => room.min(SHARE),
        };
        let shown = shorten(&text, share);
        if room < CUT_MARK + LEFT_OUT || shown.is_empty() {
            break;
        }
        room = room.saturating_sub(shown.len() + 2);
        if shown != text && matches!(message, Message::User { .. }) {
            shortened.push((parts.len(), text));
        }
        parts.push(shown);
        left_out -= 1;
    }
    for (at, text) in shortened {
        let more = shorten(&text, parts[at].len() + room);
        if let Some(added) = more.len().checked_sub(parts[at].len()) {
            room -= added;
            parts[at] = more;
        }
    }
    if left_out > 0 {
        let s = if left_out == 1 { " is" } else { "s are" };
        parts.push(format!("[{left_out} earlier message{s} left out]"));
    }
    parts.reverse();
    parts.join("\n\n")
}

/// At most `max` bytes, with the mark that says so when it is cut.
fn shorten(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    super::prompt::cut(text, max.saturating_sub(CUT_MARK))
}

fn render(message: &Message) -> String {
    match message {
        Message::User { text, .. } => format!("USER: {text}"),
        Message::Assistant { text, calls, .. } => {
            let calls: String = calls
                .iter()
                .map(|c| format!("\nCALL {} {}", c.name, c.arguments))
                .collect();
            format!("ASSISTANT: {text}{}", shorten(&calls, SHARE))
        }
        Message::Tool { results } => results
            .iter()
            .map(render_result)
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

fn render_result(result: &ToolResult) -> String {
    format!("RESULT ({:?}): {}", result.outcome, result.content)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Outcome;

    fn tool(content: String) -> Message {
        Message::Tool {
            results: vec![ToolResult {
                call_id: "c".into(),
                outcome: Outcome::Success,
                content,
                diff: None,
                data: serde_json::Value::Null,
                attachments: Vec::new(),
            }],
        }
    }

    #[test]
    fn evicts_only_old_large_output() {
        let mut messages = vec![tool("x".repeat(5000)), tool("small".into())];
        messages.extend((0..KEEP_RECENT).map(|_| tool("y".repeat(5000))));
        let before = estimate(&messages);
        assert_eq!(evict(&mut messages), ["c"]);
        assert!(estimate(&messages) < before);
        assert!(evict(&mut messages).is_empty());
    }

    #[test]
    fn an_old_picture_is_counted_and_dropped_however_short_its_text() {
        let mut messages = vec![tool("[Picture a.png]".into())];
        let Message::Tool { results } = &mut messages[0] else {
            unreachable!()
        };
        results[0].attachments.push(crate::protocol::Attachment {
            file: "f.png".into(),
            name: "a.png".into(),
            mime: "image/png".into(),
            width: 2_000,
            height: 1_400,
            ..Default::default()
        });
        assert!(estimate(&messages) >= 72 * 50);
        messages.extend((0..KEEP_RECENT).map(|_| tool("small".into())));
        assert_eq!(evict(&mut messages), ["c"]);
        assert!(estimate(&messages) < 100);
    }

    fn user(text: impl Into<String>) -> Message {
        Message::user(text)
    }

    fn assistant(text: impl Into<String>) -> Message {
        Message::Assistant {
            text: text.into(),
            calls: Vec::new(),
            native: None,
        }
    }

    #[test]
    fn a_long_answer_is_carried_whole_and_tool_output_is_not() {
        let answer = format!("{} the end", "word ".repeat(2_000));
        let messages = [
            tool("log ".repeat(2_000)),
            user("explain it"),
            assistant(answer.clone()),
        ];
        let text = transcript(&messages, 16_000);
        assert!(text.contains(&answer) && text.contains("USER: explain it"));
        assert!(text.contains("[cut: "), "the output is not whole: {text}");
        assert!(text.len() <= 16_000, "{}", text.len());
    }

    #[test]
    fn a_long_note_after_an_answer_does_not_push_the_answer_out() {
        let answer = "word ".repeat(2_000);
        let messages = [
            user("explain it"),
            assistant(answer.clone()),
            user("test: FAILED\n".repeat(2_000)),
        ];
        let text = transcript(&messages, 16_000);
        assert!(text.contains(&answer), "{text}");
        assert!(text.len() <= 16_000, "{}", text.len());
    }

    #[test]
    fn a_long_request_uses_the_room_that_nothing_else_needs() {
        let request = format!("{} the end", "word ".repeat(2_000));
        let messages = [user(request.clone()), assistant("Done.")];
        assert!(transcript(&messages, 16_000).contains(&request));
    }

    #[test]
    fn the_limit_holds_however_the_sizes_fall() {
        let request = "x".repeat(20_000);
        for size in (0..16_100).step_by(7) {
            let messages = [user("one"), assistant("y".repeat(size)), user(&request)];
            let length = transcript(&messages, 16_000).len();
            assert!(length <= 16_000, "{size}: {length}");
        }
    }

    #[test]
    fn what_does_not_fit_is_cut_and_what_is_left_out_is_said() {
        let messages = [
            user("one"),
            assistant("two"),
            user("three"),
            assistant("word ".repeat(1_000)),
        ];
        let text = transcript(&messages, 2_000);
        assert!(
            text.starts_with("[3 earlier messages are left out]"),
            "{text}"
        );
        assert!(
            text.contains("ASSISTANT: word") && text.contains("[cut: "),
            "{text}"
        );
        assert!(text.len() <= 2_000, "{}", text.len());
        assert!(!transcript(&messages[..3], 2_000).contains("left out"));
    }

    #[test]
    fn transcript_keeps_the_newest() {
        let messages: Vec<_> = (0..50)
            .map(|i| Message::user(format!("m{i} {}", "z".repeat(100))))
            .collect();
        let text = transcript(&messages, 1_000);
        assert!(text.contains("m49") && !text.contains("m0 "));
    }
}
