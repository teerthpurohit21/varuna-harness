//! What a person needs to know to use a provider with a key.
//!
//! The pages were read on 2026-12-29 in each maker's own documentation:
//! - platform.claude.com/docs/en/get-api-key
//! - developers.openai.com/api/docs/quickstart
//! - aistudio.google.com/docs/api-key
//! - api-docs.deepseek.com
//! - openrouter.ai/docs/api_reference/authentication

pub struct Provider {
    /// As in `backends::model::providers()`.
    pub id: &'static str,
    /// The name to show, such as "DeepSeek".
    pub name: &'static str,
    /// The maker's own page where a key is made, when it names one.
    pub keys: Option<&'static str>,
    /// Variables that can hold the key. The first one is what we tell people; every one is read, and
    /// hidden from commands.
    pub env: &'static [&'static str],
}

pub const PROVIDERS: &[Provider] = &[
    Provider {
        id: "anthropic",
        name: "Anthropic",
        keys: Some("https://platform.claude.com/keys/api-keys"),
        env: &["ANTHROPIC_API_KEY"],
    },
    Provider {
        id: "openai",
        name: "OpenAI",
        keys: Some("https://platform.openai.com/api-keys"),
        env: &["OPENAI_API_KEY"],
    },
    Provider {
        id: "gemini",
        name: "Google Gemini",
        keys: Some("https://aistudio.google.com/api-keys"),
        env: &["GEMINI_API_KEY"],
    },
    Provider {
        id: "deepseek",
        name: "DeepSeek",
        keys: Some("https://platform.deepseek.com/api_keys"),
        env: &["DEEPSEEK_API_KEY"],
    },
    Provider {
        id: "openrouter",
        name: "OpenRouter",
        keys: Some("https://openrouter.ai/keys"),
        env: &["OPENROUTER_API_KEY"],
    },
];

pub fn find(id: &str) -> Option<&'static Provider> {
    PROVIDERS.iter().find(|provider| provider.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_provider_that_takes_a_key_has_a_name_and_a_variable() {
        for id in crate::backends::model::providers() {
            let known = find(id).unwrap_or_else(|| panic!("{id} is not in the table"));
            assert!(!known.name.is_empty() && !known.env.is_empty(), "{id}");
        }
    }

    #[test]
    fn a_page_for_keys_is_an_address_that_a_browser_opens_safely() {
        for page in PROVIDERS.iter().filter_map(|provider| provider.keys) {
            assert!(page.starts_with("https://") && !page.contains([' ', '"']));
        }
    }
}
