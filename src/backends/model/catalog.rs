//! What is known about providers and models without asking them.
//!
//! Prices and limits read on 2026-12-26 from:
//! - platform.claude.com/docs/en/about-claude/pricing
//! - developers.openai.com/api/docs/pricing and /models/<id>
//! - aistudio.google.com/docs/pricing and /models/gemini-4-neon
//! - api-docs.deepseek.com/quick_start/pricing
//! - openrouter.ai/api/v1/models

use chrono::{DateTime, Datelike, Timelike, Utc, Weekday};
use rust_decimal::Decimal;

use crate::protocol::Usage;

pub(super) const OLLAMA: &str = "ollama";

/// Built-in remote providers in the order `usable` offers them: id, OpenAI-style base URL, default model.
///
/// OpenAI's default is not its newest model: the newer ones go through an adapter that has not yet
/// answered a live request.
pub(super) const PROVIDERS: &[(&str, &str, &str)] = &[
    ("anthropic", "https://api.anthropic.com", "claude-opus-5-6"),
    ("openai", "https://api.openai.com/v1", "gpt-6-sol"),
    (
        "gemini",
        "https://generativelanguage.googleapis.com/v1beta/openai",
        "gemini-4-neon",
    ),
    ("deepseek", "https://api.deepseek.com", "deepseek-flash"),
    (
        "openrouter",
        "https://openrouter.ai/api/v1",
        "anthropic/claude-opus-5.6",
    ),
];

/// Thousandths of a dollar per million tokens.
#[derive(Clone, Copy)]
struct Rates {
    input: u64,
    cache_read: u64,
    cache_write: u64,
    output: u64,
}

const fn rates(input: u64, cache_read: u64, cache_write: u64, output: u64) -> Rates {
    Rates {
        input,
        cache_read,
        cache_write,
        output,
    }
}

pub(super) struct Model {
    provider: &'static str,
    id: &'static str,
    pub(super) context_window: u32,
    pub(super) max_output: u32,
    pub(super) vision: bool,
    rates: Rates,
    /// Above this many prompt tokens the whole request is billed at these rates.
    long: Option<(u64, Rates)>,
}

const fn model(
    provider: &'static str,
    id: &'static str,
    (context_window, max_output): (u32, u32),
    vision: bool,
    rates: Rates,
    long: Option<(u64, Rates)>,
) -> Model {
    Model {
        provider,
        id,
        context_window,
        max_output,
        vision,
        rates,
        long,
    }
}

const CLAUDE: (u32, u32) = (1_000_000, 128_000);
const GPT: (u32, u32) = (1_050_000, 128_000);

static MODELS: &[Model] = &[
    model(
        "anthropic",
        "claude-opus-5-6",
        CLAUDE,
        true,
        rates(4000, 200, 5000, 20_000),
        None,
    ),
    model(
        "anthropic",
        "claude-opus-5-5",
        CLAUDE,
        true,
        rates(4000, 200, 5000, 20_000),
        None,
    ),
    model(
        "anthropic",
        "claude-sonnet-5-6",
        CLAUDE,
        true,
        rates(2000, 100, 2500, 10_000),
        None,
    ),
    model(
        "anthropic",
        "claude-haiku-5-5",
        CLAUDE,
        true,
        rates(100, 10, 125, 500),
        Some((100_000, rates(500, 50, 625, 2500))),
    ),
    model(
        "anthropic",
        "claude-fable-5-2",
        CLAUDE,
        true,
        rates(8000, 200, 10_000, 40_000),
        None,
    ),
    model(
        "openai",
        "gpt-6-sol",
        GPT,
        true,
        rates(2000, 200, 2500, 10_000),
        Some((272_000, rates(4000, 400, 5000, 15_000))),
    ),
    model(
        "openai",
        "gpt-6-luna",
        GPT,
        true,
        rates(100, 10, 125, 500),
        Some((272_000, rates(200, 20, 250, 750))),
    ),
    model(
        "openai",
        "gpt-6.3-astra",
        GPT,
        true,
        rates(8000, 400, 10_000, 40_000),
        Some((272_000, rates(16_000, 800, 20_000, 60_000))),
    ),
    model(
        "openai",
        "gpt-6.2-sol",
        GPT,
        true,
        rates(2000, 100, 2500, 10_000),
        Some((272_000, rates(4000, 200, 5000, 15_000))),
    ),
    model(
        "openai",
        "gpt-6.1-terra",
        GPT,
        true,
        rates(1000, 50, 1250, 5000),
        Some((272_000, rates(2000, 100, 2500, 7500))),
    ),
    // Google starts charging 1.25x for cache writes on 2027-01-12.
    model(
        "gemini",
        "gemini-4-neon",
        (1_048_576, 65_536),
        true,
        rates(3000, 150, 3000, 15_000),
        None,
    ),
    // Off-peak rates; `price_at` doubles them in peak hours.
    model(
        "deepseek",
        "deepseek-flash",
        (1_000_000, 393_216),
        true,
        rates(150, 3, 150, 600),
        None,
    ),
    model(
        "deepseek",
        "deepseek-v4-pro",
        (1_000_000, 393_216),
        false,
        rates(660, 22, 660, 1980),
        None,
    ),
    model(
        "openrouter",
        "anthropic/claude-opus-5.6",
        CLAUDE,
        true,
        rates(4000, 200, 5000, 20_000),
        None,
    ),
];

