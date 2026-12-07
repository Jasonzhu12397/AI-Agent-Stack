//! Cluster-wide admission control for plugin capability invocations.
//!
//! `max_concurrency` is stored with each plugin definition. A process-local
//! semaphore only bounds one API replica, so a deployment with N replicas could
//! run N times the configured work. This module takes a short lease in the
//! shared database instead. The lease row is counted under a lock on the
//! plugin's coordinator row, which serialises admission across replicas for
//! both PostgreSQL and SQLite. A lease carries an expiry so a crashed replica
//! cannot hold a slot forever.

use chrono::{SecondsFormat, Utc};
use sqlx::AnyPool;

#[derive(Debug)]
pub struct Lease {
    pool: AnyPool,
    lease_id: String,
    released: bool,
}

impl Lease {
    pub async fn release(mut self) -> Result<(), String> {
        self.released = true;
        delete_lease(&self.pool, &self.lease_id).await
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        let pool = self.pool.clone();
        let lease_id = self.lease_id.clone();
        // The expiry still protects the slot if this task never runs because
        // the runtime is shutting down.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = delete_lease(&pool, &lease_id).await;
            });
        }
    }
}

async fn delete_lease(pool: &AnyPool, lease_id: &str) -> Result<(), String> {
    sqlx::query("DELETE FROM core_plugincapacitylease WHERE CAST(lease_id AS TEXT) = ?")
        .bind(lease_id)
        .execute(pool)
        .await
        .map_err(|error| error.to_string())?;
    Ok(())
}

/// Take one slot for `plugin_id` if the shared limit still has room.
///
/// `Ok(None)` means the limit was reached. `Err` means the lease store itself
/// failed; callers must not execute the capability without a lease because the
/// cluster-wide guarantee would be lost.
pub async fn acquire(
    pool: &AnyPool,
    postgres: bool,
    tenant_id: &str,
    plugin_id: &str,
    limit: i64,
    lease_seconds: i64,
) -> Result<Option<Lease>, String> {
    if !(1..=64).contains(&limit) {
        return Err("Plugin max_concurrency must be between 1 and 64.".into());
    }
    if plugin_id.trim().is_empty() {
        return Err("Plugin id is required for concurrency admission.".into());
    }
    let lease_seconds = lease_seconds.clamp(30, 600);
    let now = Utc::now();
    let now_text = now.to_rfc3339_opts(SecondsFormat::Micros, false);
    let expires = (now + chrono::Duration::seconds(lease_seconds))
        .to_rfc3339_opts(SecondsFormat::Micros, false);
    let late = if postgres { "?::timestamptz" } else { "?" };
    let mut transaction = pool.begin().await.map_err(|error| error.to_string())?;
    let insert_coordinator = if postgres {
        "INSERT INTO core_pluginconcurrency (plugin_id, tenant_id, updated_at) \
         VALUES (?, ?, ?::timestamptz) ON CONFLICT (plugin_id) DO NOTHING"
    } else {
        "INSERT INTO core_pluginconcurrency (plugin_id, tenant_id, updated_at) \
         VALUES (?, ?, ?) ON CONFLICT (plugin_id) DO NOTHING"
    };
    sqlx::query(insert_coordinator)
        .bind(plugin_id)
        .bind(tenant_id)
        .bind(&now_text)
        .execute(&mut *transaction)
        .await
        .map_err(|error| error.to_string())?;
    // A no-op update takes the coordinator row lock. The count and insert below
    // are then serialised, so two replicas cannot both observe the last slot.
    sqlx::query("UPDATE core_pluginconcurrency SET updated_at = updated_at WHERE plugin_id = ?")
        .bind(plugin_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| error.to_string())?;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DELETE FROM core_plugincapacitylease WHERE plugin_id = ? AND expires_at <= {late}"
    )))
    .bind(plugin_id)
    .bind(&now_text)
    .execute(&mut *transaction)
    .await
    .map_err(|error| error.to_string())?;
    let active: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT CAST(COUNT(*) AS BIGINT) FROM core_plugincapacitylease \
         WHERE plugin_id = ? AND expires_at > {late}"
    )))
    .bind(plugin_id)
    .bind(&now_text)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| error.to_string())?;
    if active >= limit {
        let _ = transaction.rollback().await;
        return Ok(None);
    }
    let lease_id = uuid::Uuid::new_v4().to_string();
    let insert_lease = if postgres {
        "INSERT INTO core_plugincapacitylease (lease_id, plugin_id, expires_at, created_at) \
         VALUES (?, ?, ?::timestamptz, ?::timestamptz)"
    } else {
        "INSERT INTO core_plugincapacitylease (lease_id, plugin_id, expires_at, created_at) \
         VALUES (?, ?, ?, ?)"
    };
    sqlx::query(insert_lease)
        .bind(&lease_id)
        .bind(plugin_id)
        .bind(&expires)
        .bind(&now_text)
        .execute(&mut *transaction)
        .await
        .map_err(|error| error.to_string())?;
    transaction
        .commit()
        .await
        .map_err(|error| error.to_string())?;
    Ok(Some(Lease {
        pool: pool.clone(),
        lease_id,
        released: false,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    async fn pool() -> AnyPool {
        sqlx::any::install_default_drivers();
        let pool = sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        for statement in [
            "CREATE TABLE core_pluginconcurrency (plugin_id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, updated_at TIMESTAMP NOT NULL)",
            "CREATE TABLE core_plugincapacitylease (lease_id TEXT PRIMARY KEY, plugin_id TEXT NOT NULL, expires_at TIMESTAMP NOT NULL, created_at TIMESTAMP NOT NULL)",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }
        pool
    }

    #[tokio::test]
    async fn limits_across_callers_and_releases_the_slot() {
        let pool = pool().await;
        let first = acquire(&pool, false, "t", "p", 2, 60)
            .await
            .unwrap()
            .unwrap();
        let second = acquire(&pool, false, "t", "p", 2, 60)
            .await
            .unwrap()
            .unwrap();
        assert!(acquire(&pool, false, "t", "p", 2, 60)
            .await
            .unwrap()
            .is_none());
        first.release().await.unwrap();
        assert!(acquire(&pool, false, "t", "p", 2, 60)
            .await
            .unwrap()
            .is_some());
        drop(second);
    }

    #[tokio::test]
    async fn expired_leases_do_not_hold_slots() {
        let pool = pool().await;
        let _held = acquire(&pool, false, "t", "p", 1, 60)
            .await
            .unwrap()
            .unwrap();
        sqlx::query(
            "UPDATE core_plugincapacitylease SET expires_at = '2000-01-01T00:00:00.000000+00:00'",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(acquire(&pool, false, "t", "p", 1, 60)
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn tenants_and_plugins_are_isolated() {
        let pool = pool().await;
        let held = acquire(&pool, false, "t1", "p1", 1, 60)
            .await
            .unwrap()
            .unwrap();
        assert!(acquire(&pool, false, "t1", "p1", 1, 60)
            .await
            .unwrap()
            .is_none());
        assert!(acquire(&pool, false, "t2", "p2", 1, 60)
            .await
            .unwrap()
            .is_some());
        drop(held);
    }
}
