//! One refresh at a time per credential.
//!
//! OAuth providers rotate refresh tokens. Two concurrent refreshes that both
//! read the old token would let the second call invalidate the token the first
//! call just stored, so refreshes serialise on a credential-scoped lock.
//!
//! PostgreSQL deployments use a session advisory lock, which covers every
//! replica sharing the database. The process-local mutex is always taken first
//! to keep same-replica callers from competing for database connections.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

use sha2::{Digest, Sha256};
use sqlx::pool::PoolConnection;
use sqlx::{Any, AnyPool};
use tokio::sync::{Mutex, OwnedMutexGuard};

static LOCAL_LOCKS: OnceLock<StdMutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();

fn local_lock(scope: &str) -> Arc<Mutex<()>> {
    let registry = LOCAL_LOCKS.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut registry = registry.lock().unwrap_or_else(|error| error.into_inner());
    registry
        .entry(scope.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

fn advisory_key(scope: &str) -> i64 {
    let digest = Sha256::digest(scope.as_bytes());
    i64::from_be_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ])
}

pub struct RefreshLock {
    local: Option<OwnedMutexGuard<()>>,
    connection: Option<PoolConnection<Any>>,
    key: i64,
}

impl Drop for RefreshLock {
    fn drop(&mut self) {
        // A panic inside the guarded refresh must not leave a session advisory
        // lock behind on a pooled connection. Unlock on a detached task before
        // the connection returns to the pool.
        if let Some(mut connection) = self.connection.take() {
            let key = self.key;
            tokio::spawn(async move {
                let _ = sqlx::query_scalar::<_, bool>("SELECT pg_advisory_unlock(?)")
                    .bind(key)
                    .fetch_one(&mut *connection)
                    .await;
            });
        }
    }
}

impl RefreshLock {
    pub async fn release(mut self) {
        if let Some(connection) = self.connection.as_mut() {
            let _ = sqlx::query_scalar::<_, bool>("SELECT pg_advisory_unlock(?)")
                .bind(self.key)
                .fetch_one(&mut **connection)
                .await;
        }
        self.connection.take();
        self.local.take();
    }
}

/// Acquire the credential-scoped refresh lock. `postgres` selects the
/// cross-replica advisory lock; SQLite uses the process-local mutex only.
pub async fn acquire(pool: &AnyPool, postgres: bool, scope: &str) -> Result<RefreshLock, String> {
    let local = local_lock(scope).lock_owned().await;
    if !postgres {
        return Ok(RefreshLock {
            local: Some(local),
            connection: None,
            key: 0,
        });
    }
    let mut connection = pool
        .acquire()
        .await
        .map_err(|error| format!("refresh lock connection failed: {error}"))?;
    let key = advisory_key(scope);
    let mut held = false;
    // A refresh is bounded by the 15s token-endpoint timeout. Waiting up to
    // roughly 20s means a request queues behind a live refresh instead of
    // duplicating it, while a stuck lock still returns an error.
    for _ in 0..80 {
        let locked = sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_lock(?)")
            .bind(key)
            .fetch_one(&mut *connection)
            .await
            .map_err(|error| format!("refresh lock failed: {error}"))?;
        if locked {
            held = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    if !held {
        return Err("Timed out waiting for another refresh of this credential.".to_string());
    }
    Ok(RefreshLock {
        local: Some(local),
        connection: Some(connection),
        key,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advisory_keys_are_stable_and_scoped() {
        assert_eq!(advisory_key("tenant:a"), advisory_key("tenant:a"));
        assert_ne!(advisory_key("tenant:a"), advisory_key("tenant:b"));
    }

    #[tokio::test]
    async fn sqlite_lock_serialises_the_same_credential() {
        sqlx::any::install_default_drivers();
        let pool = AnyPool::connect("sqlite::memory:").await.unwrap();
        let first = acquire(&pool, false, "tenant:credential").await.unwrap();
        let waiting = tokio::spawn({
            let pool = pool.clone();
            async move { acquire(&pool, false, "tenant:credential").await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!waiting.is_finished());
        first.release().await;
        let second = waiting.await.unwrap().unwrap();
        second.release().await;
    }
}
