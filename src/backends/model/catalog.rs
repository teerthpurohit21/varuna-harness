//! What is known about models without asking their providers.
//!
//! `catalog.json` holds the chat models that take tools, with their limits, prices and efforts. It is
//! taken from the catalog opencode keeps for its `opencode-ai` library (MIT); the test
//! `renew_the_catalog` writes it again. Rules that decide a price stay in opencode's own language.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::providers;
use crate::protocol::Usage;

pub(super) const OLLAMA: &str = "ollama";

static CATALOG: LazyLock<BTreeMap<String, BTreeMap<String, Model>>> =
    LazyLock::new(|| serde_json::from_str(include_str!("catalog.json")).expect("valid catalog"));

/// For input, cache reads, cache writes and output: millionths of a dollar per million tokens.
type Prices = [Option<u64>; 4];

#[derive(Serialize, Deserialize)]
pub(super) struct Model {
    /// Its wire format, when it is not the provider's usual one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) api: Option<String>,
    pub(super) window: u32,
    pub(super) output: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    price: Option<Prices>,
    /// Prices that replace those above when a rule holds, such as one about long prompts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    changes: Vec<(Value, Prices)>,
    /// Percentages of the whole price when a rule holds, such as one about peak hours.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    percent: Vec<(Value, u32)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    efforts: Vec<String>,
    /// The field in which its reasoning travels, when the provider's models differ.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) reasoning: Option<String>,
    /// Takes the older name of the output limit, `max_tokens`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) max_tokens: bool,
    /// Takes no pictures.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) blind: bool,
    /// Reads PDFs as they are.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) pdf: bool,
}

/// The provider's default model first.
pub(super) fn ids(provider: &str) -> impl Iterator<Item = &'static str> {
    let default = providers::find(provider).map(|known| known.default);
    let models = CATALOG.get(provider).into_iter().flat_map(BTreeMap::keys);
    let others = models
        .map(String::as_str)
        .filter(move |id| Some(*id) != default);
    default.into_iter().chain(others)
}

pub(super) fn find(provider: &str, id: &str) -> Option<&'static Model> {
    CATALOG.get(provider)?.get(id)
}

/// How hard a listed model can be told to think, weakest first.
pub(super) fn efforts(provider: &str, id: &str) -> Option<&'static [String]> {
    Some(&find(provider, id)?.efforts)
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
    let facts = json!({
        "context": usage.input_tokens + usage.cache_read_tokens + usage.cache_write_tokens,
        "date": now.format("%Y-%m-%d").to_string(),
        "utcHours": now.format("%H:%M").to_string(),
        "utcDays": now.format("%a").to_string().to_lowercase(),
        "batch": false,
        // shortcut: Chinese public holidays are priced as working days, until billing must match exactly.
        "holiday": "",
    });
    let mut price = model.price?;
    for (when, change) in &model.changes {
        if holds(when, &facts) {
            for (price, change) in price.iter_mut().zip(change) {
                *price = change.or(*price);
            }
        }
    }
    let input = price[0]?;
    let sum: u128 = [
        (usage.input_tokens, input),
        (usage.cache_read_tokens, price[1].unwrap_or(input)),
        (usage.cache_write_tokens, price[2].unwrap_or(input)),
        (usage.output_tokens, price[3]?),
    ]
    .into_iter()
    .map(|(tokens, price)| u128::from(tokens) * u128::from(price))
    .sum();
    // Millionths of a dollar per million tokens is 10^-12 dollars per token.
    let mut cost = Decimal::try_from_i128_with_scale(i128::try_from(sum).ok()?, 12).ok()?;
    for (when, percent) in &model.percent {
        if holds(when, &facts) {
            cost *= Decimal::new(i64::from(*percent), 2);
        }
    }
    Some(cost.normalize().to_string())
}

/// Whether a price rule holds, as `matches_when` in opencode's `packages/ai-rs/crates/opencode-ai/src/cost.rs`
/// decides it. A test makes sure that no rule names a fact or a comparison unknown here.
fn holds(when: &Value, facts: &Value) -> bool {
    let list = |rules: &Value| rules.as_array().cloned().unwrap_or_default();
    when.as_object().is_some_and(|when| {
        when.iter().all(|(key, rule)| match key.as_str() {
            "all" => list(rule).iter().all(|rule| holds(rule, facts)),
            "any" => list(rule).iter().any(|rule| holds(rule, facts)),
            "not" => !holds(rule, facts),
            fact => compares(&facts[fact], rule),
        })
    })
}

