use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sketch_domain::{DomainError, TokenUsage};
use sketch_ports::{
    LlmClient, LlmMessage, LlmMessageRole, LlmRequest, LlmResponse, ModelKind, ToolCall,
    ToolChatRequest, ToolChatResponse, ToolDefinition,
};
use tokio_util::sync::CancellationToken;
use tracing::debug;

use crate::config::LlmConfig;

/// OpenAI-compatible HTTP client supporting multimodal vision, structured JSON output,
/// and native function calling (`tools` / `tool_calls`).
#[derive(Debug, Clone)]
pub struct OpenAiClient {
    http: reqwest::Client,
    config: LlmConfig,
}

impl OpenAiClient {
    /// Builds a new client using the provided `LlmConfig`.
    pub fn new(config: LlmConfig) -> Result<Self, DomainError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(config.request_timeout_secs))
            .build()
            .map_err(|err| DomainError::LlmError {
                message: format!("failed to build HTTP client: {err}"),
                retryable: false,
            })?;
        Ok(Self { http, config })
    }

    fn select_model(&self, kind: ModelKind) -> &str {
        match kind {
            ModelKind::Vision => &self.config.vlm_model,
            ModelKind::Text => &self.config.llm_model,
        }
    }

    fn encode_messages(messages: &[LlmMessage]) -> Vec<ChatMessage> {
        messages
            .iter()
            .map(|msg| {
                let role = match msg.role {
                    LlmMessageRole::System => "system",
                    LlmMessageRole::User => "user",
                    LlmMessageRole::Assistant => "assistant",
                    LlmMessageRole::Tool => "tool",
                }
                .to_owned();

                let tool_calls = if msg.tool_calls.is_empty() {
                    None
                } else {
                    Some(
                        msg.tool_calls
                            .iter()
                            .map(|call| OutgoingToolCall {
                                id: call.id.clone(),
                                kind: "function".to_owned(),
                                function: OutgoingFunctionCall {
                                    name: call.name.clone(),
                                    arguments: serde_json::to_string(&call.arguments)
                                        .unwrap_or_else(|_| "{}".to_owned()),
                                },
                            })
                            .collect(),
                    )
                };

                let content = if msg.image.is_some() {
                    msg.image.as_ref().map(|image| {
                        let data_url =
                            format!("data:{};base64,{}", image.media_type, image.base64_data);
                        json!([
                            { "type": "text", "text": msg.text },
                            { "type": "image_url", "image_url": { "url": data_url } }
                        ])
                    })
                } else if tool_calls.is_some() && msg.text.is_empty() {
                    None
                } else {
                    Some(Value::String(msg.text.clone()))
                };

                ChatMessage {
                    role,
                    content,
                    tool_calls,
                    tool_call_id: msg.tool_call_id.clone(),
                }
            })
            .collect()
    }

    fn encode_tools(tools: &[ToolDefinition]) -> Vec<Value> {
        tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.parameters_schema,
                    }
                })
            })
            .collect()
    }

    fn build_payload(&self, request: &LlmRequest) -> ChatCompletionRequest {
        let model = self.select_model(request.model_kind).to_owned();
        let messages = Self::encode_messages(&request.messages);

        let response_format = match (&request.json_schema_name, &request.json_schema) {
            (Some(name), Some(schema)) => Some(json!({
                "type": "json_schema",
                "json_schema": {
                    "name": name,
                    "schema": schema,
                    "strict": false
                }
            })),
            _ => None,
        };

        ChatCompletionRequest {
            model,
            messages,
            temperature: request.temperature,
            max_tokens: request.max_tokens,
            response_format,
            tools: None,
            tool_choice: None,
        }
    }

    fn build_tool_payload(&self, request: &ToolChatRequest) -> ChatCompletionRequest {
        let model = request
            .model_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.select_model(request.model_kind))
            .to_owned();
        let messages = Self::encode_messages(&request.messages);
        let tools = if request.tools.is_empty() {
            None
        } else {
            Some(Self::encode_tools(&request.tools))
        };
        let tool_choice = tools.as_ref().map(|_| Value::String("auto".to_owned()));

        ChatCompletionRequest {
            model,
            messages,
            temperature: request.temperature,
            max_tokens: request.max_tokens,
            response_format: None,
            tools,
            tool_choice,
        }
    }

    async fn send_chat_request(
        &self,
        payload: &ChatCompletionRequest,
        cancel: &CancellationToken,
    ) -> Result<(ChatChoiceMessage, TokenUsage, String), DomainError> {
        if cancel.is_cancelled() {
            return Err(DomainError::Cancelled);
        }

        let endpoint = format!("{}/chat/completions", self.config.base_url);
        let requested_model = payload.model.clone();

        debug!(model = %requested_model, endpoint = %endpoint, "sending OpenAI-compatible request");

        let send_fut = self
            .http
            .post(&endpoint)
            .bearer_auth(&self.config.api_key)
            .json(payload)
            .send();

        let response = tokio::select! {
            () = cancel.cancelled() => return Err(DomainError::Cancelled),
            res = send_fut => res.map_err(|err| DomainError::LlmError {
                message: format!("HTTP request failed: {err}"),
                retryable: err.is_timeout() || err.is_connect() || err.is_request(),
            })?,
        };

        let status = response.status();
        let body = tokio::select! {
            () = cancel.cancelled() => return Err(DomainError::Cancelled),
            res = response.text() => res.map_err(|err| DomainError::LlmError {
                message: format!("failed to read response body: {err}"),
                retryable: true,
            })?,
        };

        if !status.is_success() {
            let code = status.as_u16();
            let retryable = code == 429 || (500..=599).contains(&code);
            let preview: String = body.chars().take(512).collect();
            return Err(DomainError::LlmError {
                message: format!("LLM API returned HTTP {code}: {preview}"),
                retryable,
            });
        }

        let parsed: ChatCompletionResponse =
            serde_json::from_str(&body).map_err(|err| DomainError::LlmError {
                message: format!("failed to parse chat completion JSON: {err}"),
                retryable: false,
            })?;

        let message = parsed
            .choices
            .into_iter()
            .next()
            .map(|c| c.message)
            .ok_or_else(|| DomainError::LlmError {
                message: "LLM response contained no choices".to_owned(),
                retryable: false,
            })?;

        let usage = match parsed.usage {
            Some(u) => TokenUsage {
                prompt_tokens: u.prompt_tokens,
                completion_tokens: u.completion_tokens,
                total_tokens: if u.total_tokens > 0 {
                    u.total_tokens
                } else {
                    u.prompt_tokens.saturating_add(u.completion_tokens)
                },
            },
            None => TokenUsage::default(),
        };

        let model = if parsed.model.is_empty() {
            requested_model
        } else {
            parsed.model
        };

        Ok((message, usage, model))
    }
}

