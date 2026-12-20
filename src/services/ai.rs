use std::time::Duration;

use aisdk::core::language_model::{
    LanguageModelOptions, LanguageModelResponse, LanguageModelResponseContentType, LanguageModelStreamChunk,
    ProviderStream, StopReason,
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
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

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

#[derive(thiserror::Error)]
pub enum AiError {
    #[error("AI_API_KEY is not set; add it to .env before scanning.")]
    MissingKey,
    #[error("unknown AI_REASONING_EFFORT `{0}`; use none, minimal, low, medium, high, xhigh, or max")]
    InvalidReasoningEffort(String),
    #[error("AI request failed: {0}")]
    Request(String),
    #[error("AI provider returned HTTP {status}")]
    ProviderHttp {
        status: u16,
        body: String,
        retry_after_seconds: Option<u64>,
    },
    #[error("AI returned an invalid response: {0}")]
    InvalidResponse(String),
}

// The provider body is kept for probe classification only; Debug must not
// leak upstream text into logs or panic output.
impl std::fmt::Debug for AiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingKey => formatter.write_str("MissingKey"),
            Self::InvalidReasoningEffort(value) => {
                formatter.debug_tuple("InvalidReasoningEffort").field(value).finish()
            }
            Self::Request(message) => formatter.debug_tuple("Request").field(message).finish(),
            Self::ProviderHttp {
                status,
                retry_after_seconds,
                ..
            } => formatter
                .debug_struct("ProviderHttp")
                .field("status", status)
                .field("body", &"[redacted]")
                .field("retry_after_seconds", retry_after_seconds)
                .finish(),
            Self::InvalidResponse(message) => formatter.debug_tuple("InvalidResponse").field(message).finish(),
        }
    }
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
    Forbidden,
    QuotaExceeded,
    RateLimited,
    InvalidModel,
    InvalidRequest,
    Unsupported,
    Timeout,
    Transport,
    InvalidResponse,
    ServiceUnavailable,
    Redirect,
}

/// Sanitized detail paired with a probe outcome. `message` is provider text
/// with control characters, secrets, and excess length removed; it never
/// contains raw response bodies, keys, or prompts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ProbeDetail {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_seconds: Option<u64>,
}

/// Result of [`AiClient::probe`]: structured generation and streamed tools
/// are reported separately, with an optional safe reason and detail per
/// capability.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ProbeReport {
    pub structured: ProbeStatus,
    pub tools: ProbeStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_reason: Option<ProbeReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools_reason: Option<ProbeReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_detail: Option<ProbeDetail>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools_detail: Option<ProbeDetail>,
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

#[derive(Clone, Debug)]
struct ProbeFailure {
    status: ProbeStatus,
    reason: ProbeReason,
    detail: Option<ProbeDetail>,
    skip_tools: bool,
}

impl ProbeFailure {
    fn invalid_response(message: &str) -> Self {
        Self {
            status: ProbeStatus::Failed,
            reason: ProbeReason::InvalidResponse,
            detail: Some(ProbeDetail {
                message: Some(message.to_string()),
                ..Default::default()
            }),
            skip_tools: false,
        }
    }

    fn message(message: impl Into<String>) -> Option<ProbeDetail> {
        Some(ProbeDetail {
            message: Some(message.into()),
            ..Default::default()
        })
    }
}

#[derive(Default)]
struct ProviderFields {
    message: Option<String>,
    code: Option<String>,
}

fn provider_error_fields(body: &str) -> ProviderFields {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return ProviderFields::default();
    };
    let error = value.get("error").unwrap_or(&value);
    let message = error
        .get("message")
        .and_then(serde_json::Value::as_str)
        .or_else(|| value.get("message").and_then(serde_json::Value::as_str))
        .or_else(|| error.get("detail").and_then(serde_json::Value::as_str))
        .or_else(|| {
            error
                .pointer("/metadata/remedy_hint")
                .and_then(serde_json::Value::as_str)
        })
        .map(str::to_string);
    let code = error
        .pointer("/metadata/limit_source")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            error
                .pointer("/metadata/error_type")
                .and_then(serde_json::Value::as_str)
        })
        .or_else(|| error.get("code").and_then(serde_json::Value::as_str))
        .or_else(|| error.get("type").and_then(serde_json::Value::as_str))
        .or_else(|| error.get("status").and_then(serde_json::Value::as_str))
        .map(str::to_string);

    ProviderFields { message, code }
}

