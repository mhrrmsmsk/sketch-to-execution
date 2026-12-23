use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use sketch_domain::{DomainError, RunId, WorkerProfile};
use sketch_ports::{EventSink, StateStore, WorkflowEvent};
use sketch_storage_pg::PgStateStore;
use tokio::sync::{broadcast, RwLock};
use tracing::warn;
use uuid::Uuid;

const CHANNEL_CAPACITY: usize = 256;

/// Extended persistence trait required by the Axum API (adds health check, event log, and worker CRUD).
#[async_trait]
pub trait ApiStateBackend: StateStore + Send + Sync {
    fn as_state_store(self: Arc<Self>) -> Arc<dyn StateStore>;
    async fn health_check(&self) -> Result<(), DomainError>;
    async fn record_run_event(
        &self,
        run_id: RunId,
        event: &WorkflowEvent,
    ) -> Result<(), DomainError>;
    async fn load_run_events(&self, run_id: RunId) -> Result<Vec<WorkflowEvent>, DomainError>;
    async fn list_worker_profiles(&self) -> Result<Vec<WorkerProfile>, DomainError>;
    async fn get_worker_profiles_by_ids(
        &self,
        ids: &[Uuid],
    ) -> Result<Vec<WorkerProfile>, DomainError>;
    async fn create_worker_profile(
        &self,
        profile: &WorkerProfile,
    ) -> Result<WorkerProfile, DomainError>;
    async fn update_worker_profile(
        &self,
        profile: &WorkerProfile,
    ) -> Result<Option<WorkerProfile>, DomainError>;
    async fn delete_worker_profile(&self, id: Uuid) -> Result<bool, DomainError>;
}

#[async_trait]
impl ApiStateBackend for PgStateStore {
    fn as_state_store(self: Arc<Self>) -> Arc<dyn StateStore> {
        self
    }

    async fn health_check(&self) -> Result<(), DomainError> {
        Self::health_check(self).await
    }

    async fn record_run_event(
        &self,
        run_id: RunId,
        event: &WorkflowEvent,
    ) -> Result<(), DomainError> {
        Self::record_run_event(self, run_id, event).await
    }

    async fn load_run_events(&self, run_id: RunId) -> Result<Vec<WorkflowEvent>, DomainError> {
        Self::load_run_events(self, run_id).await
    }

    async fn list_worker_profiles(&self) -> Result<Vec<WorkerProfile>, DomainError> {
        Self::list_worker_profiles(self).await
    }

    async fn get_worker_profiles_by_ids(
        &self,
        ids: &[Uuid],
    ) -> Result<Vec<WorkerProfile>, DomainError> {
        Self::get_worker_profiles_by_ids(self, ids).await
    }

    async fn create_worker_profile(
        &self,
        profile: &WorkerProfile,
    ) -> Result<WorkerProfile, DomainError> {
        Self::create_worker_profile(self, profile).await
    }

    async fn update_worker_profile(
        &self,
        profile: &WorkerProfile,
    ) -> Result<Option<WorkerProfile>, DomainError> {
        Self::update_worker_profile(self, profile).await
    }

    async fn delete_worker_profile(&self, id: Uuid) -> Result<bool, DomainError> {
        Self::delete_worker_profile(self, id).await
    }
}

/// Manages per-run `tokio::sync::broadcast` channels for live SSE event streaming.
#[derive(Default)]
pub struct EventHub {
    channels: RwLock<HashMap<RunId, broadcast::Sender<WorkflowEvent>>>,
}

impl EventHub {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Subscribes to live workflow events for `run_id`, creating the channel if absent.
    pub async fn subscribe(&self, run_id: RunId) -> broadcast::Receiver<WorkflowEvent> {
        let mut guard = self.channels.write().await;
        let sender = guard
            .entry(run_id)
            .or_insert_with(|| broadcast::channel(CHANNEL_CAPACITY).0);
        sender.subscribe()
    }

    /// Publishes an event to any connected SSE subscribers for `run_id`.
    pub async fn publish(&self, run_id: RunId, event: WorkflowEvent) {
        let guard = self.channels.read().await;
        if let Some(sender) = guard.get(&run_id) {
            let _ = sender.send(event);
        }
    }
}

/// `EventSink` implementation that broadcasts live events over SSE and persists them to the store.
pub struct BroadcastEventSink {
    run_id: RunId,
    hub: Arc<EventHub>,
    store: Arc<dyn ApiStateBackend>,
}

impl BroadcastEventSink {
    #[must_use]
    pub fn new(run_id: RunId, hub: Arc<EventHub>, store: Arc<dyn ApiStateBackend>) -> Self {
        Self { run_id, hub, store }
    }
}

#[async_trait]
impl EventSink for BroadcastEventSink {
    async fn emit(&self, event: WorkflowEvent) {
        if let Err(err) = self.store.record_run_event(self.run_id, &event).await {
            warn!(run_id = %self.run_id, error = %err, "failed to persist workflow event");
        }
        self.hub.publish(self.run_id, event).await;
    }
}
