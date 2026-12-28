//! The providers whose address and wire format are known. Their names and the variables that can hold
//! their keys are in `auth::providers`.

use opencode_ai::Provider as Typed;
use opencode_ai::providers as typed;

/// A provider that needs no more than a key.
pub(super) struct Provider {
    pub(super) id: &'static str,
    /// Where its key goes, and nowhere else.
    pub(super) base: &'static str,
    pub(super) default: &'static str,
    /// The wire format of its models, unless the catalog gives another for one of them.
    pub(super) api: &'static str,
    /// The library's own version of it, which knows what this provider does differently.
    pub(super) typed: fn() -> Typed,
}

pub(super) const CHAT: &str = "chat-completions";

/// In the order in which `usable` offers them.
///
/// Left out on purpose, although the library has them: opencode's own models and Z.AI's coding plan,
/// whose terms name the programs that may use them, and Azure, Bedrock, Vertex and Cloudflare, which
/// need more than a key.
pub(super) const ALL: &[Provider] = &[
    Provider {
        id: "anthropic",
        base: "https://api.anthropic.com/v1",
        default: "claude-opus-5-6",
        api: "messages",
        typed: || typed::anthropic::Anthropic::from_env().into(),
    },
    Provider {
        id: "openai",
        base: "https://api.openai.com/v1",
        default: "gpt-6-sol",
        api: "responses",
        typed: || typed::openai::OpenAi::from_env().into(),
    },
    Provider {
        id: "gemini",
        base: "https://generativelanguage.googleapis.com/v1beta",
        default: "gemini-4-neon",
        api: "interactions",
        typed: || typed::google::Google::from_env().into(),
    },
    Provider {
        id: "deepseek",
        base: "https://api.deepseek.com/v1",
        default: "deepseek-flash",
        api: CHAT,
        typed: || typed::deepseek::DeepSeek::from_env().into(),
    },
    Provider {
        id: "openrouter",
        base: "https://openrouter.ai/api/v1",
        default: "anthropic/claude-opus-5.6",
        api: CHAT,
        typed: || typed::openrouter::OpenRouter::from_env().into(),
    },
    Provider {
        id: "alibaba",
        base: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
        default: "qwen4-max",
        api: CHAT,
        typed: || typed::alibaba::Alibaba::from_base_url("").into(),
    },
    Provider {
        id: "baseten",
        base: "https://inference.baseten.co/v1",
        default: "moonshotai/Kimi-K3.1-Pro",
        api: CHAT,
        typed: || typed::baseten::Baseten::from_env().into(),
    },
    Provider {
        id: "cerebras",
        base: "https://api.cerebras.ai/v1",
        default: "gpt-oss-120b",
        api: CHAT,
        typed: || typed::cerebras::Cerebras::from_env().into(),
    },
    Provider {
        id: "cohere",
        base: "https://api.cohere.com/v2",
        default: "command-a-plus-05-2026",
        api: "cohere-chat",
        typed: || typed::cohere::Cohere::from_env().into(),
    },
    Provider {
        id: "deepinfra",
        base: "https://api.deepinfra.com/v1/openai",
        default: "Qwen/Qwen4-Max",
        api: CHAT,
        typed: || typed::deepinfra::DeepInfra::from_env().into(),
    },
    Provider {
        id: "digitalocean",
        base: "https://inference.do-ai.run/v1",
        default: "anthropic-claude-opus-5.6",
        api: CHAT,
        typed: || typed::digitalocean::DigitalOcean::from_env().into(),
    },
    Provider {
        id: "fireworks",
        base: "https://api.fireworks.ai/inference/v1",
        default: "accounts/fireworks/models/glm-5p4",
        api: CHAT,
        typed: || typed::fireworks::Fireworks::from_env().into(),
    },
    Provider {
        id: "groq",
        base: "https://api.groq.com/openai/v1",
        default: "openai/gpt-oss-120b",
        api: CHAT,
        typed: || typed::groq::Groq::from_env().into(),
    },
    Provider {
        id: "meta",
        base: "https://api.meta.ai/v1",
        default: "muse-spark-1.3",
        api: "responses",
        typed: || typed::meta::Meta::from_env().into(),
    },
    Provider {
        id: "minimax",
        base: "https://api.minimax.io/anthropic/v1",
        default: "MiniMax-M4",
        api: "messages",
        typed: || typed::minimax::MiniMax::from_env().into(),
    },
    Provider {
        id: "mistral",
        base: "https://api.mistral.ai/v1",
        default: "mistral-large-latest",
        api: "mistral-chat",
        typed: || typed::mistral::Mistral::from_env().into(),
    },
    Provider {
        id: "moonshotai",
        base: "https://api.moonshot.ai/v1",
        default: "kimi-k3.1-pro",
        api: CHAT,
        typed: || typed::moonshot::Moonshot::from_env().into(),
    },
    Provider {
        id: "togetherai",
        base: "https://api.together.ai/v1",
        default: "moonshotai/Kimi-K3.1-Pro",
        api: CHAT,
        typed: || typed::togetherai::TogetherAi::from_env().into(),
    },
    Provider {
        id: "venice",
        base: "https://api.venice.ai/api/v1",
        default: "claude-opus-5-6",
        api: CHAT,
        typed: || typed::venice::Venice::from_env().into(),
    },
    Provider {
        id: "vercel-ai-gateway",
        base: "https://ai-gateway.vercel.sh/v1",
        default: "anthropic/claude-opus-5.6",
        api: CHAT,
        typed: || typed::vercel_ai_gateway::VercelAiGateway::from_env().into(),
    },
    Provider {
        id: "xai",
        base: "https://api.x.ai/v1",
        default: "grok-4.7",
        api: "responses",
        typed: || typed::xai::Xai::from_env().into(),
    },
    Provider {
        id: "zai",
        base: "https://api.z.ai/api/paas/v4",
        default: "glm-5.4",
        api: CHAT,
        typed: || typed::zai::Zai::from_env().into(),
    },
];

pub(super) fn find(id: &str) -> Option<&'static Provider> {
    ALL.iter().find(|provider| provider.id == id)
}
