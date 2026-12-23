use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::RunId;

/// A structured message exchanged between agents via the `MessageBroker` port (e.g., RabbitMQ).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentMessage {
    pub id: String,
    pub run_id: RunId,
    pub from_agent: String,
    pub to_agent: String,
    pub topic: String,
    pub summary: String,
    #[serde(default)]
    pub payload_preview: Option<String>,
    pub timestamp: DateTime<Utc>,
}
