//! How full a conversation is, and how much of it stays when it is shortened. The shares are those of
//! opencode's `packages/core/src/session/compaction.ts` (Copyright (c) 2025 opencode, MIT, see
//! `licenses/opencode.txt`).

use crate::protocol::{Capabilities, Usage};

/// Kept free of the window, or as much as the model's longest answer if that is less.
const ANSWER: usize = 16_000;
/// Kept free of the window in any case: a single step can add that much.
const FREE_PERCENT: usize = 15;
/// Tokens of the newest part that stay word for word.
const KEEP: usize = 15_000;
/// So many tokens before the limit a summary is begun in the background. Writing one takes up to a
/// minute, and in that time large files can come in.
const LEAD: usize = 60_000;
/// With less than this between two summaries the second one would cover little that is new.
const SHORTEST_LEAD: usize = 15_000;
/// The most that may follow a summary written ahead and still stay beside it.
const FOLLOWS_PERCENT: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Room {
    /// Tokens from which on a conversation is shortened before the next request.
    pub limit: usize,
    /// Tokens of its newest part that stay word for word.
    pub keep: usize,
    /// Tokens that may follow a summary written ahead.
    pub follows: usize,
    /// Nobody waits for a summary written ahead, but a computer that also answers would be slower.
    ahead: bool,
}

impl Room {
    pub fn of(caps: &Capabilities) -> Self {
        let window = caps.context_window as usize;
        let answer = ANSWER.min(caps.max_output as usize);
        let free = (window * FREE_PERCENT / 100).max(answer).min(window / 2);
        let limit = window - free;
        Self {
            limit,
            keep: KEEP.min(limit / 4),
            follows: limit * FOLLOWS_PERCENT / 100,
            ahead: !caps.local,
        }
    }

    /// How much of what the user attached before that still goes along after a summary.
    pub fn files(&self) -> usize {
        self.limit / 4
    }

    /// The size from which on a summary is written ahead, in a conversation that had `began` tokens after
    /// it was last shortened. `None` where that is not worth it.
    pub fn ahead_from(&self, began: usize) -> Option<usize> {
        let lead = LEAD.min(self.limit.saturating_sub(began) / 2);
        (self.ahead && lead >= SHORTEST_LEAD).then(|| self.limit - lead)
    }
}

/// How many bytes a token has in one conversation, in hundredths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Density(usize);

impl Density {
    /// Code, lists of numbers, many languages. Never less than there really is.
    pub const DENSE: Self = Self(200);
    pub const PLAIN: Self = Self(400);

    /// From a part whose tokens a provider has counted.
    pub fn of(bytes: usize, tokens: usize) -> Self {
        let counted = bytes.saturating_mul(100).checked_div(tokens);
        Self(counted.map_or(Self::PLAIN.0, |found| {
            found.clamp(Self::DENSE.0, Self::PLAIN.0)
        }))
    }

    pub fn tokens(self, bytes: usize) -> usize {
        bytes.saturating_mul(100).div_ceil(self.0)
    }

    pub fn bytes(self, tokens: usize) -> usize {
        tokens.saturating_mul(self.0) / 100
    }
}

/// What a provider has counted, and which part of the conversation that was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Measured {
    /// So many messages were in that request.
    pub messages: usize,
    /// Instructions and tools are among them.
    pub tokens: usize,
    /// The same of the first request since the conversation was last shortened.
    pub began: usize,
}

impl Measured {
    /// After one more request. `None` when the provider did not count.
    pub fn next(before: Option<Self>, messages: usize, usage: Usage) -> Option<Self> {
        let sent = usage.input_tokens + usage.cache_read_tokens + usage.cache_write_tokens;
        let tokens = usize::try_from(sent).ok().filter(|tokens| *tokens > 0)?;
        Some(Self {
            messages,
            tokens,
            began: before.map_or(tokens, |before| before.began),
        })
    }

