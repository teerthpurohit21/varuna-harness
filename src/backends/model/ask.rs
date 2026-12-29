//! Our request in the library's words, with what each provider needs said differently.

use std::collections::HashMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use opencode_ai::{
    self as ai, AssistantContentPart, AssistantMessage, Capabilities, Compatibility, HttpOptions,
    MaxTokensField, MediaAsset, MediaPart, ModelDefinition, ProviderOptions, ReasoningPart,
    SystemPart, TextPart, ToolCallPart, ToolDefinition, ToolResultContentPart, ToolResultPart,
    ToolResultValue, ToolUpdateKind, UserContentPart, providers as typed,
};
use serde_json::{Value, json};

use super::answer::{Extra, Kept, Part};
use super::providers::{self, CHAT};
use super::{catalog, normalize};
use crate::pdf;
use crate::protocol::{Attachment, Message, Native, Outcome, Request, ToolCall, ToolResult};

/// OpenAI models that take tools through Chat Completions only with reasoning off. Older ones reject
/// the setting. Only a gateway gets this: OpenAI itself is asked through Responses.
const NO_REASONING_WITH_TOOLS: &[&str] =
    &["gpt-5.4", "gpt-5.5", "gpt-5.6", "gpt-6-sol", "gpt-6-luna"];

/// One model at one address, and how it is spoken to.
pub(super) struct Target {
    pub(super) provider: String,
    pub(super) model: String,
    pub(super) effort: Option<String>,
    /// Talking to the vendor itself, not to a gateway that may lag behind it.
    pub(super) direct: bool,
    /// The wire format, by the library's name for it.
    pub(super) api: &'static str,
}

impl Target {
    pub(super) fn new(provider: &str, model: &str, effort: Option<&str>, direct: bool) -> Self {
        let api = match providers::find(provider) {
            Some(known) if direct || provider == "anthropic" => catalog::find(provider, model)
                .and_then(|model| model.api.as_deref())
                .unwrap_or(known.api),
            // What every gateway and every server of one's own speaks.
            _ => CHAT,
        };
        Self {
            provider: provider.into(),
            model: model.into(),
            effort: effort.map(Into::into),
            direct,
            api,
        }
    }

    /// `plan` is for a ChatGPT login, which takes no output limit and no plain list of tools:
    /// <https://developers.openai.com/siwc/token-sharing-open-source/preview-limitations>
    pub(super) fn request(
        &self,
        base: &str,
        request: &Request,
        max_tokens: u32,
        plan: bool,
    ) -> ai::Result<ai::Request> {
        let model = self
            .library(base)
            .try_model_with(self.model.as_str(), self.definition(plan))?;
        let mut asked = ai::Request::messages(model, self.messages(request))
            .system_parts(self.system(&request.system))
            .tools(request.tools.iter().map(|tool| {
                ToolDefinition::new(&tool.name, &tool.description, tool.input_schema.clone())
            }));
        if !plan {
            asked = asked.max_tokens(max_tokens.into());
        }
        if let Some(options) = self.options() {
            asked = asked.provider_options(options);
        }
        if self.provider == "openrouter"
            && let Some(own) = self.openrouter(request)
        {
            asked = asked.http(HttpOptions::default().body(own));
        }
        match &self.effort {
            Some(_) if self.provider == "openrouter" => {}
            Some(effort) => asked = asked.reasoning_effort(effort.as_str()),
            None if self.reasons_only_without_tools() && !request.tools.is_empty() => {
                asked = asked.reasoning_effort("none");
            }
            None => {}
        }
        Ok(asked)
    }

    /// OpenRouter's own settings, if any are needed.
    fn openrouter(&self, request: &Request) -> Option<Value> {
        let mut own = json!({});
        if let Some(effort) = &self.effort {
            // It translates this for each vendor.
            own["reasoning"] = json!({"effort": effort});
        }
        if request.media.keys().any(|file| file.ends_with(".pdf")) {
            // Else it reads the file with a paid service before the model gets it, and only text arrives:
            // <https://openrouter.ai/docs/features/multimodal/pdfs>
            own["plugins"] = json!([{"id": "file-parser", "pdf": {"engine": "native"}}]);
        }
        (own != json!({})).then_some(own)
    }

