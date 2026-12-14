use std::time::Duration;

use aisdk::core::language_model::{
    LanguageModelOptions, LanguageModelResponse, LanguageModelResponseContentType, LanguageModelStreamChunk,
    ProviderStream,
};
use aisdk::core::tools::{Tool, ToolCallInfo, ToolContext, ToolDetails, ToolExecute};
use aisdk::core::{
    AssistantMessage, DynamicModel, LanguageModel, LanguageModelRequest, LanguageModelStreamChunkType, Message,
    Messages, StreamTextResponse, UserMessage,
};
use aisdk::extensions::Extensions;
use aisdk::providers::{Anthropic, Google, OpenAICompatible};
use futures::StreamExt;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::config::services::{Ai, AiProtocol, AiProvider, redacted_url};

const AI_TIMEOUT: Duration = Duration::from_secs(120);
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const SCHEMA_INSTRUCTION: &str = "Return exactly one JSON value matching this schema. No prose or Markdown.";

/// Sanitized stream failure categories, safe to persist and broadcast: SDK chunk
/// errors embed upstream text, so consumers record these instead of the raw string.
pub(crate) const STREAM_FAILED: &str = "AI stream failed";
pub(crate) const STREAM_INCOMPLETE: &str = "AI stream incomplete";
pub(crate) const STREAM_INTERRUPTED: &str = "AI stream interrupted before a terminal event";

/// Tracks whether a streamed turn reached a terminal event.
///
/// A step is terminal when its text or reasoning block ends (`TextEnd` /
/// `ReasoningEnd`); any later delta or tool activity clears it. A start event
/// arriving while the same kind of block is still open means the provider
/// restarted the step without finishing it (aisdk re-requests the step when a
/// provider stream ends without a finish event), which is classified as
/// interrupted so the consumer stops instead of replaying the turn.
#[derive(Default)]
pub(crate) struct StreamWatch {
    terminal: bool,
    text_open: bool,
    reasoning_open: bool,
    tool_open: bool,
}

impl StreamWatch {
    pub(crate) fn observe(&mut self, chunk: &LanguageModelStreamChunkType) -> Result<(), &'static str> {
        match chunk {
            LanguageModelStreamChunkType::TextStart => {
                if self.text_open || self.tool_open {
                    return Err(STREAM_INTERRUPTED);
                }
                self.text_open = true;
                self.terminal = false;
            }
            LanguageModelStreamChunkType::TextDelta(_) => {
                self.text_open = true;
                self.terminal = false;
            }
            LanguageModelStreamChunkType::TextEnd => {
                self.text_open = false;
                self.terminal = true;
            }
            LanguageModelStreamChunkType::ReasoningStart => {
                if self.reasoning_open || self.tool_open {
                    return Err(STREAM_INTERRUPTED);
                }
                self.reasoning_open = true;
                self.terminal = false;
            }
            LanguageModelStreamChunkType::ReasoningDelta(_) => {
                self.reasoning_open = true;
                self.terminal = false;
            }
            LanguageModelStreamChunkType::ReasoningEnd => {
                self.reasoning_open = false;
                self.terminal = true;
            }
            // A tool call closes any text or reasoning block from the same step;
            // the step only terminates again with the following final block.
            LanguageModelStreamChunkType::ToolCallStart(_) => {
                self.text_open = false;
                self.reasoning_open = false;
                self.tool_open = true;
                self.terminal = false;
            }
            LanguageModelStreamChunkType::ToolCallAvailable(_) | LanguageModelStreamChunkType::ToolCallEnd(_) => {
                self.text_open = false;
                self.reasoning_open = false;
                self.tool_open = false;
                self.terminal = false;
            }
            LanguageModelStreamChunkType::ToolCallDelta { .. } => {
                self.tool_open = true;
                self.terminal = false;
            }
            _ => {}
        }

        Ok(())
    }

    pub(crate) fn finish(&self) -> Result<(), &'static str> {
        if self.terminal { Ok(()) } else { Err(STREAM_INTERRUPTED) }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AiError {
    #[error("AI_API_KEY is not set; add it to .env before scanning.")]
    MissingKey,
    #[error("unknown AI_REASONING_EFFORT `{0}`; use none, minimal, low, medium, high, xhigh, or max")]
    InvalidReasoningEffort(String),
    #[error("AI request failed: {0}")]
    Request(String),
    #[error("AI returned an invalid response: {0}")]
    InvalidResponse(String),
}

