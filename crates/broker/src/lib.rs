use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use lapin::options::{
    BasicPublishOptions, ExchangeDeclareOptions, QueueBindOptions, QueueDeclareOptions,
};
use lapin::types::FieldTable;
use lapin::{BasicProperties, Channel, Connection, ConnectionProperties, ExchangeKind};
use sketch_domain::{AgentMessage, DomainError};
use sketch_ports::MessageBroker;
use tokio::sync::{broadcast, RwLock};
use tracing::{info, warn};

const EXCHANGE_NAME: &str = "sketch.agents";
const QUEUE_NAME: &str = "sketch.agent.events";
const QUEUE_BINDING_KEY: &str = "run.#";
const CONNECT_MAX_ATTEMPTS: usize = 5;
const CONNECT_RETRY_DELAY: Duration = Duration::from_secs(1);

/// Sanitizes an agent identifier so it forms a safe RabbitMQ topic routing segment.
#[must_use]
pub fn sanitize_routing_segment(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        "agent".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Builds the RabbitMQ topic routing key for an `AgentMessage`.
#[must_use]
pub fn routing_key_for(message: &AgentMessage) -> String {
    format!(
        "run.{}.{}",
        message.run_id,
        sanitize_routing_segment(&message.to_agent)
    )
}

/// In-memory broadcast broker for tests and environments without RabbitMQ.
#[derive(Clone)]
pub struct InMemoryBroker {
    messages: Arc<RwLock<Vec<AgentMessage>>>,
    tx: broadcast::Sender<AgentMessage>,
}

impl Default for InMemoryBroker {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryBroker {
    #[must_use]
    pub fn new() -> Self {
        let (tx, _rx) = broadcast::channel(256);
        Self {
            messages: Arc::new(RwLock::new(Vec::new())),
            tx,
        }
    }

    /// Returns a snapshot of all published messages.
    pub async fn messages(&self) -> Vec<AgentMessage> {
        self.messages.read().await.clone()
    }

    /// Subscribes to live published messages.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<AgentMessage> {
        self.tx.subscribe()
    }
}

#[async_trait]
impl MessageBroker for InMemoryBroker {
    async fn publish(&self, message: AgentMessage) -> Result<(), DomainError> {
        self.messages.write().await.push(message.clone());
        let _ = self.tx.send(message);
        Ok(())
    }

    fn backend_name(&self) -> &'static str {
        "in_memory"
    }

    async fn health_check(&self) -> Result<(), DomainError> {
        Ok(())
    }
}

/// RabbitMQ AMQP topic-exchange broker powered by `lapin`.
pub struct RabbitMqBroker {
    connection: Connection,
    channel: Channel,
}

impl RabbitMqBroker {
    /// Connects to RabbitMQ with bounded retries and declares the durable exchange and audit queue.
    pub async fn connect(amqp_url: &str) -> Result<Self, DomainError> {
        let mut last_err = None;

        for attempt in 1..=CONNECT_MAX_ATTEMPTS {
            match Connection::connect(amqp_url, ConnectionProperties::default()).await {
                Ok(connection) => {
                    let channel = connection.create_channel().await.map_err(|err| {
                        DomainError::StorageError {
                            message: format!("failed to open RabbitMQ channel: {err}"),
                        }
                    })?;

                    channel
                        .exchange_declare(
                            EXCHANGE_NAME,
                            ExchangeKind::Topic,
                            ExchangeDeclareOptions {
                                durable: true,
                                ..ExchangeDeclareOptions::default()
                            },
                            FieldTable::default(),
                        )
                        .await
                        .map_err(|err| DomainError::StorageError {
                            message: format!("failed to declare exchange '{EXCHANGE_NAME}': {err}"),
                        })?;

                    channel
                        .queue_declare(
                            QUEUE_NAME,
                            QueueDeclareOptions {
                                durable: true,
                                ..QueueDeclareOptions::default()
                            },
                            FieldTable::default(),
                        )
                        .await
                        .map_err(|err| DomainError::StorageError {
                            message: format!("failed to declare queue '{QUEUE_NAME}': {err}"),
                        })?;

                    channel
                        .queue_bind(
                            QUEUE_NAME,
                            EXCHANGE_NAME,
                            QUEUE_BINDING_KEY,
                            QueueBindOptions::default(),
                            FieldTable::default(),
                        )
                        .await
                        .map_err(|err| DomainError::StorageError {
                            message: format!(
                                "failed to bind queue '{QUEUE_NAME}' to '{EXCHANGE_NAME}': {err}"
                            ),
                        })?;

                    info!(
                        exchange = EXCHANGE_NAME,
                        queue = QUEUE_NAME,
                        attempt,
                        "connected to RabbitMQ message broker"
                    );
                    return Ok(Self {
                        connection,
                        channel,
                    });
                }
                Err(err) => {
                    warn!(attempt, max_attempts = CONNECT_MAX_ATTEMPTS, error = %err, "RabbitMQ connect failed; retrying");
                    last_err = Some(err);
                    if attempt < CONNECT_MAX_ATTEMPTS {
                        tokio::time::sleep(CONNECT_RETRY_DELAY).await;
                    }
                }
            }
        }

        let err_msg = last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown connection error".to_owned());
        Err(DomainError::StorageError {
            message: format!("failed to connect to RabbitMQ after {CONNECT_MAX_ATTEMPTS} attempts: {err_msg}"),
        })
    }
}