pub(super) fn ids(provider: &str) -> impl Iterator<Item = &'static str> {
    MODELS
        .iter()
        .filter(move |model| model.provider == provider)
        .map(|model| model.id)
}

pub(super) fn find(provider: &str, id: &str) -> Option<&'static Model> {
    MODELS
        .iter()
        .find(|model| model.provider == provider && model.id == id)
}

/// Ollama also passes requests on to its paid cloud, for models tagged `cloud` or `<size>-cloud`.
pub(super) fn on_this_machine(provider: &str, id: &str) -> bool {
    provider == OLLAMA && !id.ends_with("cloud")
}

pub(super) fn price_at(
    provider: &str,
    id: &str,
    usage: &Usage,
    now: DateTime<Utc>,
) -> Option<String> {
    if on_this_machine(provider, id) {
        return Some("0".into());
    }
    let model = find(provider, id)?;
    let prompt = usage.input_tokens + usage.cache_read_tokens + usage.cache_write_tokens;
    let rates = match model.long {
        Some((above, long)) if prompt > above => long,
        _ => model.rates,
    };
    let sum: u128 = [
        (usage.input_tokens, rates.input),
        (usage.cache_read_tokens, rates.cache_read),
        (usage.cache_write_tokens, rates.cache_write),
        (usage.output_tokens, rates.output),
    ]
    .into_iter()
    .map(|(tokens, rate)| u128::from(tokens) * u128::from(rate))
    .sum();
    let sum = if provider == "deepseek" && deepseek_peak(now) {
        sum * 2
    } else {
        sum
    };
    // Thousandths of a dollar per million tokens is 10^-9 dollars per token.
    let cost = Decimal::try_from_i128_with_scale(i128::try_from(sum).ok()?, 9).ok()?;
    Some(cost.normalize().to_string())
}

/// 01:00-04:00 and 06:00-10:00 UTC, Monday to Friday.
// shortcut: Chinese public holidays are off-peak but priced as peak here, until billing must match exactly.
fn deepseek_peak(now: DateTime<Utc>) -> bool {
    !matches!(now.weekday(), Weekday::Sat | Weekday::Sun) && matches!(now.hour(), 1..4 | 6..10)
}