/// Capability outcome of a connection probe, safe to persist and display.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProbeStatus {
    Ok,
    Unavailable,
    Failed,
    Skipped,
}

/// Safe reason code paired with a non-`ok` probe status. Never carries
/// upstream text, keys, or response content.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeReason {
    Unauthorized,
    RateLimited,
    InvalidModel,
    Unsupported,
    Timeout,
    Transport,
    InvalidResponse,
    ServiceUnavailable,
    Redirect,
}

/// Result of [`AiClient::probe`]: structured generation and streamed tools
/// are reported separately, with an optional safe reason per capability.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ProbeReport {
    pub structured: ProbeStatus,
    pub tools: ProbeStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_reason: Option<ProbeReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools_reason: Option<ProbeReason>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ProbeOk {
    ok: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct EchoProbeInput {
    #[allow(dead_code)]
    value: String,
}

/// Maps a sanitized [`AiError`] to a probe outcome. The boolean marks
/// credential/transport failures after which the second probe is skipped.
pub(crate) fn probe_failure(error: &AiError) -> (ProbeStatus, ProbeReason, bool) {
    match error {
        AiError::InvalidResponse(_) => (ProbeStatus::Failed, ProbeReason::InvalidResponse, false),
        AiError::MissingKey => (ProbeStatus::Failed, ProbeReason::Unauthorized, true),
        AiError::InvalidReasoningEffort(_) => (ProbeStatus::Failed, ProbeReason::Unsupported, true),
        AiError::Request(message) => {
            if let Some(code) = message
                .strip_prefix("AI provider returned HTTP ")
                .and_then(|status| status.trim().parse::<u16>().ok())
            {
                return match code {
                    401 | 403 => (ProbeStatus::Failed, ProbeReason::Unauthorized, true),
                    408 => (ProbeStatus::Unavailable, ProbeReason::Timeout, true),
                    429 => (ProbeStatus::Unavailable, ProbeReason::RateLimited, false),
                    404 => (ProbeStatus::Failed, ProbeReason::InvalidModel, false),
                    400 => (ProbeStatus::Failed, ProbeReason::Unsupported, false),
                    300..=399 => (ProbeStatus::Failed, ProbeReason::Redirect, true),
                    500..=599 => (ProbeStatus::Unavailable, ProbeReason::ServiceUnavailable, false),
                    _ => (ProbeStatus::Failed, ProbeReason::Unsupported, false),
                };
            }
            if message.contains("timed out") {
                (ProbeStatus::Unavailable, ProbeReason::Timeout, true)
            } else {
                (ProbeStatus::Unavailable, ProbeReason::Transport, true)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiEffort {
    None,
    Minimal,
    Low,
    Medium,
    High,
    XHigh,
    Max,
}

impl AiEffort {
    pub fn parse(value: &str) -> Result<Self, AiError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "none" | "off" => Ok(Self::None),
            "minimal" | "min" => Ok(Self::Minimal),
            "low" => Ok(Self::Low),
            "medium" | "mid" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "xhigh" | "x-high" | "extra-high" => Ok(Self::XHigh),
            "max" | "maximum" => Ok(Self::Max),
            _ => Err(AiError::InvalidReasoningEffort(value.to_string())),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
            Self::Max => "max",
        }
    }

    pub fn request_body(self) -> serde_json::Value {
        serde_json::json!({ "reasoning": { "effort": self.as_str() } })
    }
}

/// The standalone `ai_revision` newly queued work must pin. `None` on
/// hosted runs, where jobs keep their serialized shape unchanged.
pub fn current_ai_pin() -> Option<u64> {
    #[cfg(feature = "standalone")]
    return crate::standalone::credentials::current_ai_revision();
    #[cfg(not(feature = "standalone"))]
    None
}

/// A pinned job whose standalone destination/model/key moved after it
/// was queued must stop before its first provider call and ask for a
/// user restart instead of silently sending content to a new endpoint.
pub fn ai_pin_mismatch(pinned: Option<u64>) -> Option<String> {
    #[cfg(feature = "standalone")]
    return crate::standalone::credentials::pin_mismatch(pinned);
    #[cfg(not(feature = "standalone"))]
    {
        let _ = pinned;
        None
    }
}

pub struct AiClient {
    provider: AiProvider,
    model: String,
    api_key: String,
    base_url: String,
    reasoning_effort: Option<AiEffort>,
    session_id: Option<String>,
}

const fn is_legacy_provider(provider: AiProvider) -> bool {
    matches!(
        provider,
        AiProvider::OpenRouter | AiProvider::OpenAi | AiProvider::OpenCode | AiProvider::OpenCodeGo
    )
}

fn header_value(value: &str, field: &str, max_chars: usize) -> Result<String, AiError> {
    if value.chars().count() > max_chars || !value.is_ascii() || value.chars().any(char::is_control) {
        return Err(AiError::Request(format!("{field} is invalid")));
    }

    Ok(value.to_string())
}

fn safe_request_error(error: &aisdk::Error) -> AiError {
    match error {
        aisdk::Error::ApiError {
            status_code: Some(status),
            ..
        } => AiError::Request(format!("AI provider returned HTTP {}", status.as_u16())),
        _ => AiError::Request("AI request failed".into()),
    }
}

impl std::fmt::Debug for AiClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiClient")
            .field("provider", &self.provider)
            .field("model", &self.model)
            .field("api_key", &"[redacted]")
            .field("base_url", &redacted_url(&self.base_url))
            .field("reasoning_effort", &self.reasoning_effort)
            .field("session_id", &self.session_id.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

impl AiClient {
    pub fn new(config: &Ai) -> Result<Self, AiError> {
        let model = config.model.trim();
        if model.is_empty() || model.chars().count() > 200 {
            return Err(AiError::Request("AI_MODEL is invalid".into()));
        }

        if config.provider.protocol() == AiProtocol::Gemini
            && (!model
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
                || model.contains(".."))
        {
            return Err(AiError::Request("AI_MODEL is invalid".into()));
        }

        let api_key_raw = config
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .ok_or(AiError::MissingKey)?;
        let api_key = header_value(api_key_raw, "AI_API_KEY", 4096)?;

        let reasoning_effort = config
            .reasoning_effort
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(AiEffort::parse)
            .transpose()?;

        if reasoning_effort.is_some_and(|effort| effort != AiEffort::None) && !is_legacy_provider(config.provider) {
            return Err(AiError::Request(
                "AI_REASONING_EFFORT is not supported for the configured AI provider".into(),
            ));
        }

        let session_id = config
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| header_value(value, "AI_SESSION_ID", 256))
            .transpose()?;

        let base_url = config
            .resolved_url()
            .map_err(AiError::Request)?
            .to_string()
            .trim_end_matches('/')
            .to_string();

        if let Some(actual) = config.base_url_provider_mismatch() {
            tracing::warn!(
                provider = config.provider.slug(),
                base_url_provider = actual.slug(),
                "AI_BASE_URL belongs to another provider; the API key will be sent to that host"
            );
        }

        Ok(Self {
            provider: config.provider,
            model: model.to_string(),
            api_key,
            base_url,
            reasoning_effort,
            session_id,
        })
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn reasoning_effort(&self) -> Option<AiEffort> {
        self.reasoning_effort
    }

    pub fn compatible(&self) -> Result<OpenAICompatible<DynamicModel>, AiError> {
        let mut builder = OpenAICompatible::<DynamicModel>::builder()
            .provider_name(self.provider.slug())
            .model_name(&self.model)
            .api_key(&self.api_key)
            .base_url(&self.base_url);

        if matches!(self.provider, AiProvider::OpenCode | AiProvider::OpenCodeGo) {
            let session = self.session_id.as_deref().unwrap_or("ses_cv_rust");
            builder = builder.headers(std::collections::HashMap::from([(
                "x-opencode-session".to_string(),
                session.to_string(),
            )]));
        }

        if is_legacy_provider(self.provider)
            && let Some(effort) = self.reasoning_effort
        {
            builder = builder.body(effort.request_body());
        }

        builder.build().map_err(|error| safe_request_error(&error))
    }

    pub fn google(&self) -> Result<Google<DynamicModel>, AiError> {
        let origin = self.base_url.strip_suffix("/v1beta").unwrap_or(&self.base_url);

        Google::<DynamicModel>::builder()
            .model_name(&self.model)
            .api_key(&self.api_key)
            .base_url(origin)
            .build()
            .map_err(|error| safe_request_error(&error))
    }

    pub fn anthropic(&self) -> Result<Anthropic<DynamicModel>, AiError> {
        Anthropic::<DynamicModel>::builder()
            .model_name(&self.model)
            .api_key(&self.api_key)
            .base_url(&self.base_url)
            .build()
            .map_err(|error| safe_request_error(&error))
    }

    pub async fn stream_chat(
        &self,
        system: String,
        messages: Messages,
        tools: Vec<Tool>,
    ) -> Result<StreamTextResponse, AiError> {
        match self.provider.protocol() {
            AiProtocol::Compatible => {
                let model = self.compatible()?;
                stream_with(model, system, messages, tools).await
            }
            AiProtocol::Messages => {
                let model = self.anthropic()?;
                stream_with(CompleteToolCalls(model), system, messages, tools).await
            }
            AiProtocol::Gemini => {
                let model = self.google()?;
                stream_with(model, system, messages, tools).await
            }
        }
    }

    pub(crate) async fn generate<T>(&self, system: &str, prompt: String) -> Result<T, AiError>
    where
        T: JsonSchema + DeserializeOwned,
    {
        match self.provider.protocol() {
            AiProtocol::Compatible => {
                let model = self.compatible()?;
                generate_with(model, system, prompt, is_legacy_provider(self.provider), 2, AI_TIMEOUT).await
            }
            AiProtocol::Messages => {
                let model = self.anthropic()?;
                generate_with(model, system, prompt, false, 2, AI_TIMEOUT).await
            }
            AiProtocol::Gemini => {
                let model = self.google()?;
                generate_with(model, system, prompt, false, 2, AI_TIMEOUT).await
            }
        }
    }

    /// Safe, capability-specific connection test using synthetic payloads
    /// only: a `{ "ok": true }` generation, then one isolated `echo_probe`
    /// streamed tool call. Each capability is bounded to 15 seconds with no
    /// retries; the tools probe is skipped after a credential or transport
    /// failure. The report never contains raw responses, keys, or prompts.
    pub async fn probe(&self) -> ProbeReport {
        let (structured, structured_reason, skip_tools) = match self.probe_structured().await {
            Ok(()) => (ProbeStatus::Ok, None, false),
            Err((status, reason, skip)) => (status, Some(reason), skip),
        };

        if skip_tools {
            return ProbeReport {
                structured,
                tools: ProbeStatus::Skipped,
                structured_reason,
                tools_reason: None,
            };
        }

        let (tools, tools_reason) = match self.probe_tools().await {
            Ok(()) => (ProbeStatus::Ok, None),
            Err((status, reason, _)) => (status, Some(reason)),
        };

        ProbeReport {
            structured,
            tools,
            structured_reason,
            tools_reason,
        }
    }

    async fn probe_structured(&self) -> Result<(), (ProbeStatus, ProbeReason, bool)> {
        let result: Result<ProbeOk, AiError> = match self.provider.protocol() {
            AiProtocol::Compatible => {
                let model = self.compatible().map_err(|error| probe_failure(&error))?;
                generate_with(
                    model,
                    "You are a connectivity probe.",
                    "Return {\"ok\":true}".into(),
                    is_legacy_provider(self.provider),
                    0,
                    PROBE_TIMEOUT,
                )
                .await
            }
            AiProtocol::Messages => {
                let model = self.anthropic().map_err(|error| probe_failure(&error))?;
                generate_with(
                    model,
                    "You are a connectivity probe.",
                    "Return {\"ok\":true}".into(),
                    false,
                    0,
                    PROBE_TIMEOUT,
                )
                .await
            }
            AiProtocol::Gemini => {
                let model = self.google().map_err(|error| probe_failure(&error))?;
                generate_with(
                    model,
                    "You are a connectivity probe.",
                    "Return {\"ok\":true}".into(),
                    false,
                    0,
                    PROBE_TIMEOUT,
                )
                .await
            }
        };

        match result {
            Ok(reply) if reply.ok => Ok(()),
            Ok(_) => Err((ProbeStatus::Failed, ProbeReason::InvalidResponse, false)),
            Err(error) => Err(probe_failure(&error)),
        }
    }

    async fn probe_tools(&self) -> Result<(), (ProbeStatus, ProbeReason, bool)> {
        let calls = Arc::new(AtomicUsize::new(0));
        let tool_calls = calls.clone();
        let tool = Tool {
            name: "echo_probe".into(),
            description: "Synthetic connectivity probe tool".into(),
            input_schema: schemars::schema_for!(EchoProbeInput),
            execute: ToolExecute::from_sync(move |_ctx: ToolContext, params: serde_json::Value| {
                if params.get("value").and_then(serde_json::Value::as_str) == Some("probe") {
                    tool_calls.fetch_add(1, Ordering::SeqCst);
                }
                Ok("probe-result".to_string())
            }),
        };

        let consume = async {
            let mut response = self
                .stream_chat(
                    "You are a connectivity probe. Call the echo_probe tool exactly once with value \"probe\".".into(),
                    vec![Message::User(UserMessage::new("probe"))],
                    vec![tool],
                )
                .await
                .map_err(|error| probe_failure(&error))?;

            let mut watch = StreamWatch::default();
            while let Some(chunk) = response.stream.next().await {
                match chunk {
                    LanguageModelStreamChunkType::Failed(_) | LanguageModelStreamChunkType::Incomplete(_) => {
                        return Err((ProbeStatus::Failed, ProbeReason::InvalidResponse, false));
                    }
                    _ => {
                        if watch.observe(&chunk).is_err() {
                            return Err((ProbeStatus::Failed, ProbeReason::InvalidResponse, false));
                        }
                    }
                }
            }
            watch
                .finish()
                .map_err(|_| (ProbeStatus::Failed, ProbeReason::InvalidResponse, false))?;
            Ok(())
        };

        match tokio::time::timeout(PROBE_TIMEOUT, consume).await {
            Err(_) => Err((ProbeStatus::Unavailable, ProbeReason::Timeout, true)),
            Ok(Err(failure)) => Err(failure),
            Ok(Ok(())) if calls.load(Ordering::SeqCst) == 1 => Ok(()),
            Ok(Ok(())) => Err((ProbeStatus::Failed, ProbeReason::Unsupported, false)),
        }
    }
}

/// aisdk 0.6.20's Anthropic stream terminates at a tool_use block's
/// `content_block_stop` (a `futures::stream::Scan` returning `None`), before
/// `message_stop` can emit the finished tool call. The core loop then
/// re-requests the same step and the tool never runs. Finish any accumulated
/// tool calls when the provider stream ends cleanly; an error item passes
/// through untouched so truncated streams stay interrupted, never completed.
/// Unparseable accumulated args fail the item the same way instead of
/// executing the tool with substituted empty input.
#[derive(Clone, Debug)]
struct CompleteToolCalls(Anthropic<DynamicModel>);

impl aisdk::core::capabilities::TextInputSupport for CompleteToolCalls {}
impl aisdk::core::capabilities::ToolCallSupport for CompleteToolCalls {}

#[async_trait::async_trait]
impl LanguageModel for CompleteToolCalls {
    fn name(&self) -> String {
        self.0.name()
    }

    async fn generate_text(&mut self, options: LanguageModelOptions) -> Result<LanguageModelResponse, aisdk::Error> {
        self.0.generate_text(options).await
    }

    async fn stream_text(&mut self, options: LanguageModelOptions) -> Result<ProviderStream, aisdk::Error> {
        let inner = self.0.stream_text(options).await?;

        Ok(Box::pin(futures::stream::unfold(
            CompleteState {
                inner,
                text: String::new(),
                reasoning: String::new(),
                tools: Vec::new(),
                done: false,
            },
            |mut state| async move {
                if state.done {
                    return None;
                }

                match state.inner.next().await {
                    Some(Ok(chunks)) => {
                        state.observe(&chunks);
                        Some((Ok(chunks), state))
                    }
                    Some(Err(error)) => {
                        state.done = true;
                        Some((Err(error), state))
                    }
                    None => {
                        state.done = true;
                        match state.finish() {
                            Some(Ok(chunks)) => Some((Ok(chunks), state)),
                            Some(Err(error)) => Some((Err(error), state)),
                            None => None,
                        }
                    }
                }
            },
        )))
    }
}

struct PendingTool {
    details: ToolDetails,
    args: String,
}

struct CompleteState {
    inner: ProviderStream,
    text: String,
    reasoning: String,
    tools: Vec<PendingTool>,
    done: bool,
}

impl CompleteState {
    fn observe(&mut self, chunks: &[LanguageModelStreamChunk]) {
        for chunk in chunks {
            match chunk {
                LanguageModelStreamChunk::Delta(LanguageModelStreamChunkType::TextDelta(delta)) => {
                    self.text.push_str(delta);
                }
                LanguageModelStreamChunk::Delta(LanguageModelStreamChunkType::ReasoningDelta(delta)) => {
                    self.reasoning.push_str(delta);
                }
                LanguageModelStreamChunk::Delta(LanguageModelStreamChunkType::ToolCallStart(details)) => {
                    if !self.tools.iter().any(|tool| tool.details.id == details.id) {
                        self.tools.push(PendingTool {
                            details: details.clone(),
                            args: String::new(),
                        });
                    }
                }
                LanguageModelStreamChunk::Delta(LanguageModelStreamChunkType::ToolCallDelta { id, delta }) => {
                    if let Some(tool) = self.tools.iter_mut().find(|tool| &tool.details.id == id) {
                        tool.args.push_str(delta);
                    }
                }
                LanguageModelStreamChunk::Done(message) => match &message.content {
                    LanguageModelResponseContentType::Text(_) => self.text.clear(),
                    LanguageModelResponseContentType::Reasoning { .. } => self.reasoning.clear(),
                    LanguageModelResponseContentType::ToolCall(info) => {
                        self.tools.retain(|tool| tool.details.id != info.tool.id);
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }

    fn finish(&mut self) -> Option<Result<Vec<LanguageModelStreamChunk>, aisdk::Error>> {
        if self.tools.is_empty() {
            return None;
        }

        let mut chunks = Vec::new();

        if !self.reasoning.is_empty() {
            chunks.push(LanguageModelStreamChunk::Done(AssistantMessage {
                content: LanguageModelResponseContentType::Reasoning {
                    content: std::mem::take(&mut self.reasoning),
                    extensions: Extensions::default(),
                },
                usage: None,
            }));
        }

        if !self.text.is_empty() {
            chunks.push(LanguageModelStreamChunk::Done(AssistantMessage {
                content: LanguageModelResponseContentType::Text(std::mem::take(&mut self.text)),
                usage: None,
            }));
        }

        for tool in std::mem::take(&mut self.tools) {
            // Empty accumulated args are a legitimate no-input call (the
            // provider maps them to {}), but unparseable args — malformed
            // JSON or a max-tokens truncation — must never execute. The SDK
            // runs tools without schema validation, so substituting {} would
            // run a real tool once with wrong arguments. Mirror the
            // provider's own message_stop handling (which emits no tool call
            // on invalid JSON) by failing the item instead: the core loop
            // surfaces Failed and breaks, and consumers classify interrupted.
            let input = if tool.args.trim().is_empty() {
                serde_json::Value::Object(serde_json::Map::new())
            } else {
                match serde_json::from_str(&tool.args) {
                    Ok(input) => input,
                    Err(_) => {
                        return Some(Err(aisdk::Error::ToolCallError(
                            "Anthropic tool call arguments were malformed".into(),
                        )));
                    }
                }
            };
            chunks.push(LanguageModelStreamChunk::Done(AssistantMessage {
                content: LanguageModelResponseContentType::ToolCall(ToolCallInfo {
                    tool: tool.details,
                    input,
                    extensions: Extensions::default(),
                }),
                usage: None,
            }));
        }

        Some(Ok(chunks))
    }
}

/// Streams with tools attached once. Retries are disabled: a dropped or
/// truncated stream must surface as an interrupted turn, never as a replayed
/// request that could execute a tool a second time.
async fn stream_with<M>(
    model: M,
    system: String,
    messages: Messages,
    tools: Vec<Tool>,
) -> Result<StreamTextResponse, AiError>
where
    M: LanguageModel + aisdk::core::capabilities::TextInputSupport + aisdk::core::capabilities::ToolCallSupport,
{
    let mut builder = LanguageModelRequest::builder()
        .model(model)
        .system(system)
        .messages(messages)
        .temperature(0u32)
        .max_retries(0u32);

    for tool in tools {
        builder = builder.with_tool(tool);
    }

    let mut request = builder.build();
    request.stream_text().await.map_err(|error| safe_request_error(&error))
}

async fn generate_with<M, T>(
    model: M,
    system: &str,
    prompt: String,
    use_sdk_schema: bool,
    retries: u32,
    timeout: Duration,
) -> Result<T, AiError>
where
    M: LanguageModel,
    T: JsonSchema + DeserializeOwned,
{
    let system = if use_sdk_schema {
        system.to_string()
    } else {
        let schema = serde_json::to_string(&schemars::schema_for!(T)).unwrap_or_else(|_| "{}".into());
        format!("{system}\n\n{SCHEMA_INSTRUCTION}\n{schema}")
    };

    let mut builder = LanguageModelRequest::builder().model(model).prompt(prompt);
    builder.system = Some(system);

    if use_sdk_schema {
        builder.schema = Some(schemars::schema_for!(T));
    }

    let mut request = builder.temperature(0u32).max_retries(retries).build();

    let response = tokio::time::timeout(timeout, request.generate_text())
        .await
        .map_err(|_| AiError::Request("timed out".into()))?
        .map_err(|error| safe_request_error(&error))?;

    response
        .into_schema::<T>()
        .map_err(|_| AiError::InvalidResponse("AI response did not match the requested schema".into()))
}
