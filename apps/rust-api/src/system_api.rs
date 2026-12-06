#![allow(clippy::result_large_err)]

//! Runtime facts for the backend console.
//!
//! Everything here is read from the running process or its database. The
//! console must not claim a route, schema version or database state that the
//! process has not actually reached.

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use sqlx::Row;

use crate::proxy::AppState;

pub async fn overview(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = crate::billing_api::require_user(&state, &headers).await {
        return response;
    }
    let dialect = state
        .config
        .database_url
        .as_deref()
        .map(crate::tenancy::dialect_name)
        .unwrap_or("none")
        .to_string();
    let mut database = "unavailable";
    let mut migrations = Vec::new();
    if let Some(pool) = state.identity_pool.as_ref() {
        if sqlx::query("SELECT 1").fetch_optional(pool).await.is_ok() {
            database = "ok";
        }
        let sql = "SELECT version, status, CAST(applied_at AS TEXT) AS applied_at FROM rust_schema_migrations ORDER BY version";
        if let Ok(rows) = sqlx::query(sqlx::AssertSqlSafe(sql.to_string()))
            .fetch_all(pool)
            .await
        {
            migrations = rows
                .iter()
                .map(|row| {
                    json!({
                        "version": row.try_get::<String, _>("version").unwrap_or_default(),
                        "status": row.try_get::<String, _>("status").unwrap_or_default(),
                        "applied_at": row.try_get::<String, _>("applied_at").unwrap_or_default(),
                    })
                })
                .collect();
        }
    }
    let pending = migrations
        .iter()
        .filter(|item| item["status"].as_str() != Some("success"))
        .count();
    Json(json!({
        "service": "rust-api",
        "version": env!("CARGO_PKG_VERSION"),
        "database": database,
        "database_dialect": dialect,
        "migration_count": migrations.len(),
        "pending_migrations": pending,
        "latest_migration": migrations.last().cloned(),
        "migrations": migrations,
        "websocket": true,
        "server_sent_events": true,
        "mcp_protocol": crate::mcp_api::PROTOCOL_VERSION,
        "key_custody": {
            "source": state.config.platform_key_source(),
            "configured": state.config.platform_secret_key.is_some(),
            "kms_rotation": if state.config.platform_key_source() == "kms" { "online-kek" } else { "not-applicable" },
        },
    }))
    .into_response()
}
