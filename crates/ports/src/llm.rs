use async_trait::async_trait;
use schemars::{schema_for, JsonSchema};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sketch_domain::{DomainError, TokenUsage};
use tokio_util::sync::CancellationToken;

use crate::tool::ToolDefinition;

/// Selects between the multimodal vision model and the text reasoning model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModelKind {
    Vision,
    Text,
}

/// Role of a message inside an LLM conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LlmMessageRole {
    System,
    User,
    Assistant,
    Tool,
}

/// Base64-encoded image attachment for VLM prompts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmImage {
    pub media_type: String,
    pub base64_data: String,
}

/// Normalized OpenAI-compatible function tool call emitted by an LLM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

/// Single conversation message passed to `LlmClient`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmMessage {
    pub role: LlmMessageRole,
    pub text: String,
    pub image: Option<LlmImage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl LlmMessage {
    /// Constructs a text-only system message.
    #[must_use]
    pub fn system(text: impl Into<String>) -> Self {
        Self {
            role: LlmMessageRole::System,
            text: text.into(),
            image: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    /// Constructs a text-only user message.
    #[must_use]
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            role: LlmMessageRole::User,
            text: text.into(),
            image: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    /// Constructs a user message with an attached image.
    #[must_use]
    pub fn user_with_image(text: impl Into<String>, image: LlmImage) -> Self {
        Self {
            role: LlmMessageRole::User,
            text: text.into(),
            image: Some(image),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    /// Constructs a text-only assistant message.
    #[must_use]
    pub fn assistant(text: impl Into<String>) -> Self {
        Self {
            role: LlmMessageRole::Assistant,
            text: text.into(),
            image: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    /// Constructs an assistant message carrying one or more native function `tool_calls`.
    #[must_use]
    pub fn assistant_tool_calls(text: Option<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: LlmMessageRole::Assistant,
            text: text.unwrap_or_default(),
            image: None,
            tool_calls,
            tool_call_id: None,
        }
    }

    /// Constructs a `role: "tool"` result message correlated to a prior `ToolCall::id`.
    #[must_use]
    pub fn tool_result(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: LlmMessageRole::Tool,
            text: content.into(),
            image: None,
            tool_calls: Vec::new(),
            tool_call_id: Some(tool_call_id.into()),
        }
    }
}

/// Provider-agnostic completion request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LlmRequest {
    pub model_kind: ModelKind,
    pub messages: Vec<LlmMessage>,
    pub json_schema_name: Option<String>,
    pub json_schema: Option<Value>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
}

impl LlmRequest {
    /// Creates a new request with default sampling parameters.
    #[must_use]
    pub fn new(model_kind: ModelKind, messages: Vec<LlmMessage>) -> Self {
        Self {
            model_kind,
            messages,
            json_schema_name: None,
            json_schema: None,
            temperature: Some(0.0),
            max_tokens: None,
        }
    }
}

/// Completion output paired with accounted token usage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmResponse {
    pub content: String,
    pub usage: TokenUsage,
    pub model: String,
}

/// Provider-agnostic native function-calling request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolChatRequest {
    pub model_kind: ModelKind,
    #[serde(default)]
    pub model_override: Option<String>,
    pub messages: Vec<LlmMessage>,
    pub tools: Vec<ToolDefinition>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
}

impl ToolChatRequest {
    /// Creates a new native tool-calling request using the text model and default temperature.
    #[must_use]
    pub fn new(messages: Vec<LlmMessage>, tools: Vec<ToolDefinition>) -> Self {
        Self {
            model_kind: ModelKind::Text,
            model_override: None,
            messages,
            tools,
            temperature: Some(0.0),
            max_tokens: None,
        }
    }
}

/// Response from a native function-calling turn (`tool_calls` empty implies final text answer).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolChatResponse {
    pub content: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    pub usage: TokenUsage,
    pub model: String,
}

