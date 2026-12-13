//! Versioned Rust schema migrations.
//!
//! Startup must not infer database completeness from one business table. Every
//! migration is recorded with its checksum and execution status, existing
//! complete baselines are adopted without being replayed, and partially
//! provisioned databases fail closed instead of skipping missing tables.

use sha2::{Digest, Sha256};
use sqlx::{AnyPool, Row};
use std::time::Instant;

pub const BASELINE_VERSION: &str = "0004_platform_schema";
pub const MIGRATION_LEDGER: &str = "rust_schema_migrations";

#[derive(Clone, Copy)]
pub struct Migration<'a> {
    pub version: &'a str,
    pub sql: &'a str,
}

enum BaselineState {
    Complete,
    Absent,
    Partial(Vec<String>),
}

fn checksum(sql: &str) -> String {
    format!("{:x}", Sha256::digest(sql.as_bytes()))
}

/// Table names created by the baseline, read from its own DDL so adoption and
/// partial-state detection cannot drift from the migration file.
fn baseline_tables(sql: &str) -> Vec<String> {
    let mut tables = Vec::new();
    for line in sql.lines() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix("CREATE TABLE \"") else {
            continue;
        };
        let Some(end) = rest.find('"') else {
            continue;
        };
        let name = &rest[..end];
        if !name.is_empty() {
            tables.push(name.to_string());
        }
    }
    tables
}

async fn existing_tables(pool: &AnyPool, postgres: bool) -> Result<Vec<String>, String> {
    let sql = if postgres {
        "SELECT CAST(table_name AS TEXT) AS name FROM information_schema.tables WHERE table_schema = current_schema()"
    } else {
        "SELECT CAST(name AS TEXT) AS name FROM sqlite_master WHERE type = 'table'"
    };
    let rows = sqlx::query(sql)
        .fetch_all(pool)
        .await
        .map_err(|error| format!("failed to inspect existing schema: {error}"))?;
    let mut names = Vec::with_capacity(rows.len());
    for row in rows {
        if let Ok(name) = row.try_get::<String, _>("name") {
            names.push(name);
        }
    }
    Ok(names)
}

async fn baseline_state(
    pool: &AnyPool,
    postgres: bool,
    sql: &str,
) -> Result<BaselineState, String> {
    let expected = baseline_tables(sql);
    if expected.is_empty() {
        return Err("platform schema baseline defines no tables".into());
    }
    let existing = existing_tables(pool, postgres).await?;
    let present: Vec<&String> = expected
        .iter()
        .filter(|table| existing.iter().any(|name| name == *table))
        .collect();
    if present.is_empty() {
        return Ok(BaselineState::Absent);
    }
    if present.len() == expected.len() {
        return Ok(BaselineState::Complete);
    }
    let missing: Vec<String> = expected
        .iter()
        .filter(|table| !existing.iter().any(|name| name == *table))
        .take(12)
        .cloned()
        .collect();
    Ok(BaselineState::Partial(missing))
}

async fn record(
    transaction: &mut sqlx::Transaction<'_, sqlx::Any>,
    version: &str,
    checksum: &str,
    status: &str,
    execution_ms: i64,
) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO rust_schema_migrations (version, checksum, status, applied_at, execution_ms) \
         VALUES (?, ?, ?, CURRENT_TIMESTAMP, ?) \
         ON CONFLICT (version) DO UPDATE SET checksum = excluded.checksum, status = excluded.status, \
         applied_at = CURRENT_TIMESTAMP, execution_ms = excluded.execution_ms",
    )
    .bind(version)
    .bind(checksum)
    .bind(status)
    .bind(execution_ms)
    .execute(&mut **transaction)
    .await
    .map_err(|error| format!("failed to record schema migration {version}: {error}"))?;
    Ok(())
}

