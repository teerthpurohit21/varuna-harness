//! Context economics: drop what can be fetched again first, then rebuild from a typed packet.

use crate::protocol::{Message, ToolResult};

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
        Message::User { text } => text.len(),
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
        Message::Tool { results } => results.iter().map(|r| r.content.len()).sum(),
    }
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
            .filter(|r| r.content.len() > MIN_DROP_BYTES)
        {
            result.content = DROPPED.into();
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

/// A plain-text rendering for the compaction request, newest kept when it must be cut.
pub fn transcript(messages: &[Message], max_bytes: usize) -> String {
    let mut parts = Vec::new();
    let mut used = 0;
    for message in messages.iter().rev() {
        let text = match message {
            Message::User { text } => format!("USER: {text}"),
            Message::Assistant { text, calls, .. } => {
                let calls: String = calls
                    .iter()
                    .map(|c| format!("\nCALL {} {}", c.name, c.arguments))
                    .collect();
                format!("ASSISTANT: {text}{calls}")
            }
            Message::Tool { results } => results
                .iter()
                .map(render_result)
                .collect::<Vec<_>>()
                .join("\n"),
        };
        let text = super::prompt::cut(&text, 4_000);
        if used + text.len() > max_bytes {
            break;
        }
        used += text.len();
        parts.push(text);
    }
    parts.reverse();
    parts.join("\n\n")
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
    fn transcript_keeps_the_newest() {
        let messages: Vec<_> = (0..50)
            .map(|i| Message::User {
                text: format!("m{i} {}", "z".repeat(100)),
            })
            .collect();
        let text = transcript(&messages, 1_000);
        assert!(text.contains("m49") && !text.contains("m0 "));
    }
}