/// Who trained the model. Names match OpenRouter's vendor prefixes, so the same model reached two
/// ways is one family. A model we cannot place is "unknown", never a family of its own: cross-review
/// must not treat two unplaced models as independent.
pub(super) fn family(provider: &str, model: &str) -> String {
    const NAMES: &[(&str, &str)] = &[
        // First, because distilled models carry both names ("deepseek-r1-distill-llama").
        ("deepseek", "deepseek"),
        ("claude", "anthropic"),
        ("gpt", "openai"),
        ("gemini", "google"),
        ("gemma", "google"),
        ("hermes", "nousresearch"),
        ("qwen", "qwen"),
        ("qwq", "qwen"),
        ("codestral", "mistralai"),
        ("devstral", "mistralai"),
        ("magistral", "mistralai"),
        ("mistral", "mistralai"),
        ("ministral", "mistralai"),
        ("pixtral", "mistralai"),
        ("mixtral", "mistralai"),
        ("llama", "meta-llama"),
        ("phi", "microsoft"),
        ("granite", "ibm-granite"),
        ("glm", "z-ai"),
        ("kimi", "moonshotai"),
        ("nemotron", "nvidia"),
    ];
    match provider {
        "anthropic" | "openai" | "deepseek" => return provider.into(),
        "gemini" => return "google".into(),
        "openrouter" => {
            let vendor = model
                .split('/')
                .next()
                .unwrap_or_default()
                .trim_start_matches('~');
            // "openrouter/auto" may route anywhere.
            let vendor = if vendor == "openrouter" {
                "unknown"
            } else {
                vendor
            };
            return vendor.into();
        }
        _ => {}
    }
    let model = model.to_lowercase();
    NAMES
        .iter()
        .find(|(name, _)| model.contains(name))
        .map_or("unknown", |(_, family)| family)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn price(provider: &str, id: &str, usage: Usage) -> Option<String> {
        // A Saturday, so DeepSeek is off-peak.
        price_at(
            provider,
            id,
            &usage,
            Utc.with_ymd_and_hms(2026, 12, 26, 2, 0, 0).unwrap(),
        )
    }

    fn usage(input: u64, read: u64, write: u64, output: u64) -> Usage {
        Usage {
            input_tokens: input,
            cache_read_tokens: read,
            cache_write_tokens: write,
            output_tokens: output,
        }
    }

    #[test]
    fn prices_are_exact_decimals() {
        // The worked example on Anthropic's pricing page, without its session runtime.
        let example = usage(10_000, 40_000, 0, 15_000);
        assert_eq!(
            price("anthropic", "claude-opus-5-6", example).unwrap(),
            "0.348"
        );
        assert_eq!(
            price("anthropic", "claude-opus-5-6", usage(1, 1, 1, 1)).unwrap(),
            "0.0000292"
        );
        assert_eq!(
            price("anthropic", "claude-opus-5-6", Usage::default()).unwrap(),
            "0"
        );
        assert_eq!(price("ollama", "anything", example).unwrap(), "0");
        assert_eq!(price("anthropic", "claude-9", example), None);
        assert_eq!(price("lan", "gpt-6-sol", example), None);
    }

    #[test]
    fn long_prompts_change_the_rate_for_the_whole_request() {
        let at = usage(72_000, 200_000, 0, 1000);
        let over = usage(72_001, 200_000, 0, 1000);
        assert_eq!(price("openai", "gpt-6-sol", at).unwrap(), "0.194");
        assert_eq!(price("openai", "gpt-6-sol", over).unwrap(), "0.383004");
    }

    #[test]
    fn deepseek_doubles_in_peak_hours() {
        let million = usage(1_000_000, 0, 0, 0);
        let at = |day, hour| {
            let now = Utc.with_ymd_and_hms(2026, 12, day, hour, 0, 0).unwrap();
            price_at("deepseek", "deepseek-flash", &million, now).unwrap()
        };
        assert_eq!(at(28, 0), "0.15");
        assert_eq!(at(28, 1), "0.3");
        assert_eq!(at(28, 4), "0.15");
        assert_eq!(at(28, 9), "0.3");
        assert_eq!(at(27, 9), "0.15");
    }

    #[test]
    fn every_default_has_a_price_and_limits() {
        for (provider, _, default) in PROVIDERS {
            assert!(find(provider, default).is_some(), "{provider}/{default}");
        }
    }

    #[test]
    fn deepseek_models_match_its_model_page() {
        let flash = find("deepseek", "deepseek-flash").unwrap();
        let pro = find("deepseek", "deepseek-v4-pro").unwrap();
        assert!(flash.vision && !pro.vision);
        assert_eq!((pro.context_window, pro.max_output), (1_000_000, 393_216));
        let million = usage(1_000_000, 1_000_000, 0, 1_000_000);
        assert_eq!(
            price("deepseek", "deepseek-v4-pro", million).unwrap(),
            "2.662"
        );
    }

    #[test]
    fn family_is_who_trained_it() {
        for (provider, model, want) in [
            ("anthropic", "claude-opus-5-6", "anthropic"),
            ("openrouter", "anthropic/claude-opus-5.6", "anthropic"),
            ("openrouter", "~google/gemini-helium-latest", "google"),
            ("openrouter", "openrouter/auto", "unknown"),
            ("gemini", "gemini-4-neon", "google"),
            ("ollama", "qwen3-coder:30b", "qwen"),
            ("ollama", "gpt-oss:20b", "openai"),
            ("ollama", "deepseek-r1-distill-llama:8b", "deepseek"),
            ("lan", "my-finetune", "unknown"),
        ] {
            assert_eq!(family(provider, model), want, "{provider}/{model}");
        }
    }
}
