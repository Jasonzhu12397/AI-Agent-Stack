//! Per-plugin admission control for capability invocations.
//!
//! `max_concurrency` is stored with every plugin definition. The registry
//! enforces it inside one API process: callers beyond the limit wait briefly
//! and then fail with `CAPABILITY_CONCURRENCY_LIMITED` instead of piling up
//! unbounded work behind a slow upstream. Limits are process-local, so a
//! multi-replica deployment must treat the configured value as per replica.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

struct Entry {
    limit: i64,
    semaphore: Arc<Semaphore>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginLimitError {
    InvalidLimit,
    SemaphoreClosed,
    TimedOut,
}

#[derive(Clone)]
pub struct PluginLimits {
    entries: Arc<Mutex<HashMap<String, Entry>>>,
}

impl PluginLimits {
    pub fn new() -> Self {
        Self {
            entries: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Reserve one invocation slot for `key`. A changed limit installs a fresh
    /// semaphore; in-flight holders finish on the old one.
    pub async fn acquire(
        &self,
        key: &str,
        limit: i64,
        wait: Duration,
    ) -> Result<OwnedSemaphorePermit, PluginLimitError> {
        if !(1..=64).contains(&limit) {
            return Err(PluginLimitError::InvalidLimit);
        }
        let semaphore = {
            let mut entries = match self.entries.lock() {
                Ok(entries) => entries,
                Err(poisoned) => poisoned.into_inner(),
            };
            let entry = entries.entry(key.to_string()).or_insert_with(|| Entry {
                limit,
                semaphore: Arc::new(Semaphore::new(limit as usize)),
            });
            if entry.limit != limit {
                entry.limit = limit;
                entry.semaphore = Arc::new(Semaphore::new(limit as usize));
            }
            Arc::clone(&entry.semaphore)
        };
        match tokio::time::timeout(wait, semaphore.acquire_owned()).await {
            Ok(Ok(permit)) => Ok(permit),
            Ok(Err(_)) => Err(PluginLimitError::SemaphoreClosed),
            Err(_) => Err(PluginLimitError::TimedOut),
        }
    }
}

impl Default for PluginLimits {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn limit_is_enforced_and_released() {
        let limits = PluginLimits::new();
        let short = Duration::from_millis(20);
        let first = limits.acquire("tenant:plugin", 2, short).await.unwrap();
        let second = limits.acquire("tenant:plugin", 2, short).await.unwrap();
        assert!(limits.acquire("tenant:plugin", 2, short).await.is_err());
        drop(first);
        assert!(limits.acquire("tenant:plugin", 2, short).await.is_ok());
        drop(second);
    }

    #[tokio::test]
    async fn keys_are_isolated_and_limit_changes_apply_to_new_callers() {
        let limits = PluginLimits::new();
        let short = Duration::from_millis(20);
        let held = limits.acquire("tenant:a", 1, short).await.unwrap();
        assert!(limits.acquire("tenant:a", 1, short).await.is_err());
        assert!(limits.acquire("tenant:b", 1, short).await.is_ok());

        let raised = limits.acquire("tenant:a", 2, short).await.unwrap();
        assert!(limits.acquire("tenant:a", 2, short).await.is_ok());
        drop(raised);
        drop(held);
    }

    #[tokio::test]
    async fn invalid_limits_are_rejected() {
        let limits = PluginLimits::new();
        let short = Duration::from_millis(20);
        assert!(limits.acquire("tenant:a", 0, short).await.is_err());
        assert!(limits.acquire("tenant:a", 65, short).await.is_err());
    }
}
