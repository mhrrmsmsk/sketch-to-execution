use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::RunId;

/// Per-call token usage and estimated USD cost persisted for analytics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageRecord {
    pub id: String,
    pub run_id: RunId,
    pub agent_name: String,
    pub model: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub created_at: DateTime<Utc>,
}

/// Daily rollup for token and cost trend charts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DailyUsagePoint {
    pub date: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub call_count: u64,
}

/// Usage rollup grouped by agent role name.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentUsageBreakdown {
    pub agent_name: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub call_count: u64,
}

/// Usage rollup grouped by LLM/VLM model name.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelUsageBreakdown {
    pub model: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub call_count: u64,
}

/// Per-run cost and token summary for the usage dashboard table.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RunUsageBreakdown {
    pub run_id: RunId,
    pub stage: String,
    #[serde(default)]
    pub instructions: Option<String>,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub created_at: DateTime<Utc>,
}

/// Aggregated usage and cost analytics across all stored runs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageAnalytics {
    pub total_prompt_tokens: u64,
    pub total_completion_tokens: u64,
    pub total_tokens: u64,
    pub total_cost_usd: f64,
    pub total_runs: u64,
    pub total_calls: u64,
    #[serde(default)]
    pub by_day: Vec<DailyUsagePoint>,
    #[serde(default)]
    pub by_agent: Vec<AgentUsageBreakdown>,
    #[serde(default)]
    pub by_model: Vec<ModelUsageBreakdown>,
    #[serde(default)]
    pub by_run: Vec<RunUsageBreakdown>,
}

/// Computes USD cost from token counts and per-1M-token input/output rates.
#[must_use]
pub fn calculate_cost_usd(
    prompt_tokens: u64,
    completion_tokens: u64,
    input_per_1m_usd: f64,
    output_per_1m_usd: f64,
) -> f64 {
    let prompt_cost = (prompt_tokens as f64 / 1_000_000.0) * input_per_1m_usd.max(0.0);
    let completion_cost = (completion_tokens as f64 / 1_000_000.0) * output_per_1m_usd.max(0.0);
    ((prompt_cost + completion_cost) * 1_000_000.0).round() / 1_000_000.0
}

/// Returns `(input_per_1m_usd, output_per_1m_usd)` for known LLM/VLM model families.
#[must_use]
pub fn default_model_pricing(model: &str) -> (f64, f64) {
    let m = model.trim().to_ascii_lowercase();
    if m.contains("mock") {
        (0.0, 0.0)
    } else if m.contains("gpt-4o-mini") {
        (0.15, 0.60)
    } else if m.contains("gpt-4o") {
        (2.50, 10.00)
    } else if m.contains("gemini-2.5-pro") {
        (1.25, 10.00)
    } else if m.contains("gemini-2.5-flash") || m.contains("gemini-2.0-flash") {
        (0.10, 0.40)
    } else if m.contains("claude-3.5-sonnet")
        || m.contains("claude-3-5-sonnet")
        || m.contains("claude-sonnet")
    {
        (3.00, 15.00)
    } else if m.contains("claude-haiku") || m.contains("claude-3-haiku") {
        (0.80, 4.00)
    } else if m.contains("deepseek") {
        (0.27, 1.10)
    } else {
        (0.50, 1.50)
    }
}

/// Estimates USD cost for a call using model-family pricing defaults.
#[must_use]
pub fn estimate_cost_usd(model: &str, prompt_tokens: u64, completion_tokens: u64) -> f64 {
    let (in_rate, out_rate) = default_model_pricing(model);
    calculate_cost_usd(prompt_tokens, completion_tokens, in_rate, out_rate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calculates_cost_for_known_and_mock_models() {
        assert!((estimate_cost_usd("mock-llm", 10_000, 5_000) - 0.0).abs() < f64::EPSILON);

        let gpt4o_mini = estimate_cost_usd("gpt-4o-mini", 1_000_000, 1_000_000);
        assert!((gpt4o_mini - 0.75).abs() < 1e-6);

        let gpt4o = estimate_cost_usd("openai/gpt-4o", 500_000, 100_000);
        assert!((gpt4o - 2.25).abs() < 1e-6);

        let flash = estimate_cost_usd("google/gemini-2.5-flash", 200_000, 50_000);
        assert!((flash - 0.04).abs() < 1e-6);

        let custom = calculate_cost_usd(100_000, 200_000, 1.0, 2.0);
        assert!((custom - 0.50).abs() < 1e-6);
    }
}
