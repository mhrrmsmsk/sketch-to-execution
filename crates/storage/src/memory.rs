use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use async_trait::async_trait;
use sketch_domain::{
    AgentMessage, AgentUsageBreakdown, ArtifactRecord, DailyUsagePoint, DomainError,
    ModelUsageBreakdown, RunId, RunState, RunSummary, RunUsageBreakdown, TaskState, ToolAuditEntry,
    UsageAnalytics, UsageRecord,
};
use sketch_ports::StateStore;
use tokio::sync::RwLock;

#[derive(Default)]
struct InnerStore {
    runs: HashMap<RunId, RunState>,
    artifacts: HashMap<RunId, Vec<ArtifactRecord>>,
    audits: HashMap<RunId, Vec<ToolAuditEntry>>,
    messages: HashMap<RunId, Vec<AgentMessage>>,
    usage: HashMap<RunId, Vec<UsageRecord>>,
}

/// Fast thread-safe in-memory `StateStore` adapter for unit and integration tests.
#[derive(Clone, Default)]
pub struct InMemoryStateStore {
    inner: Arc<RwLock<InnerStore>>,
}

impl InMemoryStateStore {
    /// Creates an empty in-memory state store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl StateStore for InMemoryStateStore {
    async fn save_run(&self, state: &RunState) -> Result<(), DomainError> {
        let mut guard = self.inner.write().await;
        guard.runs.insert(state.run_id, state.clone());
        Ok(())
    }

    async fn load_run(&self, run_id: RunId) -> Result<Option<RunState>, DomainError> {
        let guard = self.inner.read().await;
        Ok(guard.runs.get(&run_id).cloned())
    }

    async fn list_runs(&self) -> Result<Vec<RunSummary>, DomainError> {
        let guard = self.inner.read().await;
        let mut summaries: Vec<RunSummary> = guard
            .runs
            .values()
            .map(|r| RunSummary {
                run_id: r.run_id,
                stage: r.stage,
                workspace_dir: r.workspace_dir.clone(),
                instructions: r.instructions.clone(),
                token_usage: r.token_usage,
                total_cost_usd: r.total_cost_usd,
                retry_count: r.retry_count,
                created_at: r.created_at,
                updated_at: r.updated_at,
            })
            .collect();
        summaries.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        Ok(summaries)
    }

    async fn save_task_state(&self, run_id: RunId, task: &TaskState) -> Result<(), DomainError> {
        let mut guard = self.inner.write().await;
        if let Some(run) = guard.runs.get_mut(&run_id) {
            run.tasks.insert(task.task_id.clone(), task.clone());
            run.updated_at = task.updated_at;
        }
        Ok(())
    }

    async fn save_artifact(&self, artifact: &ArtifactRecord) -> Result<(), DomainError> {
        let mut guard = self.inner.write().await;
        let entries = guard.artifacts.entry(artifact.run_id).or_default();
        if let Some(existing) = entries.iter_mut().find(|a| a.id == artifact.id) {
            *existing = artifact.clone();
        } else {
            entries.push(artifact.clone());
        }
        Ok(())
    }

    async fn load_artifacts(&self, run_id: RunId) -> Result<Vec<ArtifactRecord>, DomainError> {
        let guard = self.inner.read().await;
        Ok(guard.artifacts.get(&run_id).cloned().unwrap_or_default())
    }

    async fn record_tool_audit(&self, entry: &ToolAuditEntry) -> Result<(), DomainError> {
        let mut guard = self.inner.write().await;
        guard
            .audits
            .entry(entry.run_id)
            .or_default()
            .push(entry.clone());
        Ok(())
    }

    async fn load_tool_audits(&self, run_id: RunId) -> Result<Vec<ToolAuditEntry>, DomainError> {
        let guard = self.inner.read().await;
        Ok(guard.audits.get(&run_id).cloned().unwrap_or_default())
    }

    async fn record_agent_message(&self, message: &AgentMessage) -> Result<(), DomainError> {
        let mut guard = self.inner.write().await;
        guard
            .messages
            .entry(message.run_id)
            .or_default()
            .push(message.clone());
        Ok(())
    }

    async fn load_agent_messages(&self, run_id: RunId) -> Result<Vec<AgentMessage>, DomainError> {
        let guard = self.inner.read().await;
        Ok(guard.messages.get(&run_id).cloned().unwrap_or_default())
    }

    async fn record_usage(&self, record: &UsageRecord) -> Result<(), DomainError> {
        let mut guard = self.inner.write().await;
        guard
            .usage
            .entry(record.run_id)
            .or_default()
            .push(record.clone());
        Ok(())
    }

    async fn load_usage_records(&self, run_id: RunId) -> Result<Vec<UsageRecord>, DomainError> {
        let guard = self.inner.read().await;
        Ok(guard.usage.get(&run_id).cloned().unwrap_or_default())
    }

