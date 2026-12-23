use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rand::Rng;
use serde_json::Value;
use sketch_domain::{DomainError, TokenUsage};
use sketch_ports::{
    strip_json_fences, LlmClient, LlmMessage, LlmRequest, LlmResponse, ToolChatRequest,
    ToolChatResponse,
};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

/// Retry, jitter, timeout, and schema-repair configuration.
#[derive(Debug, Clone)]
pub struct RetryPolicy {
    pub max_retries: u32,
    pub base_delay: Duration,
    pub max_delay: Duration,
    pub jitter_fraction: f64,
    pub request_timeout: Duration,
    pub max_schema_repairs: usize,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            base_delay: Duration::from_millis(250),
            max_delay: Duration::from_secs(10),
            jitter_fraction: 0.25,
            request_timeout: Duration::from_secs(60),
            max_schema_repairs: 2,
        }
    }
}

/// Computes exponential backoff duration with bounded random jitter.
#[must_use]
pub fn compute_backoff(attempt: u32, policy: &RetryPolicy) -> Duration {
    let shift = attempt.min(16);
    let factor = 1u64.checked_shl(shift).unwrap_or(u64::MAX);
    let base_ms = policy.base_delay.as_millis().min(u64::MAX as u128) as u64;
    let max_ms = policy.max_delay.as_millis().min(u64::MAX as u128) as u64;
    let exp_ms = base_ms.saturating_mul(factor).min(max_ms);

    let jitter_ratio = policy.jitter_fraction.clamp(0.0, 1.0);
    if jitter_ratio == 0.0 || exp_ms == 0 {
        return Duration::from_millis(exp_ms);
    }

    let spread = (exp_ms as f64) * jitter_ratio;
    let low = ((exp_ms as f64) - spread).max(0.0);
    let high = (exp_ms as f64) + spread;
    let jittered = if high > low {
        rand::thread_rng().gen_range(low..=high)
    } else {
        exp_ms as f64
    };
    Duration::from_millis(jittered.round().clamp(0.0, max_ms as f64) as u64)
}

/// Decorator adding timeouts, exponential backoff with jitter, and schema-repair retries.
#[derive(Clone)]
pub struct ResilientLlmClient {
    inner: Arc<dyn LlmClient>,
    policy: RetryPolicy,
}

impl ResilientLlmClient {
    /// Wraps any `LlmClient` adapter with resilience policies.
    #[must_use]
    pub fn new(inner: Arc<dyn LlmClient>, policy: RetryPolicy) -> Self {
        Self { inner, policy }
    }

    async fn call_with_backoff(
        &self,
        request: &LlmRequest,
        cancel: &CancellationToken,
    ) -> Result<LlmResponse, DomainError> {
        let mut attempt = 0u32;

        loop {
            if cancel.is_cancelled() {
                return Err(DomainError::Cancelled);
            }

            let timeout_fut = tokio::time::timeout(
                self.policy.request_timeout,
                self.inner.complete(request.clone(), cancel.clone()),
            );

            let result = tokio::select! {
                () = cancel.cancelled() => return Err(DomainError::Cancelled),
                outcome = timeout_fut => match outcome {
                    Ok(inner_res) => inner_res,
                    Err(_elapsed) => Err(DomainError::LlmError {
                        message: format!(
                            "LLM request timed out after {}ms",
                            self.policy.request_timeout.as_millis()
                        ),
                        retryable: true,
                    }),
                },
            };

            match result {
                Ok(resp) => return Ok(resp),
                Err(DomainError::Cancelled) => return Err(DomainError::Cancelled),
                Err(err @ DomainError::LlmError { retryable: true, .. })
                    if attempt < self.policy.max_retries =>
                {
                    let delay = compute_backoff(attempt, &self.policy);
                    warn!(
                        attempt,
                        max_retries = self.policy.max_retries,
                        delay_ms = delay.as_millis(),
                        error = %err,
                        "transient LLM failure; retrying with backoff"
                    );
                    tokio::select! {
                        () = cancel.cancelled() => return Err(DomainError::Cancelled),
                        () = tokio::time::sleep(delay) => {}
                    }
                    attempt += 1;
                }
                Err(err) => return Err(err),
            }
        }
    }