fn compares(fact: &Value, rule: &Value) -> bool {
    let order = |bound: &Value| match (fact, bound) {
        (Value::Number(fact), Value::Number(bound)) => fact.as_u64().partial_cmp(&bound.as_u64()),
        // Dates and hours, which sort as text.
        (Value::String(fact), Value::String(bound)) => Some(fact.cmp(bound)),
        _ => None,
    };
    rule.as_object().is_some_and(|rule| {
        rule.iter().all(|(how, bound)| match how.as_str() {
            "equals" => fact == bound,
            "in" => bound.as_array().is_some_and(|list| list.contains(fact)),
            "gt" => order(bound).is_some_and(|order| order.is_gt()),
            "gte" => order(bound).is_some_and(|order| order.is_ge()),
            "lt" => order(bound).is_some_and(|order| order.is_lt()),
            "lte" => order(bound).is_some_and(|order| order.is_le()),
            _ => false,
        })
    })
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
        ("voxtral", "mistralai"),
        ("llama", "meta-llama"),
        ("phi", "microsoft"),
        ("granite", "ibm-granite"),
        ("glm", "z-ai"),
        ("kimi", "moonshotai"),
        ("nemotron", "nvidia"),
        ("grok", "x-ai"),
        ("muse", "meta-llama"),
        ("minimax", "minimax"),
        ("command", "cohere"),
    ];
    // Providers that serve only their own models, for a name that says nothing.
    const MAKERS: &[(&str, &str)] = &[
        ("cohere", "cohere"),
        ("meta", "meta-llama"),
        ("minimax", "minimax"),
        ("mistral", "mistralai"),
        ("moonshotai", "moonshotai"),
        ("xai", "x-ai"),
        ("zai", "z-ai"),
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
            let vendor = match vendor {
                "openrouter" => "unknown",
                "meta" => "meta-llama",
                vendor => vendor,
            };
            return vendor.into();
        }
        _ => {}
    }
    let model = model.to_lowercase();
    let by_name = NAMES.iter().find(|(name, _)| model.contains(name));
    by_name
        .or_else(|| MAKERS.iter().find(|(id, _)| *id == provider))
        .map_or("unknown", |(_, family)| family)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    /// Providers whose own price lists name models that cost nothing. Anywhere else a price of zero
    /// only means that opencode's catalog does not know it. Read on 2026-12-29.
    const FREE: [&str; 4] = ["gemini", "openrouter", "vercel-ai-gateway", "zai"];

    fn costs_nothing(price: Prices) -> bool {
        price.iter().flatten().all(|price| *price == 0)
    }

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
    fn a_rule_holds_only_when_all_its_parts_do() {
        let facts = json!({"context": 9, "utcHours": "05:00", "utcDays": "mon", "batch": false});
        for (when, want) in [
            (json!({"context": {"gt": 8}}), true),
            (json!({"context": {"gt": 9}}), false),
            (json!({"context": {"gte": 9, "lt": 9}}), false),
            (
                json!({"utcHours": {"gte": "01:00"}, "not": {"batch": {"equals": true}}}),
                true,
            ),
            (json!({"utcDays": {"in": ["tue"]}}), false),
            (
                json!({"any": [{"context": {"lte": 1}}, {"utcDays": {"in": ["mon"]}}]}),
                true,
            ),
            (
                json!({"all": [{"context": {"lte": 1}}, {"utcDays": {"in": ["mon"]}}]}),
                false,
            ),
            (json!({"moon": {"equals": "full"}}), false),
        ] {
            assert_eq!(holds(&when, &facts), want, "{when}");
        }
    }

    #[test]
    fn a_price_can_change_on_a_date() {
        let million = usage(1_000_000, 0, 1_000_000, 0);
        let on = |month, day| {
            let now = Utc.with_ymd_and_hms(2027, month, day, 0, 0, 0).unwrap();
            price_at("gemini", "gemini-4-neon", &million, now).unwrap()
        };
        assert_eq!((on(1, 11).as_str(), on(1, 12).as_str()), ("6", "6.75"));
    }

    #[test]
    fn every_default_has_a_price_and_limits() {
        for provider in providers::ALL {
            let model = find(provider.id, provider.default);
            let model = model.unwrap_or_else(|| panic!("{}/{}", provider.id, provider.default));
            // Cohere names no price for its newest model.
            let priced = provider.id != "cohere";
            assert_eq!(model.price.is_some(), priced, "{}", provider.id);
            assert_eq!(ids(provider.id).next(), Some(provider.default));
        }
    }

    #[test]
    fn a_price_of_nothing_is_told_only_where_the_maker_says_so() {
        let mut free = 0;
        for (provider, models) in CATALOG.iter() {
            let nothing = |model: &&Model| model.price.is_some_and(costs_nothing);
            let found = models.values().filter(nothing).count();
            assert!(
                found == 0 || FREE.contains(&provider.as_str()),
                "{provider}"
            );
            free += found;
        }
        assert!(free > 0);
        let some = usage(1_000, 0, 0, 1_000);
        assert_eq!(price("cohere", "command-a-plus-05-2026", some), None);
        let free = price("openrouter", "z-ai/glm-5.3:free", some);
        assert_eq!(free.as_deref(), Some("0"));
    }

    #[test]
    fn every_provider_has_models_and_only_rules_we_understand() {
        fn check(when: &Value) {
            for (key, rule) in when.as_object().unwrap() {
                match key.as_str() {
                    "all" | "any" => rule.as_array().unwrap().iter().for_each(check),
                    "not" => check(rule),
                    fact => {
                        let facts = ["context", "date", "utcHours", "utcDays", "batch", "holiday"];
                        assert!(facts.contains(&fact), "{when}");
                        for how in rule.as_object().unwrap().keys() {
                            let known = ["equals", "in", "gt", "gte", "lt", "lte"];
                            assert!(known.contains(&how.as_str()), "{when}");
                        }
                    }
                }
            }
        }
        let known: Vec<_> = providers::ALL.iter().map(|provider| provider.id).collect();
        for (provider, models) in CATALOG.iter() {
            assert!(known.contains(&provider.as_str()), "{provider}");
            for (id, model) in models {
                assert!(model.window > 0 && model.output > 0, "{provider}/{id}");
                model.changes.iter().for_each(|(when, _)| check(when));
                model.percent.iter().for_each(|(when, _)| check(when));
            }
        }
        assert_eq!(CATALOG.len(), known.len());
    }

    #[test]
    fn deepseek_models_match_its_model_page() {
        let pro = find("deepseek", "deepseek-v4-pro").unwrap();
        // Its page says 1M, which opencode's catalog gives in full.
        assert_eq!((pro.window, pro.output), (1_048_576, 393_216));
        let million = usage(1_000_000, 1_000_000, 0, 1_000_000);
        assert_eq!(
            price("deepseek", "deepseek-v4-pro", million).unwrap(),
            "2.662"
        );
    }

    /// `OPENCODE_CATALOG=<opencode>/packages/ai-rs/crates/opencode-ai/catalog cargo test --lib
    /// renew_the_catalog -- --ignored`
    #[test]
    #[ignore = "writes src/backends/model/catalog.json from a checkout of opencode"]
    fn renew_the_catalog() {
        let source = std::path::PathBuf::from(std::env::var("OPENCODE_CATALOG").unwrap());
        let mut lines = Vec::new();
        for provider in providers::ALL {
            // Two of them have another name there.
            let file = match provider.id {
                "gemini" => "google",
                "moonshotai" => "moonshot",
                id => id,
            };
            let text = std::fs::read_to_string(source.join(format!("{file}.json"))).unwrap();
            let apis: Value = serde_json::from_str(&text).unwrap();
            let mut models = BTreeMap::new();
            for (api, entries) in apis.as_object().unwrap() {
                // Cohere's one small model there has another address, which is not worth a special
                // case. OpenAI's are only for sound.
                if api == providers::CHAT && ["cohere", "openai"].contains(&provider.id) {
                    continue;
                }
                for (id, entry) in entries.as_object().unwrap() {
                    // One free router names no output limit.
                    if entry["capabilities"]["tools"]["supported"] == true
                        && entry["limits"]["output"] != 0
                    {
                        let api = (api != provider.api).then(|| api.clone());
                        let mut model = reduced(entry, api);
                        if !FREE.contains(&provider.id) {
                            model.price = model.price.filter(|price| !costs_nothing(*price));
                        }
                        assert!(models.insert(id, model).is_none(), "{id} twice");
                    }
                }
            }
            let models: Vec<_> = models
                .iter()
                .map(|(id, model)| {
                    format!("{}:{}", json!(id), serde_json::to_string(model).unwrap())
                })
                .collect();
            lines.push(format!(
                "{}:{{\n{}\n}}",
                json!(provider.id),
                models.join(",\n")
            ));
        }
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/backends/model/catalog.json"
        );
        std::fs::write(path, format!("{{\n{}\n}}\n", lines.join(",\n"))).unwrap();
    }

    fn reduced(entry: &Value, api: Option<String>) -> Model {
        let number = |value: &Value| u32::try_from(value.as_u64().unwrap()).unwrap();
        let text = &entry["cost"]["text"];
        let mut changes: Vec<(Value, Prices)> = Vec::new();
        for side in ["input", "output"] {
            for change in list(&text[side]["overrides"]) {
                let when = change["when"].clone();
                if !can_hold(&when) {
                    continue;
                }
                let part = match side {
                    "input" => prices(change, &Value::Null),
                    _ => prices(&Value::Null, change),
                };
                match changes.iter_mut().find(|(other, _)| *other == when) {
                    Some((_, prices)) => {
                        for (price, new) in prices.iter_mut().zip(part) {
                            *price = new.or(*price);
                        }
                    }
                    None => changes.push((when, part)),
                }
            }
        }
        let percent = list(&entry["cost"]["multipliers"])
            .filter(|rule| can_hold(&rule["when"]))
            .map(|rule| {
                let factor = rule["factor"].as_f64().or(rule["factor"]["text"].as_f64());
                let percent = whole(factor.unwrap() * 100.0);
                (rule["when"].clone(), u32::try_from(percent).unwrap())
            })
            .collect();
        let efforts = list(&entry["capabilities"]["reasoning"]["effort"])
            .filter_map(Value::as_str)
            .filter(|level| crate::backends::effort::LEVELS.contains(level))
            .map(Into::into)
            .collect();
        let compatibility = &entry["compatibility"];
        let takes = |fits: &dyn Fn(&str) -> bool| {
            let mut kinds = list(&entry["modalities"]["input"]).filter_map(Value::as_str);
            kinds.any(fits)
        };
        Model {
            api,
            window: number(&entry["limits"]["context"]),
            output: number(&entry["limits"]["output"]),
            price: text
                .is_object()
                .then(|| prices(&text["input"], &text["output"])),
            changes,
            percent,
            efforts,
            reasoning: compatibility["reasoningField"].as_str().map(Into::into),
            max_tokens: compatibility["maxTokensField"] == "max_tokens",
            blind: !takes(&|kind| kind == "image" || kind.starts_with("image/")),
            pdf: takes(&|kind| kind == "pdf" || kind == crate::pdf::MIME),
        }
    }

    fn list(value: &Value) -> impl Iterator<Item = &Value> {
        value.as_array().into_iter().flatten()
    }

    /// Varuna asks for no service tier, region or batch, so a rule about one never holds.
    fn can_hold(when: &Value) -> bool {
        let about = |fact: &str| when[fact].is_object();
        !about("serviceTier")
            && !about("region")
            && !about("batch")
            && !when["not"]["region"].is_object()
    }

    fn prices(input: &Value, output: &Value) -> Prices {
        let price = |value: &Value| value.as_f64().map(|dollars| whole(dollars * 1e6));
        // One price, or one for each lifetime. The first is what a request gets that names none.
        let write = &input["cache"]["write"];
        let by_lifetime = write.as_object().and_then(|prices| prices.values().next());
        [
            price(&input["price"]),
            price(&input["cache"]["read"]),
            price(by_lifetime.unwrap_or(write)),
            // The usage does not tell the two apart, and a budget must not be undercounted.
            price(&output["price"]).max(price(&output["reasoning"])),
        ]
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // Checked right here.
    fn whole(number: f64) -> u64 {
        let rounded = number.round();
        assert!(
            rounded >= 0.0 && (number - rounded).abs() < 1e-3,
            "{number}"
        );
        rounded as u64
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
            ("mistral", "open-nemo", "mistralai"),
            ("groq", "openai/gpt-oss-120b", "openai"),
            (
                "vercel-ai-gateway",
                "anthropic/claude-opus-5.6",
                "anthropic",
            ),
            ("venice", "something-new", "unknown"),
        ] {
            assert_eq!(family(provider, model), want, "{provider}/{model}");
        }
    }
}