    fn library(&self, base: &str) -> ai::Provider {
        let provider: ai::Provider = match providers::find(&self.provider) {
            // These two say more in this format than others, and need it back, also behind another
            // address. The library's version of the rest is for their own address only.
            Some(known) if self.direct || matches!(known.id, "deepseek" | "openrouter") => {
                (known.typed)()
            }
            Some(known) if known.id == "anthropic" => {
                typed::anthropic_compatible::AnthropicCompatible::with_id(known.id, base).into()
            }
            _ => typed::openai_compatible::OpenAiCompatible::with_id(self.provider.as_str(), base)
                .into(),
        };
        // The transport adds the credential we chose. The library must not look for one of its own.
        let provider = provider.no_auth().base_url(base);
        if self.provider != "anthropic" {
            return provider;
        }
        let provider = provider.header("anthropic-version", "2026-10-21");
        if !self.direct {
            return provider;
        }
        // Without it a large argument arrives as minutes of silence, then all at once. The library has
        // no `eager_input_streaming` for a tool, which would do the same.
        provider.header("anthropic-beta", "fine-grained-tool-streaming-2025-05-14")
    }

    fn mistral(&self) -> bool {
        catalog::family(&self.provider, &self.model) == "mistralai"
    }

    fn reasons_only_without_tools(&self) -> bool {
        self.provider == "openai"
            && self.api == CHAT
            && NO_REASONING_WITH_TOOLS
                .iter()
                .any(|old| self.model.starts_with(old))
    }

    fn definition(&self, plan: bool) -> ModelDefinition {
        let known = catalog::find(&self.provider, &self.model).filter(|_| self.direct);
        let mut capabilities = Capabilities::default();
        let mut compatibility = Compatibility::default();
        if plan {
            capabilities.tool_updates = Some(vec![ToolUpdateKind::Add]);
        }
        if !self.direct && self.api == "messages" {
            capabilities.reasoning_block_binding = Some(false);
        }
        if self.api == CHAT {
            // Some servers send `[DONE]` and no reason. `answer` tells that from a cut-off answer.
            compatibility.require_finish_reason = Some(false);
            compatibility.require_assistant_content = Some(true);
            // Mistral takes no user message straight after a tool result. For a text `messages` sees to
            // it, but the library makes one of its own for files that a tool returned.
            compatibility.require_assistant_after_tool = Some(self.mistral());
            compatibility.reasoning_field = known.and_then(|model| model.reasoning.clone());
            if known.is_some_and(|model| model.max_tokens) {
                compatibility.max_tokens_field = Some(MaxTokensField::MaxTokens);
            }
            if !self.direct {
                // Newer than many gateways and local servers.
                capabilities.strict_tools = Some(false);
                capabilities.store = Some(false);
                if self.provider != "openai" {
                    compatibility.max_tokens_field = Some(MaxTokensField::MaxTokens);
                }
            }
        }
        ModelDefinition::api(self.api)
            .capabilities(capabilities)
            .compatibility(compatibility)
    }

    fn options(&self) -> Option<ProviderOptions> {
        use typed::anthropic::{AnthropicOptions, AnthropicThinking};
        use typed::openai::OpenAiResponsesOptions;
        match self.provider.as_str() {
            "anthropic" if thinks_adaptively(&self.model) => {
                let thinking = AnthropicThinking::Adaptive {
                    display: Some("summarized".into()),
                    block_binding: None,
                };
                Some(AnthropicOptions::new().thinking(thinking).into())
            }
            // OpenAI rejects a request for summaries from organisations it has not verified.
            "openai" if self.api == "responses" => Some(
                OpenAiResponsesOptions::default()
                    .reasoning_summary("none")
                    .into(),
            ),
            _ => None,
        }
    }

    fn system(&self, blocks: &[String]) -> Vec<SystemPart> {
        let blocks: Vec<&str> = blocks
            .iter()
            .map(String::as_str)
            .filter(|block| !block.trim().is_empty())
            .collect();
        if self.api == "messages" {
            // Apart, so that the ones that never change stay in the cache.
            return blocks.into_iter().map(SystemPart::new).collect();
        }
        // Many chat templates accept a single system message.
        let whole = blocks.join("\n\n");
        (!whole.is_empty())
            .then(|| SystemPart::new(whole))
            .into_iter()
            .collect()
    }