fn redact_token(word: &str) -> String {
    let token = word.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_');
    const PREFIXES: &[&str] = &["sk-", "sk_", "AIza", "gsk_", "xai-", "oc_"];
    if token.len() > 12 && PREFIXES.iter().any(|prefix| token.starts_with(prefix)) {
        return word.replace(token, "[redacted]");
    }
    word.to_string()
}

fn sanitize_probe_message(raw: &str, api_key: &str) -> Option<String> {
    let cleaned: String = raw.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let mut redact_next = false;
    let mut words = Vec::new();
    for word in cleaned.split_whitespace() {
        if redact_next {
            redact_next = false;
            words.push("[redacted]".to_string());
        } else if word.eq_ignore_ascii_case("bearer") {
            redact_next = true;
            words.push(word.to_string());
        } else {
            words.push(redact_token(word));
        }
    }
    let mut text = words.join(" ");
    if api_key.len() >= 4 {
        text = text.replace(api_key, "[redacted]");
    }
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let mut chars = text.chars();
    let truncated: String = chars.by_ref().take(300).collect();
    Some(if chars.next().is_some() {
        format!("{truncated}…")
    } else {
        truncated
    })
}

fn sanitize_provider_code(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        .take(64)
        .collect();
    (!cleaned.is_empty()).then_some(cleaned)
}

fn error_markers(fields: &ProviderFields) -> String {
    format!(
        "{} {}",
        fields.message.as_deref().unwrap_or_default(),
        fields.code.as_deref().unwrap_or_default()
    )
    .to_ascii_lowercase()
}

fn looks_like_quota(fields: &ProviderFields) -> bool {
    let text = error_markers(fields);
    const MARKERS: &[&str] = &[
        "insufficient_quota",
        "quota",
        "credit",
        "billing",
        "spending",
        "spend",
        "budget",
        "payment",
        "monthly limit",
        "daily limit",
        "usage limit",
        "plan limit",
        "key_limit",
        "balance",
    ];
    MARKERS.iter().any(|marker| text.contains(marker))
}

fn looks_like_missing_model(fields: &ProviderFields) -> bool {
    let text = error_markers(fields);
    const MARKERS: &[&str] = &[
        "model_not_found",
        "model not found",
        "unknown model",
        "no such model",
        "does not exist",
        "no endpoints found",
        "not a valid model",
        "unsupported model",
        "invalid model",
    ];
    MARKERS.iter().any(|marker| text.contains(marker))
}

