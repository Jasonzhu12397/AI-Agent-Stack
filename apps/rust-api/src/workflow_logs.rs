//! Append-only run logs for the live execution timeline.
//!
//! Logs are intentionally tiny records: the run row and step rows remain the
//! source of truth, while these entries explain *when* something happened.
//! The worker writes them after each state transition, so a polling client can
//! follow a run without re-reading the whole definition or every step output.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{SecondsFormat, Utc};
use serde_json::{json, Value};
use sqlx::{AnyPool, Row};

use crate::proxy::AppState;

const MAX_LOGS: i64 = 500;

pub async fn append(
    pool: &AnyPool,
    run_id: &str,
    level: &str,
    message: &str,
    node_id: Option<&str>,
    metadata: Value,
) {
    let id = uuid::Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false);
    let _ = sqlx::query(
        "INSERT INTO core_workflowrunlog \
         (id, workflow_run_id, level, message, node_id, metadata, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(run_id)
    .bind(level)
    .bind(message)
    .bind(node_id)
    .bind(metadata.to_string())
    .bind(&now)
    .execute(pool)
    .await;
}

async fn run_workflow_id(pool: &AnyPool, run_id: &str) -> Result<Option<String>, String> {
    sqlx::query_scalar::<_, String>(
        "SELECT CAST(v.workflow_id AS TEXT) AS workflow_id \
         FROM core_workflowrun r JOIN core_workflowversion v ON v.id = r.workflow_version_id \
         WHERE CAST(r.id AS TEXT) = ? LIMIT 1",
    )
    .bind(run_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| error.to_string())
}

/// `GET /api/v1/workflow-runs/{run_id}/logs/?after=...`
///
/// `after` is an ISO timestamp; when present only newer entries are returned,
/// which keeps polling cheap for long runs. The response is oldest-first.
pub async fn list_logs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match crate::billing_api::require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let workflow_id = match run_workflow_id(pool, &run_id).await {
        Ok(Some(id)) => id,
        Ok(None) => return not_found(),
        Err(error) => return database_error(error),
    };
    let allowed = match crate::workflows::workflow_access(pool, &state, &workflow_id, user.id).await
    {
        Ok(Some(record)) => {
            crate::tenancy::project_access(pool, &record.tenant_id, &record.project_id, user.id)
                .await
                .unwrap_or(false)
        }
        _ => false,
    };
    if !allowed {
        return not_found();
    }
    let after = query
        .get("after")
        .filter(|value| !value.trim().is_empty())
        .cloned()
        .unwrap_or_else(|| "1970-01-01 00:00:00".to_string());
    let rows = if crate::tenancy::is_postgres(&state) {
        sqlx::query(
            "SELECT CAST(id AS TEXT) AS id, level, message, node_id, \
             CAST(metadata AS TEXT) AS metadata_text, CAST(created_at AS TEXT) AS created_text \
             FROM core_workflowrunlog WHERE CAST(workflow_run_id AS TEXT) = ? \
             AND created_at > ?::timestamp ORDER BY created_at ASC LIMIT ?",
        )
        .bind(&run_id)
        .bind(&after)
        .bind(MAX_LOGS)
        .fetch_all(pool)
        .await
    } else {
        sqlx::query(
            "SELECT CAST(id AS TEXT) AS id, level, message, node_id, \
             CAST(metadata AS TEXT) AS metadata_text, CAST(created_at AS TEXT) AS created_text \
             FROM core_workflowrunlog WHERE CAST(workflow_run_id AS TEXT) = ? \
             AND created_at > ? ORDER BY created_at ASC LIMIT ?",
        )
        .bind(&run_id)
        .bind(&after)
        .bind(MAX_LOGS)
        .fetch_all(pool)
        .await
    };
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => return database_error(error.to_string()),
    };
    Json(json!({
        "logs": rows.iter().map(|row| json!({
            "id": row.try_get::<String, _>("id").unwrap_or_default(),
            "level": row.try_get::<String, _>("level").unwrap_or_else(|_| "info".into()),
            "message": row.try_get::<String, _>("message").unwrap_or_default(),
            "node_id": row.try_get::<Option<String>, _>("node_id").unwrap_or(None),
            "metadata": row.try_get::<Option<String>, _>("metadata_text").ok().flatten()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .unwrap_or_else(|| json!({})),
            "created_at": row.try_get::<Option<String>, _>("created_text").ok().flatten(),
        })).collect::<Vec<Value>>(),
        "count": rows.len(),
    }))
    .into_response()
}

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"detail": "The service is temporarily unavailable."})),
    )
        .into_response()
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, Json(json!({"detail": "Not found."}))).into_response()
}

fn database_error(error: String) -> Response {
    tracing::error!(%error, "workflow log query failed");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({"detail": "Unable to read workflow logs."})),
    )
        .into_response()
}
