//! Durable brute-force protection for the password login.
//!
//! Counters live in `rust_login_throttle` so every replica enforces the same
//! budget and a restart does not reset an attacker's progress. Two fixed
//! windows are kept: ten failures per normalised username and thirty per client
//! IP within five minutes. Successful authentication removes both rows.

use std::time::{SystemTime, UNIX_EPOCH};

use sqlx::AnyPool;

pub const WINDOW_SECONDS: i64 = 300;
pub const USER_LIMIT: i64 = 10;
pub const IP_LIMIT: i64 = 30;

pub fn keys(ip: &str, username: &str) -> Vec<String> {
    vec![
        format!("ip:{ip}"),
        format!("user:{}", username.trim().to_ascii_lowercase()),
    ]
}

fn limit_for(key: &str) -> i64 {
    if key.starts_with("ip:") {
        IP_LIMIT
    } else {
        USER_LIMIT
    }
}

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// Seconds until a retry is allowed, or `None` while the caller is under budget.
pub async fn check(pool: &AnyPool, keys: &[String]) -> Result<Option<i64>, sqlx::Error> {
    let now = now_epoch();
    for key in keys {
        let row = sqlx::query_as::<_, (i64, i64)>(
            "SELECT CAST(failures AS BIGINT) AS failures, reset_at \
             FROM rust_login_throttle WHERE key = ? LIMIT 1",
        )
        .bind(key)
        .fetch_optional(pool)
        .await?;
        let Some((failures, reset_at)) = row else {
            continue;
        };
        if reset_at <= now {
            continue;
        }
        if failures >= limit_for(key) {
            return Ok(Some((reset_at - now).max(1)));
        }
    }
    Ok(None)
}

/// Atomically reserve one attempt for every key before the password is checked.
///
/// The increment and the budget decision happen in one statement per key, so
/// concurrent replicas can no longer all pass a separate `check()` and then
/// overshoot the limit. A successful login clears the reservation.
pub async fn reserve(
    pool: &AnyPool,
    postgres: bool,
    keys: &[String],
) -> Result<Option<i64>, sqlx::Error> {
    let now = now_epoch();
    let reset = now + WINDOW_SECONDS;
    let current = if postgres {
        "EXTRACT(EPOCH FROM NOW())::BIGINT"
    } else {
        "CAST(strftime('%s','now') AS INTEGER)"
    };
    let sql = format!(
        "INSERT INTO rust_login_throttle (key, failures, reset_at, updated_at)          VALUES (?, 1, ?, ?)          ON CONFLICT (key) DO UPDATE SET            failures = CASE WHEN rust_login_throttle.reset_at <= {current} THEN 1                            ELSE rust_login_throttle.failures + 1 END,            reset_at = CASE WHEN rust_login_throttle.reset_at <= {current} THEN ?                            ELSE rust_login_throttle.reset_at END,            updated_at = ?          RETURNING CAST(failures AS BIGINT) AS failures, reset_at"
    );
    let mut retry_after = None;
    for key in keys {
        let (failures, reset_at): (i64, i64) =
            sqlx::query_as::<_, (i64, i64)>(sqlx::AssertSqlSafe((sql.clone()).to_string()))
                .bind(key)
                .bind(reset)
                .bind(now)
                .bind(reset)
                .bind(now)
                .fetch_one(pool)
                .await?;
        if reset_at > now && failures > limit_for(key) {
            retry_after = Some((reset_at - now).max(1));
        }
    }
    sqlx::query("DELETE FROM rust_login_throttle WHERE reset_at <= ?")
        .bind(now - WINDOW_SECONDS)
        .execute(pool)
        .await?;
    Ok(retry_after)
}

/// Count one failure, starting a new window when the previous one expired.
pub async fn record_failure(
    pool: &AnyPool,
    postgres: bool,
    keys: &[String],
) -> Result<(), sqlx::Error> {
    let now = now_epoch();
    let reset = now + WINDOW_SECONDS;
    // Dialect-specific clock expression for the conflict update.
    let current = if postgres {
        "EXTRACT(EPOCH FROM NOW())::BIGINT"
    } else {
        "CAST(strftime('%s','now') AS INTEGER)"
    };
    let sql = format!(
        "INSERT INTO rust_login_throttle (key, failures, reset_at, updated_at) \
         VALUES (?, 1, ?, ?) \
         ON CONFLICT (key) DO UPDATE SET \
           failures = CASE WHEN rust_login_throttle.reset_at <= {current} THEN 1 \
                           ELSE rust_login_throttle.failures + 1 END, \
           reset_at = CASE WHEN rust_login_throttle.reset_at <= {current} THEN ? \
                           ELSE rust_login_throttle.reset_at END, \
           updated_at = ?"
    );
    for key in keys {
        sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
            .bind(key)
            .bind(reset)
            .bind(now)
            .bind(reset)
            .bind(now)
            .execute(pool)
            .await?;
    }
    // Bound table growth without paying a scan on every request.
    sqlx::query("DELETE FROM rust_login_throttle WHERE reset_at <= ?")
        .bind(now - WINDOW_SECONDS)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn clear(pool: &AnyPool, keys: &[String]) -> Result<(), sqlx::Error> {
    for key in keys {
        sqlx::query("DELETE FROM rust_login_throttle WHERE key = ?")
            .bind(key)
            .execute(pool)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn pool() -> AnyPool {
        sqlx::any::install_default_drivers();
        let path =
            std::env::temp_dir().join(format!("rust-throttle-{}.sqlite3", uuid::Uuid::new_v4()));
        std::fs::File::create(&path).unwrap();
        let pool = AnyPool::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE rust_login_throttle (key VARCHAR(200) PRIMARY KEY, failures INTEGER NOT NULL DEFAULT 0, reset_at BIGINT NOT NULL, updated_at BIGINT NOT NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    #[tokio::test]
    async fn blocks_after_the_user_limit_and_clears_on_success() {
        let pool = pool().await;
        let keys = keys("127.0.0.1", "Alice@Example.com");
        for _ in 0..USER_LIMIT {
            record_failure(&pool, false, &keys).await.unwrap();
        }
        assert!(check(&pool, &keys).await.unwrap().is_some());
        clear(&pool, &keys).await.unwrap();
        assert_eq!(check(&pool, &keys).await.unwrap(), None);
    }

    #[tokio::test]
    async fn reserve_is_atomic_and_stops_at_the_limit() {
        let pool = pool().await;
        let keys = keys("127.0.0.1", "alice");
        let mut allowed = 0;
        let mut blocked = 0;
        for _ in 0..(USER_LIMIT + 5) {
            let result = reserve(&pool, false, &keys).await.unwrap();
            if result.is_some() {
                blocked += 1;
            } else {
                allowed += 1;
            }
        }
        assert!(allowed <= USER_LIMIT, "allowed {allowed} attempts");
        assert!(blocked >= 5, "blocked only {blocked} attempts");
    }

    #[tokio::test]
    async fn the_window_restarts_after_expiry() {
        let pool = pool().await;
        let keys = vec!["user:alice".to_string()];
        sqlx::query(
            "INSERT INTO rust_login_throttle (key, failures, reset_at, updated_at) VALUES ('user:alice', 99, 0, 0)",
        )
        .execute(&pool)
        .await
        .unwrap();
        record_failure(&pool, false, &keys).await.unwrap();
        assert_eq!(check(&pool, &keys).await.unwrap(), None);
        let row: (i64,) =
            sqlx::query_as("SELECT failures FROM rust_login_throttle WHERE key = 'user:alice'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(row.0, 1);
    }
}
