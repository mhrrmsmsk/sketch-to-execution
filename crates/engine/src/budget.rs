use std::sync::{Arc, Mutex};

use sketch_domain::{BudgetConfig, DomainError, TokenUsage};

/// Thread-safe token and retry budget guard shared across orchestrator and worker agents.
#[derive(Debug, Clone)]
pub struct BudgetTracker {
    config: BudgetConfig,
    inner: Arc<Mutex<BudgetInner>>,
}

#[derive(Debug)]
struct BudgetInner {
    usage: TokenUsage,
    retry_count: u32,
}

impl BudgetTracker {
    /// Creates a new tracker initialized from persisted run usage and retry count.
    #[must_use]
    pub fn new(config: BudgetConfig, initial_usage: TokenUsage, initial_retries: u32) -> Self {
        Self {
            config,
            inner: Arc::new(Mutex::new(BudgetInner {
                usage: initial_usage,
                retry_count: initial_retries,
            })),
        }
    }

    /// Verifies that the run has not already exceeded its token budget.
    pub fn check_budget(&self) -> Result<(), DomainError> {
        let guard = self.inner.lock().map_err(|_| DomainError::ValidationError {
            message: "budget tracker mutex poisoned".to_owned(),
        })?;
        if guard.usage.total_tokens > self.config.max_total_tokens {
            return Err(DomainError::BudgetExceeded {
                used_tokens: guard.usage.total_tokens,
                max_tokens: self.config.max_total_tokens,
            });
        }
        Ok(())
    }

    /// Records token consumption and returns `BudgetExceeded` if the limit is surpassed.
    pub fn record_usage(&self, delta: &TokenUsage) -> Result<TokenUsage, DomainError> {
        let mut guard = self.inner.lock().map_err(|_| DomainError::ValidationError {
            message: "budget tracker mutex poisoned".to_owned(),
        })?;
        guard.usage.add(delta);
        let current = guard.usage;
        if current.total_tokens > self.config.max_total_tokens {
            return Err(DomainError::BudgetExceeded {
                used_tokens: current.total_tokens,
                max_tokens: self.config.max_total_tokens,
            });
        }
        Ok(current)
    }

    /// Increments retry count or returns `MaxRetriesExceeded` if the limit would be exceeded.
    pub fn increment_retry(&self) -> Result<u32, DomainError> {
        let mut guard = self.inner.lock().map_err(|_| DomainError::ValidationError {
            message: "budget tracker mutex poisoned".to_owned(),
        })?;
        let next = guard.retry_count.saturating_add(1);
        if next > self.config.max_retries {
            return Err(DomainError::MaxRetriesExceeded {
                retries: next,
                max_retries: self.config.max_retries,
            });
        }
        guard.retry_count = next;
        Ok(next)
    }

    /// Returns a snapshot of `(TokenUsage, retry_count)`.
    #[must_use]
    pub fn snapshot(&self) -> (TokenUsage, u32) {
        self.inner
            .lock()
            .map(|g| (g.usage, g.retry_count))
            .unwrap_or_default()
    }

    /// Returns the configured token limit.
    #[must_use]
    pub const fn max_total_tokens(&self) -> u64 {
        self.config.max_total_tokens
    }

    /// Returns the configured max retries.
    #[must_use]
    pub const fn max_retries(&self) -> u32 {
        self.config.max_retries
    }
}
