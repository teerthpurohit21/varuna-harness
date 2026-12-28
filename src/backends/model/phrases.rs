//! What providers say in prose when they send no code for it.
//!
//! Adapted from opencode, `packages/ai/src/provider-error.ts` (MIT, Copyright (c) 2025 opencode).

use std::sync::LazyLock;

use regex::{Regex, RegexSet, RegexSetBuilder};

fn set(patterns: &[&str]) -> RegexSet {
    RegexSetBuilder::new(patterns)
        .case_insensitive(true)
        .build()
        .expect("constant patterns")
}

/// The conversation is too long. A throttle that mentions tokens is not that.
pub(super) fn overflow(text: &str) -> bool {
    static YES: LazyLock<RegexSet> = LazyLock::new(|| {
        set(&[
            r"prompt is too long",
            r"input is too long for (?:the )?(?:requested|selected) model",
            r"too large for the model'?s configured input limit",
            r"(?:input tokens(?:\s*\([\d,]+\))?|which) exceeds? the model'?s? context limit",
            r"\bmodel context limit(?:\s+[\d,]+\s+tokens?)?\s+exceeded\b",
            // Anthropic, when the prompt and `max_tokens` together are too long.
            r"exceed context limit",
            r"exceeded this model context window limit",
            r"exceeds the context",
            r"exceeds (?:the )?(?:model'?s )?maximum context length",
            r"input token count.*exceeds the maximum",
            r"number of input tokens exceeds maximum length",
            r"tokens in request more than max tokens allowed",
            r"maximum prompt length is \d+",
            r"reduce the length of the messages",
            r"requested input length \d+ exceeds maximum input length",
            r"maximum context length is \d+",
            r"exceeds (?:the )?maximum allowed input length of [\d,]+ tokens?",
            r"input(?: \(\d+ tokens\))? is longer than the model'?s context length",
            r"exceeds the limit of \d+",
            r"exceeds the available context size",
            r"greater than the context length",
            r"`inputs` tokens \+ `max_new_tokens` must be <= \d+",
            r"context window exceeds limit",
            r"context window exceeded",
            r"exceeded model token limit",
            r"context[_ ]length[_ ]exceeded",
            r"context length is only \d+ tokens",
            r"input length.*exceeds.*context length",
            r"prompt (?:too long|exceeds max length|超长)",
            r"too large for model with \d+ maximum context length",
            r"prompt has [\d,]+ tokens?, but the configured context size is [\d,]+ tokens?",
            r"model_context_window_exceeded",
            r"range of input length should be",
            r"too many tokens",
            r"token limit exceeded",
        ])
    });
    static NO: LazyLock<RegexSet> = LazyLock::new(|| {
        set(&[
            r"^(?:throttling error|service unavailable):",
            r"rate limit",
            r"too many requests",
            r"\brequest size exceeds the limit of\b",
            r"\brequest bodies must be at most\b",
            r"max[_ ]tokens must be less than",
            r"too many tokens(?: per day)?, please wait",
        ])
    });
    YES.is_match(text) && !NO.is_match(text)
}

/// Money or a plan ran out. Only meaningful on a 429, which also means "slow down".
pub(super) fn quota(text: &str) -> bool {
    static SLOW_DOWN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)token_quota[-_\s]?exceeded|rate[-_\s]?limit exhausted")
            .expect("constant pattern")
    });
    static YES: LazyLock<RegexSet> = LazyLock::new(|| {
        set(&[
            r"insufficient[-_\s]?(?:quota|balance)",
            r"quota[-_\s]?exceeded",
            r"budget exceeded",
            r"usage limit",
            r"limit exhausted",
            r"package has expired",
            r"plan does not yet include",
        ])
    });
    YES.is_match(&SLOW_DOWN.replace_all(text, ""))
}

pub(super) fn rate_limit(text: &str) -> bool {
    static YES: LazyLock<RegexSet> = LazyLock::new(|| {
        set(&[
            r"rate increased too quickly",
            r"rate[-_\s]?limit",
            r"too[_\s]?many[_\s]?requests",
        ])
    });
    YES.is_match(text)
}

/// The account may not use the model. Only meaningful on a 403, which also means a bad key.
pub(super) fn no_access(text: &str) -> bool {
    static YES: LazyLock<RegexSet> = LazyLock::new(|| {
        set(&[
            r"access to (?:the |this )?(?:requested )?model\b",
            r"\bmodel\b.*\bnot have access to it",
            r"\bmodel\b.*\bnot (?:available|enabled|allowed|permitted|supported)\b",
            r"not (?:allowed|permitted|authorized) to (?:use|access|sample from) .*\bmodel\b",
        ])
    });
    YES.is_match(text)
}

/// The provider's rules, not the request's shape, are the problem.
pub(super) fn policy(text: &str) -> bool {
    static YES: LazyLock<RegexSet> = LazyLock::new(|| {
        set(&[
            r"violating our usage policy",
            r"blocked by content filtering policy",
            r"content[-_\s]?policy",
            r"rejected (?:as a result of our|by the) safety system",
            r"detected potentially unsafe or sensitive content",
            r"rejected in accordance with our terms of use",
            r"contains sensitive content",
        ])
    });
    YES.is_match(text)
}

/// Codes that mean the same as [`policy`].
pub(super) const POLICY_CODES: &[&str] = &[
    "content_filter",
    "content_moderation",
    "ResponsibleAIPolicyViolation",
    "content_policy_violation",
    "cyber_policy",
    "refusal",
    "data_inspection_failed",
    "DataInspectionFailed",
    "prohibited_content",
    "content_blocked",
    "sensitive_words_detected",
];