    /// After the conversation was shortened to this.
    pub fn anew(messages: usize, tokens: usize) -> Self {
        Self {
            messages,
            tokens,
            began: tokens,
        }
    }

    /// After so many of its messages were left out, in which there was next to nothing.
    pub fn earlier_by(self, messages: usize) -> Self {
        let messages = self.messages.saturating_sub(messages);
        Self { messages, ..self }
    }

    /// After so many bytes were taken out of it, at the least that they can have been.
    pub fn without(self, bytes: usize) -> Self {
        let tokens = self.tokens.saturating_sub(bytes / 4);
        Self { tokens, ..self }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(window: u32, max_output: u32) -> Room {
        Room::of(&Capabilities {
            context_window: window,
            max_output,
            local: false,
        })
    }

    #[test]
    fn the_limit_and_what_stays_follow_the_window() {
        let sizes = |window, answer| {
            let room = room(window, answer);
            (room.limit, room.keep)
        };
        assert_eq!(sizes(8_192, 2_048), (6_144, 1_536));
        assert_eq!(sizes(32_768, 8_192), (24_576, 6_144));
        assert_eq!(sizes(65_536, 64_000), (49_536, 12_384));
        assert_eq!(sizes(128_000, 32_000), (108_800, 15_000));
        assert_eq!(sizes(200_000, 64_000), (170_000, 15_000));
        assert_eq!(sizes(1_000_000, 128_000), (850_000, 15_000));
    }

    #[test]
    fn a_model_that_answers_as_long_as_its_window_still_has_room_for_a_question() {
        assert_eq!(room(8_192, 8_192).limit, 4_096);
    }

    #[test]
    fn a_summary_is_begun_ahead_only_where_much_comes_between_two() {
        assert_eq!(room(8_192, 2_048).ahead_from(3_000), None);
        assert_eq!(room(32_768, 8_192).ahead_from(5_000), None);
        assert_eq!(room(128_000, 32_000).ahead_from(12_000), Some(60_400));
        assert_eq!(room(200_000, 64_000).ahead_from(12_000), Some(110_000));
        assert_eq!(room(1_000_000, 64_000).ahead_from(12_000), Some(790_000));
        // After a shortening that left most of it there.
        assert_eq!(room(200_000, 64_000).ahead_from(150_000), None);
        let local = Room::of(&Capabilities {
            context_window: 200_000,
            max_output: 64_000,
            local: true,
        });
        assert_eq!(local.ahead_from(12_000), None);
    }

    #[test]
    fn the_density_is_what_was_counted_but_never_out_of_reason() {
        let tokens = |bytes, tokens| Density::of(bytes, tokens).tokens(3_000);
        assert_eq!(tokens(30_000, 10_000), 1_000);
        assert_eq!(tokens(1_000, 10_000), 1_500, "never under two bytes");
        assert_eq!(tokens(90_000, 10_000), 750, "never over four");
        assert_eq!(tokens(30_000, 0), 750, "nobody has counted");
        assert_eq!(Density::of(30_000, 10_000).bytes(1_000), 3_000);
    }

    #[test]
    fn where_a_conversation_began_is_kept_until_it_is_shortened() {
        let usage = |read| Usage {
            input_tokens: 1_000,
            cache_read_tokens: read,
            ..Usage::default()
        };
        let first = Measured::next(None, 1, usage(4_000));
        let second = Measured::next(first, 3, usage(9_000)).unwrap();
        assert_eq!(
            (second.messages, second.tokens, second.began),
            (3, 10_000, 5_000)
        );
        let third = Measured::next(Some(Measured::anew(2, 7_000)), 4, usage(8_000)).unwrap();
        assert_eq!((third.tokens, third.began), (9_000, 7_000));
        assert_eq!(Measured::next(first, 3, Usage::default()), None);
        assert_eq!(second.without(4_000).tokens, 9_000);
    }
}