fn parse_tool_calls(raw_calls: Option<Vec<IncomingToolCall>>) -> Result<Vec<ToolCall>, DomainError> {
    let Some(calls) = raw_calls else {
        return Ok(Vec::new());
    };

    let mut parsed = Vec::with_capacity(calls.len());
    for (idx, call) in calls.into_iter().enumerate() {
        let id = if call.id.trim().is_empty() {
            format!("call_{idx}")
        } else {
            call.id
        };

        let arguments = match call.function.arguments {
            Value::String(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    Value::Object(serde_json::Map::new())
                } else {
                    serde_json::from_str::<Value>(trimmed).map_err(|err| DomainError::LlmError {
                        message: format!(
                            "invalid JSON arguments for tool call '{}' ({id}): {err}",
                            call.function.name
                        ),
                        retryable: true,
                    })?
                }
            }
            Value::Null => Value::Object(serde_json::Map::new()),
            other => other,
        };

        parsed.push(ToolCall {
            id,
            name: call.function.name,
            arguments,
        });
    }

    Ok(parsed)
}

#[derive(Debug, Serialize)]
struct ChatCompletionRequest {
    model: String,
    messages: Vec<ChatMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<Value>,
}

#[derive(Debug, Serialize)]
struct ChatMessage {
    role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Vec<OutgoingToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>,
}

#[derive(Debug, Serialize)]
struct OutgoingToolCall {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    function: OutgoingFunctionCall,
}

#[derive(Debug, Serialize)]
struct OutgoingFunctionCall {
    name: String,
    arguments: String,
}

#[derive(Debug, Deserialize)]
struct ChatCompletionResponse {
    #[serde(default)]
    model: String,
    #[serde(default)]
    choices: Vec<ChatChoice>,
    #[serde(default)]
    usage: Option<ChatUsage>,
}

#[derive(Debug, Deserialize)]
struct ChatChoice {
    message: ChatChoiceMessage,
}

#[derive(Debug, Deserialize)]
struct ChatChoiceMessage {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<IncomingToolCall>>,
}

#[derive(Debug, Deserialize)]
struct IncomingToolCall {
    #[serde(default)]
    id: String,
    function: IncomingFunctionCall,
}

#[derive(Debug, Deserialize)]
struct IncomingFunctionCall {
    name: String,
    #[serde(default)]
    arguments: Value,
}

#[derive(Debug, Deserialize)]
struct ChatUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
    #[serde(default)]
    total_tokens: u64,
}