    fn messages(&self, request: &Request) -> Vec<ai::Message> {
        let mistral = self.mistral();
        let id = |id: &str| normalize::wire_id(id, mistral);
        let mut names: HashMap<&str, String> = HashMap::new();
        let mut wire = Vec::new();
        for message in &request.messages {
            match message {
                // Says nothing, and some providers reject it.
                Message::User { text, .. } if text.trim().is_empty() => {}
                Message::User { text, attachments } => {
                    // Mistral takes no user message straight after a tool result. The library knows
                    // that only in one of the two formats Mistral's models are asked in.
                    if mistral && matches!(wire.last(), Some(ai::Message::Tool(_))) {
                        let done = AssistantContentPart::Text(TextPart::new("Done."));
                        wire.push(ai::Message::Assistant(AssistantMessage::new(vec![done])));
                    }
                    let said = UserContentPart::Text(TextPart::new(text));
                    let files = files(attachments, &request.media).into_iter().map(apart);
                    let content = [said].into_iter().chain(files).collect();
                    wire.push(ai::Message::User(ai::UserMessage::new(content)));
                }
                Message::Assistant {
                    text,
                    calls,
                    native,
                } => {
                    names.extend(
                        calls
                            .iter()
                            .map(|call| (call.id.as_str(), normalize::wire_name(&call.name))),
                    );
                    let parts = self.assistant(text, calls, native.as_ref(), &id);
                    if !parts.is_empty() {
                        wire.push(ai::Message::Assistant(AssistantMessage::new(parts)));
                    }
                }
                Message::Tool { results } => {
                    // Cohere's tool results are text only, so there the files follow in a message of
                    // their own. Where that is so in Chat Completions, the library does it.
                    let mut after = Vec::new();
                    let content = results.iter().map(|result| {
                        let mut files = files(&result.attachments, &request.media);
                        if self.api == "cohere-chat" {
                            after.extend(files.drain(..).map(apart));
                        }
                        let name = names.get(result.call_id.as_str());
                        let name = name.map_or("unknown", String::as_str);
                        ToolResultPart::new(id(&result.call_id), name, value(result, files))
                    });
                    let content = content.collect();
                    wire.push(ai::Message::Tool(ai::ToolMessage { content }));
                    if !after.is_empty() {
                        wire.push(ai::Message::User(ai::UserMessage::new(after)));
                    }
                }
            }
        }
        wire
    }

