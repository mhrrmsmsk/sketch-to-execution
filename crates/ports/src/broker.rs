use async_trait::async_trait;
use sketch_domain::{AgentMessage, DomainError};

/// Hexagonal port for inter-agent message passing (e.g., RabbitMQ or in-memory broker).
#[async_trait]
pub trait MessageBroker: Send + Sync {
    /// Publishes an inter-agent message onto the broker topic/exchange.
    async fn publish(&self, message: AgentMessage) -> Result<(), DomainError>;

    /// Returns a human-readable identifier for the active broker backend.
    fn backend_name(&self) -> &'static str;

    /// Verifies live broker connectivity.
    async fn health_check(&self) -> Result<(), DomainError>;
}

/// Default no-op broker used in standalone CLI runs and isolated unit tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopMessageBroker;

#[async_trait]
impl MessageBroker for NoopMessageBroker {
    async fn publish(&self, _message: AgentMessage) -> Result<(), DomainError> {
        Ok(())
    }

    fn backend_name(&self) -> &'static str {
        "noop"
    }

    async fn health_check(&self) -> Result<(), DomainError> {
        Ok(())
    }
}
