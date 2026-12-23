use std::env;
use std::time::Duration;

use sketch_domain::DomainError;

use crate::retry::RetryPolicy;

/// Environment-driven configuration for OpenAI-compatible VLM/LLM endpoints.
#[derive(Debug, Clone)]
pub struct LlmConfig {
    pub base_url: String,
    pub api_key: String,
    pub vlm_model: String,
    pub llm_model: String,
    pub request_timeout_secs: u64,
    pub max_retries: u32,
    pub max_schema_repairs: usize,
}

impl LlmConfig {
    /// Loads configuration from process environment variables.
    pub fn from_env() -> Result<Self, DomainError> {
        let base_url = env::var("LLM_BASE_URL")
            .unwrap_or_else(|_| "https://api.openai.com/v1".to_owned())
            .trim_end_matches('/')
            .to_owned();

        let api_key = env::var("LLM_API_KEY").map_err(|_| DomainError::ValidationError {
            message: "missing required environment variable LLM_API_KEY".to_owned(),
        })?;

        if api_key.trim().is_empty() {
            return Err(DomainError::ValidationError {
                message: "environment variable LLM_API_KEY must not be empty".to_owned(),
            });
        }

        let vlm_model = env::var("VLM_MODEL").unwrap_or_else(|_| "gpt-4o".to_owned());
        let llm_model = env::var("LLM_MODEL").unwrap_or_else(|_| "gpt-4o-mini".to_owned());

        let request_timeout_secs = parse_env_or("LLM_TIMEOUT_SECS", 60u64)?;
        let max_retries = parse_env_or("LLM_MAX_RETRIES", 3u32)?;
        let max_schema_repairs = parse_env_or("LLM_MAX_SCHEMA_REPAIRS", 2usize)?;

        Ok(Self {
            base_url,
            api_key,
            vlm_model,
            llm_model,
            request_timeout_secs,
            max_retries,
            max_schema_repairs,
        })
    }

    /// Converts retry and timeout fields into a `RetryPolicy`.
    #[must_use]
    pub fn retry_policy(&self) -> RetryPolicy {
        RetryPolicy {
            max_retries: self.max_retries,
            request_timeout: Duration::from_secs(self.request_timeout_secs),
            max_schema_repairs: self.max_schema_repairs,
            ..RetryPolicy::default()
        }
    }
}

fn parse_env_or<T>(key: &str, default: T) -> Result<T, DomainError>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    match env::var(key) {
        Ok(raw) => raw.parse::<T>().map_err(|err| DomainError::ValidationError {
            message: format!("invalid value '{raw}' for {key}: {err}"),
        }),
        Err(_) => Ok(default),
    }
}