#[async_trait]
impl LlmClient for OpenAiClient {
    async fn complete(
        &self,
        request: LlmRequest,
        cancel: CancellationToken,
    ) -> Result<LlmResponse, DomainError> {
        let payload = self.build_payload(&request);
        let (message, usage, model) = self.send_chat_request(&payload, &cancel).await?;

        let content = message.content.ok_or_else(|| DomainError::LlmError {
            message: "LLM response contained no message content".to_owned(),
            retryable: false,
        })?;

        Ok(LlmResponse {
            content,
            usage,
            model,
        })
    }

    async fn chat_with_tools(
        &self,
        request: ToolChatRequest,
        cancel: CancellationToken,
    ) -> Result<ToolChatResponse, DomainError> {
        let payload = self.build_tool_payload(&request);
        let (message, usage, model) = self.send_chat_request(&payload, &cancel).await?;
        let tool_calls = parse_tool_calls(message.tool_calls)?;

        Ok(ToolChatResponse {
            content: message.content,
            tool_calls,
            usage,
            model,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_client() -> Result<OpenAiClient, DomainError> {
        OpenAiClient::new(LlmConfig {
            base_url: "http://127.0.0.1:0/v1".to_owned(),
            api_key: "test-key".to_owned(),
            vlm_model: "vlm".to_owned(),
            llm_model: "llm".to_owned(),
            request_timeout_secs: 10,
            max_retries: 0,
            max_schema_repairs: 0,
        })
    }

    #[test]
    fn serializes_tools_tool_calls_and_tool_result_messages() -> Result<(), Box<dyn std::error::Error>>
    {
        let client = test_client()?;
        let req = ToolChatRequest::new(
            vec![
                LlmMessage::system("sys"),
                LlmMessage::user("create index.html"),
                LlmMessage::assistant_tool_calls(
                    None,
                    vec![ToolCall {
                        id: "call_1".to_owned(),
                        name: "write_file".to_owned(),
                        arguments: json!({ "path": "index.html", "content": "<h1>hi</h1>" }),
                    }],
                ),
                LlmMessage::tool_result("call_1", r#"{"success":true,"output":"ok"}"#),
            ],
            vec![ToolDefinition {
                name: "write_file".to_owned(),
                description: "Write a file".to_owned(),
                parameters_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "content": { "type": "string" }
                    },
                    "required": ["path", "content"]
                }),
            }],
        );

        let payload = serde_json::to_value(client.build_tool_payload(&req))?;
        assert_eq!(payload["tool_choice"], "auto");
        assert_eq!(payload["tools"][0]["type"], "function");
        assert_eq!(payload["tools"][0]["function"]["name"], "write_file");
        assert_eq!(
            payload["tools"][0]["function"]["parameters"]["required"],
            json!(["path", "content"])
        );
        assert_eq!(payload["messages"][2]["role"], "assistant");
        assert!(payload["messages"][2].get("content").is_none());
        assert_eq!(payload["messages"][2]["tool_calls"][0]["id"], "call_1");
        assert_eq!(
            payload["messages"][2]["tool_calls"][0]["type"],
            "function"
        );
        assert_eq!(payload["messages"][3]["role"], "tool");
        assert_eq!(payload["messages"][3]["tool_call_id"], "call_1");
        Ok(())
    }

    #[test]
    fn parses_tool_calls_with_string_or_object_arguments_and_final_text(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let with_calls: ChatCompletionResponse = serde_json::from_value(json!({
            "choices": [{
                "message": {
                    "content": null,
                    "tool_calls": [
                        {
                            "id": "call_abc",
                            "type": "function",
                            "function": {
                                "name": "write_file",
                                "arguments": "{\"path\":\"a.txt\",\"content\":\"hello\"}"
                            }
                        },
                        {
                            "id": "",
                            "type": "function",
                            "function": {
                                "name": "run_command",
                                "arguments": { "command": "cargo", "args": ["check"] }
                            }
                        }
                    ]
                }
            }]
        }))?;
        let first_msg = with_calls
            .choices
            .into_iter()
            .next()
            .ok_or("missing choice")?
            .message;
        let calls = parse_tool_calls(first_msg.tool_calls)?;
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].id, "call_abc");
        assert_eq!(
            calls[0].arguments,
            json!({ "path": "a.txt", "content": "hello" })
        );
        assert_eq!(calls[1].id, "call_1");
        assert_eq!(
            calls[1].arguments,
            json!({ "command": "cargo", "args": ["check"] })
        );

        let final_text: ChatCompletionResponse = serde_json::from_value(json!({
            "choices": [{
                "message": {
                    "content": "All done."
                }
            }]
        }))?;
        let second_msg = final_text
            .choices
            .into_iter()
            .next()
            .ok_or("missing choice")?
            .message;
        assert!(parse_tool_calls(second_msg.tool_calls)?.is_empty());
        assert_eq!(second_msg.content.as_deref(), Some("All done."));
        Ok(())
    }
}
