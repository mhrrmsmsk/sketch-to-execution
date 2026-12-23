use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::TaskId;

/// Result of a single deterministic command check executed inside the sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CheckResult {
    pub command: String,
    pub passed: bool,
    pub stdout: String,
    pub stderr: String,
    pub exit_code: Option<i32>,
}

/// LLM-as-a-Judge assessment for a single acceptance criterion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CriterionAssessment {
    pub criterion_id: String,
    pub passed: bool,
    pub rationale: String,
}

/// Combined verification report returned by `VerificationAgent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VerificationReport {
    pub passed: bool,
    pub feedback: String,
    #[serde(default)]
    pub failed_task_ids: Vec<TaskId>,
    #[serde(default)]
    pub deterministic_checks: Vec<CheckResult>,
    #[serde(default)]
    pub criteria_assessments: Vec<CriterionAssessment>,
}