/// Apply pending migrations in order. A complete pre-ledger database adopts the
/// baseline as `adopted`; an empty database executes it as `applied`.
pub async fn apply(
    pool: &AnyPool,
    postgres: bool,
    migrations: &[Migration<'_>],
) -> Result<(), String> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS rust_schema_migrations (\
         version VARCHAR(64) PRIMARY KEY, \
         checksum VARCHAR(64) NOT NULL, \
         status VARCHAR(16) NOT NULL, \
         applied_at TIMESTAMP NOT NULL, \
         execution_ms BIGINT NOT NULL)",
    )
    .execute(pool)
    .await
    .map_err(|error| format!("failed to create schema migration ledger: {error}"))?;
    if postgres {
        // Postgres maps CHAR(n) to bpchar, which sqlx::Any cannot decode into
        // a Rust String. Normalise a ledger created by an older build so a
        // restart can read every checksum.
        sqlx::query(
            "ALTER TABLE rust_schema_migrations \
             ALTER COLUMN checksum TYPE VARCHAR(64)",
        )
        .execute(pool)
        .await
        .map_err(|error| format!("failed to normalise schema migration ledger: {error}"))?;
    }

    for migration in migrations {
        let digest = checksum(migration.sql);
        let existing = sqlx::query(
            "SELECT checksum, status FROM rust_schema_migrations WHERE version = ? LIMIT 1",
        )
        .bind(migration.version)
        .fetch_optional(pool)
        .await
        .map_err(|error| {
            format!(
                "failed to read schema migration {}: {error}",
                migration.version
            )
        })?;
        if let Some(row) = existing {
            let stored: String = row.try_get("checksum").unwrap_or_default();
            let status: String = row.try_get("status").unwrap_or_default();
            if stored != digest {
                return Err(format!(
                    "SCHEMA_MIGRATION_CHECKSUM_MISMATCH: {} was recorded with a different definition.",
                    migration.version
                ));
            }
            if status == "applied" || status == "adopted" {
                continue;
            }
        }

        let started = Instant::now();
        let mut transaction = pool
            .begin()
            .await
            .map_err(|error| format!("failed to start schema migration transaction: {error}"))?;
        if migration.version == BASELINE_VERSION {
            match baseline_state(pool, postgres, migration.sql).await? {
                BaselineState::Complete => {
                    record(
                        &mut transaction,
                        migration.version,
                        &digest,
                        "adopted",
                        started.elapsed().as_millis() as i64,
                    )
                    .await?;
                    transaction
                        .commit()
                        .await
                        .map_err(|error| format!("failed to adopt schema baseline: {error}"))?;
                    continue;
                }
                BaselineState::Absent => {}
                BaselineState::Partial(missing) => {
                    let _ = transaction.rollback().await;
                    return Err(format!(
                        "SCHEMA_BASELINE_PARTIAL: baseline tables are missing ({}). \
                         Refusing to skip or overwrite a partially initialized database.",
                        missing.join(", ")
                    ));
                }
            }
        }
        sqlx::raw_sql(sqlx::AssertSqlSafe(migration.sql.to_string()))
            .execute(&mut *transaction)
            .await
            .map_err(|error| {
                format!(
                    "failed to apply schema migration {}: {error}",
                    migration.version
                )
            })?;
        record(
            &mut transaction,
            migration.version,
            &digest,
            "applied",
            started.elapsed().as_millis() as i64,
        )
        .await?;
        transaction.commit().await.map_err(|error| {
            format!(
                "failed to commit schema migration {}: {error}",
                migration.version
            )
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: &str = "CREATE TABLE IF NOT EXISTS platform_users (id INTEGER PRIMARY KEY)";
    const BASELINE: &str =
        "CREATE TABLE \"core_tenant\" (id TEXT PRIMARY KEY);\nCREATE TABLE \"core_task\" (id TEXT PRIMARY KEY);";

    async fn pool() -> AnyPool {
        sqlx::any::install_default_drivers();
        let path = std::env::temp_dir().join(format!(
            "rust-schema-migrations-{}.sqlite3",
            uuid::Uuid::new_v4()
        ));
        std::fs::File::create(&path).unwrap();
        AnyPool::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap()
    }

    fn migrations() -> [Migration<'static>; 2] {
        [
            Migration {
                version: "0001_rust_sessions",
                sql: FIRST,
            },
            Migration {
                version: BASELINE_VERSION,
                sql: BASELINE,
            },
        ]
    }

    #[tokio::test]
    async fn applies_empty_database_and_is_idempotent() {
        let pool = pool().await;
        apply(&pool, false, &migrations()).await.unwrap();
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM core_task")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 0);
        apply(&pool, false, &migrations()).await.unwrap();
        let statuses: Vec<String> =
            sqlx::query_scalar("SELECT status FROM rust_schema_migrations ORDER BY version")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(statuses, vec!["applied".to_string(), "applied".to_string()]);
    }

    #[tokio::test]
    async fn adopts_a_complete_pre_ledger_database() {
        let pool = pool().await;
        for statement in [
            "CREATE TABLE platform_users (id INTEGER PRIMARY KEY)",
            "CREATE TABLE core_tenant (id TEXT PRIMARY KEY)",
            "CREATE TABLE core_task (id TEXT PRIMARY KEY)",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }
        apply(&pool, false, &migrations()).await.unwrap();
        let baseline_status: String = sqlx::query_scalar(
            "SELECT status FROM rust_schema_migrations WHERE version = '0004_platform_schema'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(baseline_status, "adopted");
    }

    #[tokio::test]
    async fn refuses_partial_baseline_instead_of_skipping_it() {
        let pool = pool().await;
        sqlx::query("CREATE TABLE core_tenant (id TEXT PRIMARY KEY)")
            .execute(&pool)
            .await
            .unwrap();
        let error = apply(&pool, false, &migrations()).await.unwrap_err();
        assert!(error.starts_with("SCHEMA_BASELINE_PARTIAL"), "{error}");
        assert!(error.contains("core_task"), "{error}");
        let baseline_recorded: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM rust_schema_migrations WHERE version = '0004_platform_schema'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(baseline_recorded, 0);
    }

    #[tokio::test]
    async fn rejects_checksum_drift() {
        let pool = pool().await;
        let original = migrations();
        apply(&pool, false, &original).await.unwrap();
        let changed = [
            original[0],
            Migration {
                version: BASELINE_VERSION,
                sql: "CREATE TABLE \"core_tenant\" (id TEXT PRIMARY KEY);",
            },
        ];
        let error = apply(&pool, false, &changed).await.unwrap_err();
        assert!(
            error.starts_with("SCHEMA_MIGRATION_CHECKSUM_MISMATCH"),
            "{error}"
        );
    }
}