#[async_trait]
impl MessageBroker for RabbitMqBroker {
    async fn publish(&self, message: AgentMessage) -> Result<(), DomainError> {
        let payload = serde_json::to_vec(&message).map_err(|err| DomainError::ValidationError {
            message: format!("failed to serialize AgentMessage: {err}"),
        })?;
        let routing_key = routing_key_for(&message);

        let properties = BasicProperties::default()
            .with_content_type("application/json".into())
            .with_delivery_mode(2)
            .with_type(message.topic.clone().into());

        self.channel
            .basic_publish(
                EXCHANGE_NAME,
                &routing_key,
                BasicPublishOptions::default(),
                &payload,
                properties,
            )
            .await
            .map_err(|err| DomainError::StorageError {
                message: format!("failed to publish RabbitMQ message: {err}"),
            })?
            .await
            .map_err(|err| DomainError::StorageError {
                message: format!("RabbitMQ publisher confirmation failed: {err}"),
            })?;

        Ok(())
    }

    fn backend_name(&self) -> &'static str {
        "rabbitmq"
    }

    async fn health_check(&self) -> Result<(), DomainError> {
        if self.connection.status().connected() {
            Ok(())
        } else {
            Err(DomainError::StorageError {
                message: "RabbitMQ connection is not connected".to_owned(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use sketch_domain::RunId;

    use super::*;

    #[test]
    fn sanitizes_routing_segments_and_builds_key() {
        assert_eq!(sanitize_routing_segment("worker:backend_dev"), "worker_backend_dev");
        assert_eq!(sanitize_routing_segment("Formalizer (VLM)"), "formalizer__vlm");
        assert_eq!(sanitize_routing_segment("///"), "agent");

        let run_id = RunId::new();
        let msg = AgentMessage {
            id: "m1".to_owned(),
            run_id,
            from_agent: "orchestrator".to_owned(),
            to_agent: "worker:qa_engineer".to_owned(),
            topic: "task.dispatched".to_owned(),
            summary: "dispatch".to_owned(),
            payload_preview: None,
            timestamp: Utc::now(),
        };
        assert_eq!(
            routing_key_for(&msg),
            format!("run.{run_id}.worker_qa_engineer")
        );
    }

    #[tokio::test]
    async fn in_memory_broker_records_and_broadcasts_messages(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let broker = InMemoryBroker::new();
        let mut rx = broker.subscribe();
        let msg = AgentMessage {
            id: "m-test".to_owned(),
            run_id: RunId::new(),
            from_agent: "planner".to_owned(),
            to_agent: "orchestrator".to_owned(),
            topic: "plan.created".to_owned(),
            summary: "4 tasks".to_owned(),
            payload_preview: Some("dag".to_owned()),
            timestamp: Utc::now(),
        };

        broker.publish(msg.clone()).await?;
        assert_eq!(broker.backend_name(), "in_memory");
        broker.health_check().await?;

        let received = rx.recv().await?;
        assert_eq!(received, msg);
        assert_eq!(broker.messages().await.len(), 1);
        Ok(())
    }
}
