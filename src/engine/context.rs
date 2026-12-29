//! What becomes of the messages of a conversation that gets too long: which are emptied, which stay word
//! for word beside a summary, and how they read as text.

use super::{prompt, push_user};
use crate::picture;
use crate::protocol::{Attachment, Message, ToolResult};

/// Of a PDF. Providers count its text and a picture of each page: 1,500 to 4,600 together. Too low is
/// better than too high, which would drop the file before anybody has seen it.
const TOKENS_OF_A_PAGE: usize = 1_500;
/// Keep this many of the newest messages untouched.
const KEEP_RECENT: usize = 8;
const DROPPED: &str = "[output dropped to save space; run the tool again if you need it]";
const MIN_DROP_BYTES: usize = 400;

pub fn estimate(messages: &[Message]) -> usize {
    bytes(messages) / 4
}

pub fn bytes(messages: &[Message]) -> usize {
    messages.iter().map(size).sum()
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

/// The calls whose output can go: it is old, and not among the newest `room` bytes.
pub fn old_outputs(messages: &[Message], room: usize) -> Vec<String> {
    let recent = newest(messages, room).len().max(KEEP_RECENT);
    let old = &messages[..messages.len().saturating_sub(recent)];
    let results = old.iter().flat_map(|message| match message {
        Message::Tool { results } => results.as_slice(),
        _ => &[],
    });
    results
        .filter(|r| r.content.len() > MIN_DROP_BYTES || !r.attachments.is_empty())
        .map(|r| r.call_id.clone())
        .collect()
}

/// Put a marker in the place of what these calls gave. Returns how many bytes that saved.
pub fn drop_outputs(messages: &mut [Message], calls: &[String]) -> usize {
    let before = bytes(messages);
    for message in messages.iter_mut() {
        let Message::Tool { results } = message else {
            continue;
        };
        for result in results.iter_mut().filter(|r| calls.contains(&r.call_id)) {
            result.content = DROPPED.into();
            result.attachments.clear();
        }
    }
    before.saturating_sub(bytes(messages))
}

/// The newest messages, which stay beside a summary: for each of them the most bytes that a result in it
/// may have.
pub type Kept = Vec<Option<usize>>;

/// The most of an older result that stays, as in opencode's `packages/core/src/session/recent-text.ts`
/// (Copyright (c) 2025 opencode, MIT, see `licenses/opencode.txt`).
const OLDER_RESULT: usize = 1_250;

/// The newest messages that fit into `room` bytes, in whole steps: a call is never without its result.
/// When the last step alone is too large, its longest texts are cut.
pub fn newest(messages: &[Message], room: usize) -> Kept {
    let mut start = messages.len();
    let mut used = 0;
    while let Some(begin) = messages[..start]
        .iter()
        .rposition(|m| !matches!(m, Message::Tool { .. }))
    {
        used += bytes(&messages[begin..start]);
        if used > room {
            break;
        }
        start = begin;
    }
    if start < messages.len() {
        return vec![None; messages.len() - start];
    }
    let [.., call, Message::Tool { results }] = messages else {
        return Kept::new();
    };
    let whole = size(call) + results.iter().map(|r| seen(&r.attachments)).sum::<usize>();
    let left = room.checked_sub(whole);
    let most = left.and_then(|left| share(results, left));
    most.map_or_else(Kept::new, |most| vec![None, Some(most)])
}

/// The most bytes that each of these may have so that all of them have no more than `room`. What short
/// ones do not need goes to the long ones.
fn share(results: &[ToolResult], room: usize) -> Option<usize> {
    let mut sizes: Vec<usize> = results.iter().map(|r| r.content.len()).collect();
    sizes.sort_unstable();
    let mut room = room.checked_sub(CUT_MARK * sizes.len())?;
    let mut left = sizes.len();
    for size in sizes {
        let most = room / left;
        if size > most {
            return (most >= MIN_DROP_BYTES).then_some(most);
        }
        room -= size;
        left -= 1;
    }
    None
}

/// Everything after a summary that was written ahead. The newest part of it, up to `room` bytes, is whole;
/// what older tools said is cut.
pub fn all_of(messages: &[Message], room: usize) -> Kept {
    let newest = newest(messages, room);
    let older = messages.len() - newest.len();
    let mut kept = vec![Some(OLDER_RESULT); older];
    kept.extend(newest);
    kept
}

/// The messages of `kept`, as they stay.
fn stay(messages: &[Message], kept: &[Option<usize>]) -> Vec<Message> {
    let start = messages.len().saturating_sub(kept.len());
    let mut messages = messages[start..].to_vec();
    for (message, most) in messages.iter_mut().zip(kept) {
        if let (Message::Tool { results }, Some(most)) = (message, most) {
            for result in results {
                result.content = prompt::cut(&result.content, *most);
            }
        }
    }
    messages
}

pub fn kept_bytes(messages: &[Message], kept: &[Option<usize>]) -> usize {
    bytes(&stay(messages, kept))
}

/// Put `packet` in the place of everything but what is kept.
pub fn replace(
    messages: &mut Vec<Message>,
    packet: &str,
    kept: &[Option<usize>],
    attachments: Vec<Attachment>,
) {
    let stays = stay(messages, kept);
    *messages = vec![Message::User {
        text: packet.into(),
        attachments,
    }];
    for message in stays {
        match message {
            Message::User { text, attachments } => push_user(messages, &text, attachments),
            other => messages.push(other),
        }
    }
}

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
    prompt::cut(text, max.saturating_sub(CUT_MARK))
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
    fn only_old_large_output_goes_and_never_the_newest_part() {
        let mut messages: Vec<Message> = (0..6).flat_map(|_| step(5_000, 100)).collect();
        // Every step has the same two ids here.
        assert_eq!(old_outputs(&messages, 0), ["1", "1"]);
        assert_eq!(old_outputs(&messages, 26_000), ["1"]);
        assert!(old_outputs(&messages, 50_000).is_empty());

        let before = bytes(&messages);
        let saved = drop_outputs(&mut messages[..4], &["1".into()]);
        assert!(saved > 9_000);
        assert_eq!(bytes(&messages), before - saved);
        assert!(old_outputs(&messages, 0).is_empty());
    }

    #[test]
    fn an_old_picture_is_counted_and_dropped_however_short_its_text() {
        let mut messages = vec![tool("[Picture a.png]".into())];
        let Message::Tool { results } = &mut messages[0] else {
            unreachable!()
        };
        results[0].call_id = "pic".into();
        results[0].attachments.push(crate::protocol::Attachment {
            file: "f.png".into(),
            name: "a.png".into(),
            mime: "image/png".into(),
            width: 2_000,
            height: 1_400,
            ..Default::default()
        });
        let large = 4 * 72 * 50;
        assert!(bytes(&messages) >= large);
        messages.extend((0..KEEP_RECENT).map(|_| tool("small".into())));
        let old = old_outputs(&messages, 0);
        assert_eq!(old, ["pic"]);
        assert!(drop_outputs(&mut messages, &old) > large - DROPPED.len());
        assert!(bytes(&messages) < 400);
        assert!(old_outputs(&messages, 0).is_empty());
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

    /// One step: two calls and what they gave.
    fn step(first: usize, second: usize) -> [Message; 2] {
        let call = |id: &str| crate::protocol::ToolCall {
            id: id.into(),
            name: "read".into(),
            arguments: serde_json::json!({}),
        };
        let result = |id: &str, size| ToolResult {
            call_id: id.into(),
            outcome: Outcome::Success,
            content: "x".repeat(size),
            diff: None,
            data: serde_json::Value::Null,
            attachments: Vec::new(),
        };
        [
            Message::Assistant {
                text: String::new(),
                calls: vec![call("1"), call("2")],
                native: None,
            },
            Message::Tool {
                results: vec![result("1", first), result("2", second)],
            },
        ]
    }

    #[test]
    fn the_newest_part_is_made_of_whole_steps() {
        let mut messages = vec![user("fix it")];
        messages.extend([step(1_000, 0), step(1_000, 0)].concat());
        messages.push(assistant("done"));
        for (room, stays) in [(100, 1), (1_100, 3), (2_000, 3), (2_100, 6), (9_000, 6)] {
            let kept = newest(&messages, room);
            assert_eq!(kept, vec![None; stays], "{room}");
        }
        assert!(newest(&[], 100).is_empty());
    }

    #[test]
    fn a_last_step_that_is_too_large_is_cut_where_it_is_longest() {
        let messages = [&[user("fix it")], &step(700, 90_000)[..]].concat();
        let kept = newest(&messages, 5_000);
        assert_eq!(kept.len(), 2);
        assert!(kept_bytes(&messages, &kept) <= 5_000);
        let stays = stay(&messages, &kept);
        let Some(Message::Tool { results }) = stays.last() else {
            panic!("a call needs its result")
        };
        assert_eq!(results[0].content.len(), 700);
        assert!(
            results[1].content.len() > 4_000,
            "{}",
            results[1].content.len()
        );
        assert!(results[1].content.contains("[cut: "));
    }

    #[test]
    fn a_picture_in_the_last_step_stays_and_the_text_beside_it_is_cut() {
        let mut messages = step(700, 90_000).to_vec();
        let picture = Attachment {
            width: 800,
            height: 600,
            ..Attachment::default()
        };
        if let Message::Tool { results } = &mut messages[1] {
            results[0].attachments.push(picture.clone());
        }
        let room = seen(std::slice::from_ref(&picture)) + 5_000;
        let kept = newest(&messages, room);
        assert!(kept_bytes(&messages, &kept) <= room);
        let stays = stay(&messages, &kept);
        let Some(Message::Tool { results }) = stays.last() else {
            panic!("a call needs its result")
        };
        assert_eq!(results[0].attachments, std::slice::from_ref(&picture));
        assert!(results[1].content.contains("[cut: "));
        let no_room = seen(&[picture]);
        assert!(newest(&messages, no_room).is_empty());
    }

    #[test]
    fn nothing_stays_of_what_cannot_be_cut() {
        assert!(newest(&[assistant("a"), user("x".repeat(9_000))], 5_000).is_empty());
        let mut large = step(10, 10);
        if let Message::Assistant { text, .. } = &mut large[0] {
            *text = "x".repeat(9_000);
        }
        assert!(newest(&large, 5_000).is_empty());
    }

    #[test]
    fn after_a_summary_written_ahead_only_older_results_are_cut() {
        let messages = [step(9_000, 100), step(9_000, 100), step(3_000, 100)].concat();
        let kept = all_of(&messages, 4_000);
        let older = Some(OLDER_RESULT);
        assert_eq!(kept, [older, older, older, older, None, None]);
        assert!(kept_bytes(&messages, &kept) < 6_500);
    }

    #[test]
    fn what_stays_follows_the_packet_and_two_messages_of_the_user_become_one() {
        let mut messages = [&[user("one"), assistant("a"), user("two")], &step(5, 5)[..]].concat();
        let calls = messages[3..].to_vec();
        replace(&mut messages, "PACKET", &[None; 3], Vec::new());
        assert_eq!(messages[0], user("PACKET\n\ntwo"));
        assert_eq!(messages[1..], calls);
        replace(&mut messages, "NEXT", &[], Vec::new());
        assert_eq!(messages, [user("NEXT")]);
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
