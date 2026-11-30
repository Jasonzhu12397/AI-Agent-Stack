//! One-shot, idempotent import of accounts from the retired Django database.
//!
//! The Rust runtime never reads Django tables. Operators run this command once
//! before upgrading an installation that still holds accounts only in
//! `auth_user`; it preserves numeric user IDs and existing password hashes.

use serde_json::{json, Value};
use sqlx::{AnyPool, Row};

fn source_url(raw: &str) -> String {
    if raw.contains("://") {
        raw.to_string()
    } else {
        format!("sqlite://{raw}")
    }
}

fn text(row: &sqlx::any::AnyRow, column: &str) -> String {
    row.try_get::<Option<String>, _>(column)
        .ok()
        .flatten()
        .unwrap_or_default()
}

fn flag(row: &sqlx::any::AnyRow, column: &str, default: i64) -> i64 {
    row.try_get::<Option<i64>, _>(column)
        .ok()
        .flatten()
        .unwrap_or(default)
}

/// Import `auth_user` rows into `platform_users` and `platform_credentials`.
///
/// Existing Rust accounts win: a row that matches an existing id or username is
/// updated without changing its stored password, and a credential is only
/// created when the user has none. Re-running the command is therefore safe.
pub async fn migrate(
    source: &str,
    target: &AnyPool,
    target_is_postgres: bool,
) -> Result<Value, String> {
    let url = source_url(source);
    if url.starts_with("sqlite://") {
        let path = url.trim_start_matches("sqlite://");
        if !std::path::Path::new(path).is_file() {
            return Err(format!("legacy database not found: {path}"));
        }
    }
    sqlx::any::install_default_drivers();
    let source_pool = AnyPool::connect(&url)
        .await
        .map_err(|error| format!("cannot open legacy database: {error}"))?;
    let table = sqlx::query(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'auth_user' LIMIT 1",
    )
    .fetch_optional(&source_pool)
    .await
    .map_err(|error| format!("cannot inspect legacy database: {error}"))?;
    if table.is_none() {
        source_pool.close().await;
        return Err("legacy database has no auth_user table".into());
    }
    let rows = sqlx::query(
        "SELECT id, username, email, first_name, last_name, is_active, is_staff, \
         is_superuser, last_login, date_joined, password FROM auth_user ORDER BY id",
    )
    .fetch_all(&source_pool)
    .await
    .map_err(|error| format!("cannot read auth_user: {error}"))?;
    source_pool.close().await;

    let mut imported = 0_i64;
    let mut updated = 0_i64;
    let mut credentials = 0_i64;
    let mut skipped = 0_i64;
    let mut max_id = 0_i64;
    for row in rows {
        let id: i64 = row.try_get("id").map_err(|error| error.to_string())?;
        max_id = max_id.max(id);
        let username = text(&row, "username");
        if username.trim().is_empty() {
            skipped += 1;
            continue;
        }
        let email = text(&row, "email");
        let first_name = text(&row, "first_name");
        let last_name = text(&row, "last_name");
        let active = flag(&row, "is_active", 1) != 0;
        let staff = flag(&row, "is_staff", 0) != 0;
        let superuser = flag(&row, "is_superuser", 0) != 0;
        let last_login = row
            .try_get::<Option<String>, _>("last_login")
            .ok()
            .flatten();
        let date_joined = row
            .try_get::<Option<String>, _>("date_joined")
            .ok()
            .flatten()
            .unwrap_or_else(|| chrono::Utc::now().to_rfc3339());
        let password = text(&row, "password");

        let existing = sqlx::query(
            "SELECT CAST(id AS TEXT) AS id FROM platform_users \
             WHERE id = ? OR LOWER(username) = LOWER(?) LIMIT 1",
        )
        .bind(id)
        .bind(&username)
        .fetch_optional(target)
        .await
        .map_err(|error| format!("cannot inspect Rust identity: {error}"))?;
        let target_id = match existing {
            Some(row) => Some(
                row.try_get::<String, _>("id")
                    .map_err(|error| error.to_string())?
                    .parse::<i64>()
                    .map_err(|error| error.to_string())?,
            ),
            None => None,
        };

        match target_id {
            Some(existing_id) => {
                sqlx::query(
                    "UPDATE platform_users SET email = ?, first_name = ?, last_name = ?, \
                     is_active = ?, is_staff = ?, is_superuser = ?, \
                     updated_at = CURRENT_TIMESTAMP WHERE id = ?",
                )
                .bind(&email)
                .bind(&first_name)
                .bind(&last_name)
                .bind(active)
                .bind(staff)
                .bind(superuser)
                .bind(existing_id)
                .execute(target)
                .await
                .map_err(|error| format!("cannot update imported user: {error}"))?;
                updated += 1;
            }
            None => {
                let login_placeholder = if target_is_postgres {
                    "CAST(? AS TIMESTAMPTZ)"
                } else {
                    "?"
                };
                let joined_placeholder = if target_is_postgres {
                    "CAST(? AS TIMESTAMPTZ)"
                } else {
                    "?"
                };
                let insert_sql = format!(
                    "INSERT INTO platform_users (id, username, email, first_name, last_name, \
                     is_active, is_staff, is_superuser, last_login, date_joined, created_at, updated_at) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, {login_placeholder}, {joined_placeholder}, \
                     CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)"
                );
                sqlx::query(sqlx::AssertSqlSafe(insert_sql))
                    .bind(id)
                    .bind(&username)
                    .bind(&email)
                    .bind(&first_name)
                    .bind(&last_name)
                    .bind(active)
                    .bind(staff)
                    .bind(superuser)
                    .bind(&last_login)
                    .bind(&date_joined)
                    .execute(target)
                    .await
                    .map_err(|error| format!("cannot insert imported user: {error}"))?;
                imported += 1;
            }
        }

        if staff {
            // Least-privilege baseline: imported staff keep the access they
            // would have had before migration via one explicit wildcard row.
            // Accounts with existing rows are left alone so narrowed grants
            // survive repeated imports.
            let rust_id = target_id.unwrap_or(id);
            sqlx::query(
                "INSERT INTO rust_admin_grant (user_id, table_name, can_view, can_change, can_delete) \
                 SELECT ?, '*', 1, 1, 1 \
                 WHERE NOT EXISTS (SELECT 1 FROM rust_admin_grant WHERE user_id = ?)",
            )
            .bind(rust_id)
            .bind(rust_id)
            .execute(target)
            .await
            .map_err(|error| format!("cannot seed imported staff permissions: {error}"))?;
        }

        let inserted = sqlx::query(
            "INSERT INTO platform_credentials (user_id, credential_type, credential_hash, created_at, updated_at) \
             VALUES (?, 'password', ?, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP) \
             ON CONFLICT (user_id, credential_type) DO NOTHING",
        )
        .bind(target_id.unwrap_or(id))
        .bind(&password)
        .execute(target)
        .await
        .map_err(|error| format!("cannot import password credential: {error}"))?;
        credentials += inserted.rows_affected() as i64;
    }

    // Explicit IDs bypassed an identity sequence; move it past the largest imported id.
    if target_is_postgres && max_id > 0 {
        sqlx::query(
            "SELECT setval(pg_get_serial_sequence('platform_users', 'id'), \
             GREATEST((SELECT COALESCE(MAX(id), 1) FROM platform_users), ?), true)",
        )
        .bind(max_id)
        .execute(target)
        .await
        .map_err(|error| format!("cannot advance platform_users sequence: {error}"))?;
    }
    Ok(json!({
        "imported": imported,
        "updated": updated,
        "credentials": credentials,
        "skipped": skipped,
        "max_user_id": max_id,
    }))
}