    async fn call_tools_with_backoff(
        &self,
        request: &ToolChatRequest,
        cancel: &CancellationToken,
    ) -> Result<ToolChatResponse, DomainError> {
        let mut attempt = 0u32;

        loop {
            if cancel.is_cancelled() {
                return Err(DomainError::Cancelled);
            }

            let timeout_fut = tokio::time::timeout(
                self.policy.request_timeout,
                self.inner.chat_with_tools(request.clone(), cancel.clone()),
            );

            let result = tokio::select! {
                () = cancel.cancelled() => return Err(DomainError::Cancelled),
                outcome = timeout_fut => match outcome {
                    Ok(inner_res) => inner_res,
                    Err(_elapsed) => Err(DomainError::LlmError {
                        message: format!(
                            "LLM tool-chat request timed out after {}ms",
                            self.policy.request_timeout.as_millis()
                        ),
                        retryable: true,
                    }),
                },
            };

            match result {
                Ok(resp) => return Ok(resp),
                Err(DomainError::Cancelled) => return Err(DomainError::Cancelled),
                Err(err @ DomainError::LlmError { retryable: true, .. })
                    if attempt < self.policy.max_retries =>
                {
                    let delay = compute_backoff(attempt, &self.policy);
                    warn!(
                        attempt,
                        max_retries = self.policy.max_retries,
                        delay_ms = delay.as_millis(),
                        error = %err,
                        "transient LLM tool-chat failure; retrying with backoff"
                    );
                    tokio::select! {
                        () = cancel.cancelled() => return Err(DomainError::Cancelled),
                        () = tokio::time::sleep(delay) => {}
                    }
                    attempt += 1;
                }
                Err(err) => return Err(err),
            }
        }
    }
}

fn validate_json_against_schema(content: &str, schema: &Value) -> Result<(), String> {
    let cleaned = strip_json_fences(content);
    let value: Value =
        serde_json::from_str(cleaned).map_err(|err| format!("invalid JSON syntax: {err}"))?;

    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        let Some(obj) = value.as_object() else {
            return Err("expected top-level JSON object".to_owned());
        };
        for field in required {
            if let Some(field_name) = field.as_str() {
                if !obj.contains_key(field_name) {
                    return Err(format!("missing required property '{field_name}'"));
                }
            }
        }
    }

    Ok(())
}

#[async_trait]
impl LlmClient for ResilientLlmClient {
    async fn complete(
        &self,
        mut request: LlmRequest,
        cancel: CancellationToken,
    ) -> Result<LlmResponse, DomainError> {
        let Some(schema) = request.json_schema.clone() else {
            return self.call_with_backoff(&request, &cancel).await;
        };

        let mut total_usage = TokenUsage::default();
        let mut repair_attempt = 0usize;

        loop {
            let response = self.call_with_backoff(&request, &cancel).await?;
            total_usage.add(&response.usage);

            match validate_json_against_schema(&response.content, &schema) {
                Ok(()) => {
                    return Ok(LlmResponse {
                        content: response.content,
                        usage: total_usage,
                        model: response.model,
                    });
                }
                Err(reason) => {
                    if repair_attempt >= self.policy.max_schema_repairs {
                        return Err(DomainError::LlmError {
                            message: format!(
                                "JSON schema validation failed after {repair_attempt} repair attempt(s): {reason}"
                            ),
                            retryable: false,
                        });
                    }

                    debug!(
                        repair_attempt,
                        reason = %reason,
                        "requesting LLM JSON schema repair"
                    );

                    let schema_text =
                        serde_json::to_string(&schema).unwrap_or_else(|_| "{}".to_owned());
                    request
                        .messages
                        .push(LlmMessage::assistant(response.content));
                    request.messages.push(LlmMessage::user(format!(
                        "Previous response failed JSON schema validation ({reason}). \
                         Respond ONLY with valid JSON conforming to:\n{schema_text}"
                    )));
                    repair_attempt += 1;
                }
            }
        }
    }