    async fn load_usage_analytics(&self) -> Result<UsageAnalytics, DomainError> {
        let guard = self.inner.read().await;
        let mut analytics = UsageAnalytics::default();
        let mut by_day: BTreeMap<String, DailyUsagePoint> = BTreeMap::new();
        let mut by_agent: BTreeMap<String, AgentUsageBreakdown> = BTreeMap::new();
        let mut by_model: BTreeMap<String, ModelUsageBreakdown> = BTreeMap::new();

        for records in guard.usage.values() {
            for rec in records {
                analytics.total_prompt_tokens =
                    analytics.total_prompt_tokens.saturating_add(rec.prompt_tokens);
                analytics.total_completion_tokens = analytics
                    .total_completion_tokens
                    .saturating_add(rec.completion_tokens);
                analytics.total_tokens = analytics.total_tokens.saturating_add(rec.total_tokens);
                analytics.total_cost_usd += rec.cost_usd;
                analytics.total_calls = analytics.total_calls.saturating_add(1);

                let day = rec.created_at.format("%Y-%m-%d").to_string();
                let d = by_day.entry(day.clone()).or_insert_with(|| DailyUsagePoint {
                    date: day,
                    ..DailyUsagePoint::default()
                });
                d.prompt_tokens = d.prompt_tokens.saturating_add(rec.prompt_tokens);
                d.completion_tokens = d.completion_tokens.saturating_add(rec.completion_tokens);
                d.total_tokens = d.total_tokens.saturating_add(rec.total_tokens);
                d.cost_usd += rec.cost_usd;
                d.call_count = d.call_count.saturating_add(1);

                let a = by_agent
                    .entry(rec.agent_name.clone())
                    .or_insert_with(|| AgentUsageBreakdown {
                        agent_name: rec.agent_name.clone(),
                        ..AgentUsageBreakdown::default()
                    });
                a.prompt_tokens = a.prompt_tokens.saturating_add(rec.prompt_tokens);
                a.completion_tokens = a.completion_tokens.saturating_add(rec.completion_tokens);
                a.total_tokens = a.total_tokens.saturating_add(rec.total_tokens);
                a.cost_usd += rec.cost_usd;
                a.call_count = a.call_count.saturating_add(1);

                let m = by_model
                    .entry(rec.model.clone())
                    .or_insert_with(|| ModelUsageBreakdown {
                        model: rec.model.clone(),
                        ..ModelUsageBreakdown::default()
                    });
                m.prompt_tokens = m.prompt_tokens.saturating_add(rec.prompt_tokens);
                m.completion_tokens = m.completion_tokens.saturating_add(rec.completion_tokens);
                m.total_tokens = m.total_tokens.saturating_add(rec.total_tokens);
                m.cost_usd += rec.cost_usd;
                m.call_count = m.call_count.saturating_add(1);
            }
        }

        let mut runs: Vec<RunUsageBreakdown> = guard
            .runs
            .values()
            .map(|r| RunUsageBreakdown {
                run_id: r.run_id,
                stage: r.stage.to_string(),
                instructions: r.instructions.clone(),
                prompt_tokens: r.token_usage.prompt_tokens,
                completion_tokens: r.token_usage.completion_tokens,
                total_tokens: r.token_usage.total_tokens,
                cost_usd: r.total_cost_usd,
                created_at: r.created_at,
            })
            .collect();
        runs.sort_by_key(|r| std::cmp::Reverse(r.created_at));

        analytics.total_runs = runs.len() as u64;
        analytics.by_day = by_day.into_values().collect();
        let mut agent_vec: Vec<_> = by_agent.into_values().collect();
        agent_vec.sort_by_key(|a| std::cmp::Reverse(a.total_tokens));
        analytics.by_agent = agent_vec;
        let mut model_vec: Vec<_> = by_model.into_values().collect();
        model_vec.sort_by_key(|m| std::cmp::Reverse(m.total_tokens));
        analytics.by_model = model_vec;
        analytics.by_run = runs;
        Ok(analytics)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sketch_domain::{BudgetConfig, TaskId, TaskStatus};

    #[tokio::test]
    async fn memory_store_persists_run_and_task_updates() -> Result<(), DomainError> {
        let store = InMemoryStateStore::new();
        let run_id = RunId::new();
        let state = RunState::new(
            run_id,
            "sketch.png".to_owned(),
            "image/png".to_owned(),
            "AAAA".to_owned(),
            "/tmp/ws".to_owned(),
            BudgetConfig::default(),
        );
        store.save_run(&state).await?;

        let mut task = TaskState::pending(TaskId::new("t1"));
        task.status = TaskStatus::Completed;
        store.save_task_state(run_id, &task).await?;

        let loaded = store.load_run(run_id).await?;
        let Some(loaded_state) = loaded else {
            return Err(DomainError::NotFound {
                entity: "run".to_owned(),
                id: run_id.to_string(),
            });
        };
        assert_eq!(
            loaded_state.tasks.get(&TaskId::new("t1")).map(|t| t.status),
            Some(TaskStatus::Completed)
        );
        Ok(())
    }
}