fn probe_failure_for_http(status: u16, body: &str, retry_after_seconds: Option<u64>, api_key: &str) -> ProbeFailure {
    let fields = provider_error_fields(body);
    let quota = looks_like_quota(&fields);
    let missing_model = looks_like_missing_model(&fields);
    let message = fields
        .message
        .as_deref()
        .and_then(|message| sanitize_probe_message(message, api_key))
        .or_else(|| {
            (200..=299)
                .contains(&status)
                .then(|| "The provider response could not be parsed.".to_string())
        });
    let detail = ProbeDetail {
        message,
        http_status: Some(status),
        provider_code: fields.code.as_deref().and_then(sanitize_provider_code),
        retry_after_seconds,
    };

    let (status, reason, skip_tools) = match status {
        200..=299 => (ProbeStatus::Failed, ProbeReason::InvalidResponse, false),
        401 => (ProbeStatus::Failed, ProbeReason::Unauthorized, true),
        403 if quota => (ProbeStatus::Failed, ProbeReason::QuotaExceeded, true),
        403 => (ProbeStatus::Failed, ProbeReason::Forbidden, true),
        402 => (ProbeStatus::Failed, ProbeReason::QuotaExceeded, true),
        404 => (ProbeStatus::Failed, ProbeReason::InvalidModel, true),
        429 if quota => (ProbeStatus::Failed, ProbeReason::QuotaExceeded, true),
        429 => (ProbeStatus::Unavailable, ProbeReason::RateLimited, true),
        408 => (ProbeStatus::Unavailable, ProbeReason::Timeout, true),
        300..=399 => (ProbeStatus::Failed, ProbeReason::Redirect, true),
        500..=599 => (ProbeStatus::Unavailable, ProbeReason::ServiceUnavailable, true),
        400..=499 if quota => (ProbeStatus::Failed, ProbeReason::QuotaExceeded, true),
        400..=499 if missing_model => (ProbeStatus::Failed, ProbeReason::InvalidModel, true),
        400..=499 => (ProbeStatus::Failed, ProbeReason::InvalidRequest, false),
        _ if quota => (ProbeStatus::Failed, ProbeReason::QuotaExceeded, true),
        _ if missing_model => (ProbeStatus::Failed, ProbeReason::InvalidModel, true),
        _ => (ProbeStatus::Failed, ProbeReason::InvalidRequest, false),
    };

    ProbeFailure {
        status,
        reason,
        detail: Some(detail),
        skip_tools,
    }
}

/// Maps a sanitized [`AiError`] to a probe outcome. `skip_tools` marks
/// failures after which the tool probe would just repeat the same error.
fn probe_failure(error: &AiError, api_key: &str) -> ProbeFailure {
    match error {
        AiError::ProviderHttp {
            status,
            body,
            retry_after_seconds,
        } => probe_failure_for_http(*status, body, *retry_after_seconds, api_key),
        AiError::InvalidResponse(message) => ProbeFailure {
            status: ProbeStatus::Failed,
            reason: ProbeReason::InvalidResponse,
            detail: sanitize_probe_message(message, api_key).map(|message| ProbeDetail {
                message: Some(message),
                ..Default::default()
            }),
            skip_tools: false,
        },
        AiError::MissingKey => ProbeFailure {
            status: ProbeStatus::Failed,
            reason: ProbeReason::Unauthorized,
            detail: ProbeFailure::message("No API key is available for this provider and endpoint."),
            skip_tools: true,
        },
        AiError::InvalidReasoningEffort(_) => ProbeFailure {
            status: ProbeStatus::Failed,
            reason: ProbeReason::Unsupported,
            detail: ProbeFailure::message("The reasoning effort is not supported for this provider."),
            skip_tools: true,
        },
        AiError::Request(message) => {
            if message.contains("timed out") {
                ProbeFailure {
                    status: ProbeStatus::Unavailable,
                    reason: ProbeReason::Timeout,
                    detail: None,
                    skip_tools: true,
                }
            } else {
                ProbeFailure {
                    status: ProbeStatus::Unavailable,
                    reason: ProbeReason::Transport,
                    detail: None,
                    skip_tools: true,
                }
            }
        }
    }
}