    async fn chat_with_tools(
        &self,
        request: ToolChatRequest,
        cancel: CancellationToken,
    ) -> Result<ToolChatResponse, DomainError> {
        self.call_tools_with_backoff(&request, &cancel).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use sketch_ports::ModelKind;

    fn decrement_if_nonzero(counter: &AtomicUsize) -> bool {
        let mut current = counter.load(Ordering::SeqCst);
        loop {
            let Some(next) = current.checked_sub(1) else {
                return false;
            };
            match counter.compare_exchange_weak(current, next, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return true,
                Err(observed) => current = observed,
            }
        }
    }

    struct FlakyClient {
        failures_remaining: AtomicUsize,
        malformed_remaining: AtomicUsize,
    }

    #[async_trait]
    impl LlmClient for FlakyClient {
        async fn complete(
            &self,
            _request: LlmRequest,
            _cancel: CancellationToken,
        ) -> Result<LlmResponse, DomainError> {
            if decrement_if_nonzero(&self.failures_remaining) {
                return Err(DomainError::LlmError {
                    message: "HTTP 429 rate limited".to_owned(),
                    retryable: true,
                });
            }

            if decrement_if_nonzero(&self.malformed_remaining) {
                return Ok(LlmResponse {
                    content: "not valid json {{{".to_owned(),
                    usage: TokenUsage::new(10, 5),
                    model: "mock".to_owned(),
                });
            }

            Ok(LlmResponse {
                content: r#"{"summary":"recovered"}"#.to_owned(),
                usage: TokenUsage::new(12, 8),
                model: "mock".to_owned(),
            })
        }

        async fn chat_with_tools(
            &self,
            _request: ToolChatRequest,
            _cancel: CancellationToken,
        ) -> Result<ToolChatResponse, DomainError> {
            if decrement_if_nonzero(&self.failures_remaining) {
                return Err(DomainError::LlmError {
                    message: "HTTP 503 unavailable".to_owned(),
                    retryable: true,
                });
            }

            Ok(ToolChatResponse {
                content: Some("tool chat recovered".to_owned()),
                tool_calls: Vec::new(),
                usage: TokenUsage::new(8, 4),
                model: "mock".to_owned(),
            })
        }
    }

    #[tokio::test]
    async fn retries_transient_errors_and_repairs_malformed_json() -> Result<(), DomainError> {
        let inner = Arc::new(FlakyClient {
            failures_remaining: AtomicUsize::new(2),
            malformed_remaining: AtomicUsize::new(1),
        });
        let policy = RetryPolicy {
            max_retries: 3,
            base_delay: Duration::from_millis(5),
            max_delay: Duration::from_millis(20),
            jitter_fraction: 0.2,
            request_timeout: Duration::from_secs(2),
            max_schema_repairs: 2,
        };
        let client = ResilientLlmClient::new(inner, policy);

        let mut req = LlmRequest::new(ModelKind::Text, vec![LlmMessage::user("test")]);
        req.json_schema_name = Some("TestObj".to_owned());
        req.json_schema = Some(serde_json::json!({
            "type": "object",
            "required": ["summary"]
        }));

        let resp = client.complete(req, CancellationToken::new()).await?;
        assert_eq!(resp.content, r#"{"summary":"recovered"}"#);
        // Tokens accumulated across malformed response (15) + repaired response (20)
        assert_eq!(resp.usage.total_tokens, 35);
        Ok(())
    }

    #[tokio::test]
    async fn chat_with_tools_retries_transient_errors() -> Result<(), DomainError> {
        let inner = Arc::new(FlakyClient {
            failures_remaining: AtomicUsize::new(1),
            malformed_remaining: AtomicUsize::new(0),
        });
        let policy = RetryPolicy {
            max_retries: 2,
            base_delay: Duration::from_millis(5),
            max_delay: Duration::from_millis(20),
            jitter_fraction: 0.1,
            request_timeout: Duration::from_secs(2),
            max_schema_repairs: 0,
        };
        let client = ResilientLlmClient::new(inner, policy);

        let req = ToolChatRequest::new(vec![LlmMessage::user("test")], vec![]);
        let resp = client.chat_with_tools(req, CancellationToken::new()).await?;
        assert_eq!(resp.content.as_deref(), Some("tool chat recovered"));
        assert!(resp.tool_calls.is_empty());
        assert_eq!(resp.usage.total_tokens, 12);
        Ok(())
    }

    #[test]
    fn compute_backoff_respects_max_delay() {
        let policy = RetryPolicy {
            base_delay: Duration::from_millis(100),
            max_delay: Duration::from_millis(250),
            jitter_fraction: 0.0,
            ..RetryPolicy::default()
        };
        assert_eq!(compute_backoff(0, &policy), Duration::from_millis(100));
        assert_eq!(compute_backoff(1, &policy), Duration::from_millis(200));
        assert_eq!(compute_backoff(5, &policy), Duration::from_millis(250));
    }
}