/// Hexagonal port for Vision and Text LLM providers.
#[async_trait]
pub trait LlmClient: Send + Sync {
    async fn complete(
        &self,
        request: LlmRequest,
        cancel: CancellationToken,
    ) -> Result<LlmResponse, DomainError>;

    async fn chat_with_tools(
        &self,
        request: ToolChatRequest,
        cancel: CancellationToken,
    ) -> Result<ToolChatResponse, DomainError>;
}

/// Strips optional markdown ```json ... ``` fences around LLM JSON output.
#[must_use]
pub fn strip_json_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(without_prefix) = trimmed.strip_prefix("```json") {
        if let Some(inner) = without_prefix.trim_start().strip_suffix("```") {
            return inner.trim();
        }
    }
    if let Some(without_prefix) = trimmed.strip_prefix("```") {
        if let Some(inner) = without_prefix.trim_start().strip_suffix("```") {
            return inner.trim();
        }
    }
    trimmed
}

/// Calls `client` expecting JSON matching `T`'s generated schema, automatically
/// issuing schema-repair retry prompts on malformed JSON up to `max_repairs`.
pub async fn complete_structured<T>(
    client: &dyn LlmClient,
    request: LlmRequest,
    schema_name: &str,
    max_repairs: usize,
    cancel: CancellationToken,
) -> Result<(T, TokenUsage), DomainError>
where
    T: DeserializeOwned + JsonSchema,
{
    let (parsed, usage, _model) =
        complete_structured_with_model::<T>(client, request, schema_name, max_repairs, cancel)
            .await?;
    Ok((parsed, usage))
}

/// Same as `complete_structured`, also returning the model name reported by the LLM response.
pub async fn complete_structured_with_model<T>(
    client: &dyn LlmClient,
    mut request: LlmRequest,
    schema_name: &str,
    max_repairs: usize,
    cancel: CancellationToken,
) -> Result<(T, TokenUsage, String), DomainError>
where
    T: DeserializeOwned + JsonSchema,
{
    let root_schema = schema_for!(T);
    let schema_value = serde_json::to_value(&root_schema).map_err(|err| {
        DomainError::ValidationError {
            message: format!("failed to serialize JSON schema for '{schema_name}': {err}"),
        }
    })?;

    request.json_schema_name = Some(schema_name.to_owned());
    request.json_schema = Some(schema_value.clone());

    let mut total_usage = TokenUsage::default();
    let mut last_model: String;
    let mut attempt = 0usize;

    loop {
        if cancel.is_cancelled() {
            return Err(DomainError::Cancelled);
        }

        let response = client.complete(request.clone(), cancel.clone()).await?;
        total_usage.add(&response.usage);
        last_model = response.model;

        let cleaned = strip_json_fences(&response.content);
        match serde_json::from_str::<T>(cleaned) {
            Ok(parsed) => return Ok((parsed, total_usage, last_model)),
            Err(parse_err) => {
                if attempt >= max_repairs {
                    return Err(DomainError::LlmError {
                        message: format!(
                            "structured output for '{schema_name}' failed validation after {attempt} repair(s): {parse_err}"
                        ),
                        retryable: false,
                    });
                }

                let schema_pretty =
                    serde_json::to_string(&schema_value).unwrap_or_else(|_| "{}".to_owned());
                request
                    .messages
                    .push(LlmMessage::assistant(response.content));
                request.messages.push(LlmMessage::user(format!(
                    "Your previous response did not match the required JSON schema '{schema_name}'. \
                     Parse error: {parse_err}. \
                     Return ONLY valid JSON conforming strictly to this schema:\n{schema_pretty}"
                )));
                attempt += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::strip_json_fences;

    #[test]
    fn strips_markdown_json_fences() {
        assert_eq!(strip_json_fences("```json\n{\"a\":1}\n```"), "{\"a\":1}");
        assert_eq!(strip_json_fences("```\n{\"a\":1}\n```"), "{\"a\":1}");
        assert_eq!(strip_json_fences("  {\"a\":1}  "), "{\"a\":1}");
    }
}