fn probe_failure_from_sdk(error: &aisdk::Error, api_key: &str) -> ProbeFailure {
    match error {
        aisdk::Error::ApiError {
            status_code: Some(status),
            details,
            retry_after_seconds,
        } => probe_failure_for_http(status.as_u16(), details, *retry_after_seconds, api_key),
        aisdk::Error::ApiError {
            status_code: None,
            details,
            ..
        } => {
            let lower = details.to_ascii_lowercase();
            if lower.contains("invalid json")
                || lower.contains("failed to parse")
                || lower.contains("invalid header value")
            {
                ProbeFailure::invalid_response("The provider sent a response that could not be parsed.")
            } else if lower.contains("timed out") || lower.contains("timeout") {
                ProbeFailure {
                    status: ProbeStatus::Unavailable,
                    reason: ProbeReason::Timeout,
                    detail: None,
                    skip_tools: true,
                }
            } else {
                ProbeFailure {
                    status: ProbeStatus::Unavailable,
                    reason: ProbeReason::Transport,
                    detail: None,
                    skip_tools: true,
                }
            }
        }
        _ => ProbeFailure::invalid_response("The provider stream could not be processed."),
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

fn safe_stream_error(error: &aisdk::Error) -> String {
    match error {
        aisdk::Error::ApiError {
            status_code: Some(status),
            ..
        } => {
            let status = status.as_u16();
            match status {
                401 => "AI provider rejected your API key.".into(),
                402 => "AI provider quota or balance exhausted.".into(),
                403 => "AI provider refused the request (HTTP 403).".into(),
                404 => "AI provider rejected the model or endpoint (HTTP 404).".into(),
                408 => "AI provider request timed out.".into(),
                429 => "AI provider rate limit reached.".into(),
                400 | 409 | 422 => format!("AI provider rejected the request (HTTP {status})."),
                300..=399 => "AI provider redirect was blocked.".into(),
                500..=599 => format!("AI provider temporarily unavailable (HTTP {status})."),
                _ => format!("AI provider returned HTTP {status}."),
            }
        }
        aisdk::Error::ApiError {
            status_code: None,
            details,
            ..
        } => {
            let lower = details.to_ascii_lowercase();
            if lower.contains("timed out") || lower.contains("timeout") {
                "AI provider request timed out.".into()
            } else if lower.contains("invalid json")
                || lower.contains("failed to parse")
                || lower.contains("invalid header")
            {
                "AI provider returned an invalid streaming response.".into()
            } else {
                "AI stream interrupted before completion.".into()
            }
        }
        _ => "AI provider returned an invalid streaming response.".into(),
    }
}

pub(crate) async fn stream_failed_message(response: &StreamTextResponse) -> String {
    match response.stop_reason().await {
        Some(StopReason::Error(error)) => safe_stream_error(&error),
        _ => STREAM_FAILED.to_string(),
    }
}

fn safe_request_error(error: &aisdk::Error) -> AiError {
    match error {
        aisdk::Error::ApiError {
            status_code: Some(status),
            details,
            retry_after_seconds,
        } => AiError::ProviderHttp {
            status: status.as_u16(),
            body: details.clone(),
            retry_after_seconds: *retry_after_seconds,
        },
        aisdk::Error::ApiError {
            status_code: None,
            details,
            ..
        } if details.to_ascii_lowercase().contains("timed out") || details.to_ascii_lowercase().contains("timeout") => {
            AiError::Request("timed out".into())
        }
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

    pub fn supports_reasoning_replay(&self) -> bool {
        self.provider.protocol() == AiProtocol::Compatible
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
        self.stream_chat_tracked(system, messages, tools).await.0
    }

    /// Same as [`Self::stream_chat`], plus the last provider-level stream
    /// error. The core stream loop stringifies errors into `Failed` chunks;
    /// probes use this handle to keep the HTTP status and provider body.
    async fn stream_chat_tracked(
        &self,
        system: String,
        messages: Messages,
        tools: Vec<Tool>,
    ) -> (Result<StreamTextResponse, AiError>, ErrorHandle) {
        let captured = ErrorHandle::default();
        let result = match self.provider.protocol() {
            AiProtocol::Compatible => match self.compatible() {
                Ok(model) => stream_with_captured(model, system, messages, tools, captured.clone()).await,
                Err(error) => Err(error),
            },
            AiProtocol::Messages => match self.anthropic() {
                Ok(model) => {
                    stream_with_captured(CompleteToolCalls(model), system, messages, tools, captured.clone()).await
                }
                Err(error) => Err(error),
            },
            AiProtocol::Gemini => match self.google() {
                Ok(model) => stream_with_captured(model, system, messages, tools, captured.clone()).await,
                Err(error) => Err(error),
            },
        };
        (result, captured)
    }

    pub(crate) async fn generate<T>(&self, system: &str, prompt: String) -> Result<T, AiError>
    where
        T: JsonSchema + DeserializeOwned,
    {
        self.generate_with_retries(system, prompt, 2).await
    }

    pub async fn generate_once<T>(&self, system: &str, prompt: String) -> Result<T, AiError>
    where
        T: JsonSchema + DeserializeOwned,
    {
        self.generate_with_retries(system, prompt, 0).await
    }

    async fn generate_with_retries<T>(&self, system: &str, prompt: String, retries: u32) -> Result<T, AiError>
    where
        T: JsonSchema + DeserializeOwned,
    {
        match self.provider.protocol() {
            AiProtocol::Compatible => {
                let model = self.compatible()?;
                generate_with(
                    model,
                    system,
                    prompt,
                    is_legacy_provider(self.provider),
                    retries,
                    AI_TIMEOUT,
                )
                .await
            }
            AiProtocol::Messages => {
                let model = self.anthropic()?;
                generate_with(model, system, prompt, false, retries, AI_TIMEOUT).await
            }
            AiProtocol::Gemini => {
                let model = self.google()?;
                generate_with(model, system, prompt, false, retries, AI_TIMEOUT).await
            }
        }
    }

    /// Safe, capability-specific connection test using synthetic payloads
    /// only: a `{ "ok": true }` generation, then one isolated `echo_probe`
    /// streamed tool call. Each capability is bounded to 15 seconds with no
    /// retries; the tools probe is skipped after failures that would repeat
    /// the same error. The report carries only sanitized details, never raw
    /// responses, keys, or prompts.
    pub async fn probe(&self) -> ProbeReport {
        let (structured, structured_reason, structured_detail, skip_tools) = match self.probe_structured().await {
            Ok(()) => (ProbeStatus::Ok, None, None, false),
            Err(failure) => (failure.status, Some(failure.reason), failure.detail, failure.skip_tools),
        };

        if skip_tools {
            return ProbeReport {
                structured,
                tools: ProbeStatus::Skipped,
                structured_reason,
                tools_reason: structured_reason,
                structured_detail,
                tools_detail: None,
            };
        }

        let (tools, tools_reason, tools_detail) = match self.probe_tools().await {
            Ok(()) => (ProbeStatus::Ok, None, None),
            Err(failure) => (failure.status, Some(failure.reason), failure.detail),
        };

        ProbeReport {
            structured,
            tools,
            structured_reason,
            tools_reason,
            structured_detail,
            tools_detail,
        }
    }

    async fn probe_structured(&self) -> Result<(), ProbeFailure> {
        let result: Result<ProbeOk, AiError> = match self.provider.protocol() {
            AiProtocol::Compatible => {
                let model = self
                    .compatible()
                    .map_err(|error| probe_failure(&error, &self.api_key))?;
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
                let model = self.anthropic().map_err(|error| probe_failure(&error, &self.api_key))?;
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
                let model = self.google().map_err(|error| probe_failure(&error, &self.api_key))?;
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
            Ok(_) => Err(ProbeFailure {
                status: ProbeStatus::Failed,
                reason: ProbeReason::InvalidResponse,
                detail: ProbeFailure::message(
                    "The model returned an unexpected response instead of the required JSON.",
                ),
                skip_tools: false,
            }),
            Err(error) => Err(probe_failure(&error, &self.api_key)),
        }
    }

    async fn probe_tools(&self) -> Result<(), ProbeFailure> {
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
            let (response, captured) = self
                .stream_chat_tracked(
                    "You are a connectivity probe. Call the echo_probe tool exactly once with value \"probe\".".into(),
                    vec![Message::User(UserMessage::new("probe"))],
                    vec![tool],
                )
                .await;
            let mut response = response.map_err(|error| probe_failure(&error, &self.api_key))?;

            let mut watch = StreamWatch::default();
            while let Some(chunk) = response.stream.next().await {
                match chunk {
                    LanguageModelStreamChunkType::Failed(_) | LanguageModelStreamChunkType::Incomplete(_) => {
                        let captured_error = captured.lock().expect("probe error capture poisoned").clone();
                        return Err(match captured_error {
                            Some(error) => probe_failure_from_sdk(&error, &self.api_key),
                            None => ProbeFailure::invalid_response("The provider stream failed or was incomplete."),
                        });
                    }
                    _ => {
                        if watch.observe(&chunk).is_err() {
                            return Err(ProbeFailure::invalid_response(
                                "The provider stream ended unexpectedly.",
                            ));
                        }
                    }
                }
            }
            watch
                .finish()
                .map_err(|_| ProbeFailure::invalid_response("The provider stream ended before a terminal event."))?;
            Ok(())
        };

        match tokio::time::timeout(PROBE_TIMEOUT, consume).await {
            Err(_) => Err(ProbeFailure {
                status: ProbeStatus::Unavailable,
                reason: ProbeReason::Timeout,
                detail: None,
                skip_tools: true,
            }),
            Ok(Err(failure)) => Err(failure),
            Ok(Ok(())) => match calls.load(Ordering::SeqCst) {
                1 => Ok(()),
                0 => Err(ProbeFailure {
                    status: ProbeStatus::Failed,
                    reason: ProbeReason::Unsupported,
                    detail: ProbeFailure::message("The model responded, but did not call the test tool."),
                    skip_tools: false,
                }),
                _ => Err(ProbeFailure {
                    status: ProbeStatus::Failed,
                    reason: ProbeReason::InvalidResponse,
                    detail: ProbeFailure::message(
                        "The test tool ran more than once; the provider replayed the tool call.",
                    ),
                    skip_tools: false,
                }),
            },
        }
    }
}

/// Captures the last provider-level error from a streamed call so the probe
/// can classify it without parsing `LanguageModelStreamChunkType::Failed`.
type ErrorHandle = Arc<Mutex<Option<aisdk::Error>>>;

#[derive(Clone, Debug)]
struct ErrorCapture<M> {
    inner: M,
    captured: ErrorHandle,
}

impl<M: LanguageModel + aisdk::core::capabilities::TextInputSupport> aisdk::core::capabilities::TextInputSupport
    for ErrorCapture<M>
{
}
impl<M: LanguageModel + aisdk::core::capabilities::ToolCallSupport> aisdk::core::capabilities::ToolCallSupport
    for ErrorCapture<M>
{
}

#[async_trait::async_trait]
impl<M: LanguageModel> LanguageModel for ErrorCapture<M> {
    fn name(&self) -> String {
        self.inner.name()
    }

    async fn generate_text(&mut self, options: LanguageModelOptions) -> Result<LanguageModelResponse, aisdk::Error> {
        self.inner.generate_text(options).await
    }

    async fn stream_text(&mut self, options: LanguageModelOptions) -> Result<ProviderStream, aisdk::Error> {
        let stream = match self.inner.stream_text(options).await {
            Ok(stream) => stream,
            Err(error) => {
                *self.captured.lock().expect("probe error capture poisoned") = Some(error.clone());
                return Err(error);
            }
        };
        let captured = self.captured.clone();
        Ok(Box::pin(stream.map(move |item| {
            if let Err(error) = &item {
                *captured.lock().expect("probe error capture poisoned") = Some(error.clone());
            }
            item
        })))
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
async fn stream_with_captured<M>(
    model: M,
    system: String,
    messages: Messages,
    tools: Vec<Tool>,
    captured: ErrorHandle,
) -> Result<StreamTextResponse, AiError>
where
    M: LanguageModel + aisdk::core::capabilities::TextInputSupport + aisdk::core::capabilities::ToolCallSupport,
{
    let mut builder = LanguageModelRequest::builder()
        .model(ErrorCapture { inner: model, captured })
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
