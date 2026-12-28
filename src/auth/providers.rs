//! The providers that take a key: what to call them, where to get one, and what can hold it.
//!
//! `env` has only names that belong to one maker and are meant for its models, because every one is read
//! and sent there. Left out for that reason, although the makers or the `opencode-ai` library know them:
//! `ANTHROPIC_AUTH_TOKEN` (often for a company's own gateway), `MODEL_API_KEY` (Meta's, but other tools
//! keep any maker's key in it), `DIGITALOCEAN_ACCESS_TOKEN` and `DIGITALOCEAN_API_KEY` (a whole account),
//! and `VERCEL_OIDC_TOKEN` (a running project). `process::is_private` hides those too, until the user
//! lets one through.

/// What a person needs to know to use a provider with a key.
pub struct Provider {
    /// As in `backends::model::providers()`.
    pub id: &'static str,
    /// The name to show, such as "DeepSeek".
    pub name: &'static str,
    /// The maker's own page where a key is made, when it names one.
    pub keys: Option<&'static str>,
    /// Variables that can hold the key. The first one is what we tell people; every one is read, and
    /// hidden from commands by `process::is_private`.
    pub env: &'static [&'static str],
}

/// The pages were read in the makers' documents on 2026-12-29.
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
        keys: Some("https://aistudio.google.com/apikey"),
        env: &[
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
            "GOOGLE_GENERATIVE_AI_API_KEY",
        ],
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
    Provider {
        id: "alibaba",
        name: "Alibaba Cloud",
        keys: Some("https://modelstudio.console.alibabacloud.com/ap-southeast-1/settings/api-key"),
        env: &["DASHSCOPE_API_KEY", "ALIBABA_API_KEY"],
    },
    Provider {
        id: "baseten",
        name: "Baseten",
        keys: Some("https://app.baseten.co/settings/api_keys"),
        env: &["BASETEN_API_KEY"],
    },
    Provider {
        id: "cerebras",
        name: "Cerebras",
        keys: Some("https://cloud.cerebras.ai"),
        env: &["CEREBRAS_API_KEY"],
    },
    Provider {
        id: "cohere",
        name: "Cohere",
        keys: Some("https://dashboard.cohere.com/api-keys"),
        env: &["COHERE_API_KEY", "CO_API_KEY"],
    },
    Provider {
        id: "deepinfra",
        name: "DeepInfra",
        keys: Some("https://deepinfra.com/dash/keys"),
        env: &["DEEPINFRA_API_KEY"],
    },
    Provider {
        id: "digitalocean",
        name: "DigitalOcean",
        keys: Some("https://cloud.digitalocean.com/model-studio/manage-keys"),
        env: &["DO_INFERENCE_API_KEY"],
    },
    Provider {
        id: "fireworks",
        name: "Fireworks AI",
        keys: Some("https://app.fireworks.ai/settings/users/api-keys"),
        env: &["FIREWORKS_API_KEY"],
    },
    Provider {
        id: "groq",
        name: "Groq",
        keys: Some("https://console.groq.com/keys"),
        env: &["GROQ_API_KEY"],
    },
    Provider {
        id: "meta",
        name: "Meta",
        keys: None,
        env: &["META_API_KEY"],
    },
    Provider {
        id: "minimax",
        name: "MiniMax",
        keys: Some("https://platform.minimax.io/user-center/basic-information/interface-key"),
        env: &["MINIMAX_API_KEY"],
    },
    Provider {
        id: "mistral",
        name: "Mistral AI",
        keys: Some("https://console.mistral.ai/api-keys"),
        env: &["MISTRAL_API_KEY"],
    },
    Provider {
        id: "moonshotai",
        name: "Moonshot AI",
        keys: Some("https://platform.kimi.ai/console/api-keys"),
        env: &["MOONSHOT_API_KEY", "MOONSHOTAI_API_KEY"],
    },
    Provider {
        id: "togetherai",
        name: "Together AI",
        keys: Some("https://api.together.ai/settings/projects/~current/api-keys"),
        env: &["TOGETHER_API_KEY", "TOGETHER_AI_API_KEY"],
    },
    Provider {
        id: "venice",
        name: "Venice",
        keys: Some("https://venice.ai/settings/api"),
        env: &["VENICE_API_KEY"],
    },
    Provider {
        id: "vercel-ai-gateway",
        name: "Vercel AI Gateway",
        keys: Some("https://vercel.com/d?to=%2F%5Bteam%5D%2F%7E%2Fai-gateway%2Fapi-keys"),
        env: &["AI_GATEWAY_API_KEY"],
    },
    Provider {
        id: "xai",
        name: "xAI",
        keys: Some("https://console.x.ai/team/default/api-keys"),
        env: &["XAI_API_KEY"],
    },
    Provider {
        id: "zai",
        name: "Z.AI",
        keys: Some("https://z.ai/manage-apikey/apikey-list"),
        env: &["ZAI_API_KEY"],
    },
];

/// Secrets that are left out on purpose, as said above.
#[cfg(test)]
pub(crate) const NOT_READ: [&str; 5] = [
    "ANTHROPIC_AUTH_TOKEN",
    "DIGITALOCEAN_ACCESS_TOKEN",
    "DIGITALOCEAN_API_KEY",
    "MODEL_API_KEY",
    "VERCEL_OIDC_TOKEN",
];

pub fn find(id: &str) -> Option<&'static Provider> {
    PROVIDERS.iter().find(|provider| provider.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_provider_that_takes_a_key_is_here_with_a_variable_of_its_own() {
        let here: Vec<_> = PROVIDERS.iter().map(|provider| provider.id).collect();
        let models: Vec<_> = crate::backends::model::providers().collect();
        assert_eq!(here, models);
        let mut names: Vec<_> = PROVIDERS.iter().flat_map(|provider| provider.env).collect();
        assert!(PROVIDERS.iter().all(|provider| !provider.env.is_empty()));
        let all = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), all, "one variable cannot be for two providers");
    }

    #[test]
    fn a_key_page_is_a_secure_address() {
        for page in PROVIDERS.iter().filter_map(|provider| provider.keys) {
            assert!(page.starts_with("https://"), "{page}");
        }
    }
}