    fn assistant(
        &self,
        text: &str,
        calls: &[ToolCall],
        native: Option<&Native>,
        id: &impl Fn(&str) -> String,
    ) -> Vec<AssistantContentPart> {
        let call = |call: &ToolCall, extra: Option<Extra>| {
            let mut part = ToolCallPart::new(
                id(&call.id),
                normalize::wire_name(&call.name),
                call.arguments.clone(),
            );
            part.native = extra;
            AssistantContentPart::ToolCall(part)
        };
        let said = || {
            let text = (!text.trim().is_empty()).then(|| TextPart::new(text));
            text.map(AssistantContentPart::Text)
        };
        let Some(kept) = native.and_then(|native| self.kept(native, calls)) else {
            let mut parts: Vec<_> = said().into_iter().collect();
            parts.extend(calls.iter().map(|made| call(made, None)));
            self.sign_foreign_call(&mut parts);
            return parts;
        };
        let whole: String = kept
            .iter()
            .filter_map(|part| match part {
                Part::Text(text, _) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        // Not when a call was found in the text and taken out of it.
        let same_text = whole == text;
        let mut parts = Vec::new();
        let mut said = said().filter(|_| !same_text);
        for part in kept {
            match part {
                Part::Reasoning(text, extra) => {
                    let mut thought = ReasoningPart::new(text);
                    thought.native = extra;
                    parts.push(AssistantContentPart::Reasoning(thought));
                }
                Part::Text(text, extra) if same_text && !text.trim().is_empty() => {
                    let mut text = TextPart::new(text);
                    text.native = extra;
                    parts.push(AssistantContentPart::Text(text));
                }
                Part::Text(..) => {}
                Part::Call(of, extra) => {
                    parts.extend(said.take());
                    let made = calls.iter().find(|made| made.id == of);
                    parts.extend(made.map(|made| call(made, extra)));
                }
            }
        }
        parts.extend(said);
        parts
    }

    /// The stored parts, if this model made them in this format and they still hold exactly these
    /// calls. Thinking that led to nothing is not worth a turn of its own.
    fn kept(&self, native: &Native, calls: &[ToolCall]) -> Option<Vec<Part>> {
        if native.provider != self.provider {
            return None;
        }
        let kept: Kept = serde_json::from_value(native.value.clone()).ok()?;
        // Signed by the vendor behind the model, so useless to any other model. DeepSeek rejects a
        // history with tools whose reasoning was left out, and shares it between its models.
        let ours = kept.model == self.model || self.provider == "deepseek";
        let ids: Vec<&String> = kept
            .parts
            .iter()
            .filter_map(|part| match part {
                Part::Call(id, _) => Some(id),
                _ => None,
            })
            .collect();
        let same_calls =
            ids.len() == calls.len() && calls.iter().all(|call| ids.contains(&&call.id));
        let speaks = kept.parts.iter().any(|part| match part {
            Part::Reasoning(..) => false,
            Part::Text(text, _) => !text.trim().is_empty(),
            Part::Call(..) => true,
        });
        (ours && kept.api == self.api && same_calls && speaks).then_some(kept.parts)
    }

    /// Gemini rejects a first call without its signature. This is Google's documented value for a call
    /// that another model made. In Google's own formats the library adds it.
    fn sign_foreign_call(&self, parts: &mut [AssistantContentPart]) {
        if self.provider != "gemini" || self.api != CHAT || self.model.starts_with("gemini-2") {
            return;
        }
        let first = parts.iter_mut().find_map(|part| match part {
            AssistantContentPart::ToolCall(call) => Some(call),
            _ => None,
        });
        if let Some(call) = first {
            let skip = json!({"google": {"thought_signature": "skip_thought_signature_validator"}});
            let extra = [("extraContent".to_owned(), skip)].into_iter().collect();
            call.native = Some([("gemini".to_owned(), extra)].into());
        }
    }
}

/// A picture or a PDF, ready to be sent.
struct File<'a> {
    mime: &'a str,
    base64: String,
    /// Of a PDF. OpenAI tells by the ending what it is.
    name: Option<String>,
}

fn files<'a>(attached: &'a [Attachment], contents: &HashMap<String, Vec<u8>>) -> Vec<File<'a>> {
    let known = attached.iter().filter_map(|one| {
        Some(File {
            mime: &one.mime,
            base64: STANDARD.encode(contents.get(&one.file)?),
            name: (one.mime == pdf::MIME).then(|| {
                let name = one.name.rsplit('/').next().unwrap_or_default();
                format!("{}.pdf", name.trim_end_matches(".pdf"))
            }),
        })
    });
    known.collect()
}

/// In a message of the user.
fn apart(file: File) -> UserContentPart {
    let mut part = MediaPart::new(MediaAsset::from_base64(file.base64, file.mime));
    part.filename = file.name;
    UserContentPart::Media(part)
}

fn value(result: &ToolResult, files: Vec<File>) -> ToolResultValue {
    let failed = result.outcome != Outcome::Success;
    if files.is_empty() {
        return match failed {
            true => ToolResultValue::error(&result.content),
            false => ToolResultValue::text(&result.content),
        };
    }
    // The library's error is text only.
    let text = match failed {
        true => format!("This failed:\n{}", result.content),
        false => result.content.clone(),
    };
    let files = files.into_iter().map(|file| ToolResultContentPart::File {
        uri: None,
        data: Some(file.base64),
        mime: file.mime.into(),
        filename: file.name,
    });
    ToolResultValue::Content {
        value: [ToolResultContentPart::Text { text }]
            .into_iter()
            .chain(files)
            .collect(),
    }
}

/// Older models take a fixed thinking budget instead, and reject this setting.
fn thinks_adaptively(model: &str) -> bool {
    ![
        "claude-3",
        "claude-haiku-4-5",
        "claude-sonnet-4-5",
        "claude-opus-4-5",
        "claude-opus-4-1",
    ]
    .iter()
    .any(|old| model.starts_with(old))
}
