//! Inbound webhook triggers for published workflows.
//!
//! A webhook is a bearer capability: the raw token is shown once at creation
//! and only its SHA-256 digest is stored. Triggering a hook does not create a
//! login session; the run is attributed to the project editor who created the
//! hook, and that editor must still be a project editor at trigger time. Input
//! is an arbitrary JSON object, bounded in size, and the run goes through the
//! same queued task and `core_workflowrun` contract as a console-started run.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{SecondsFormat, Utc};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::Row;

use crate::proxy::AppState;

const MAX_INPUT_BYTES: usize = 64 * 1024;

fn error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({"detail": message.into(), "code": code})),
    )
        .into_response()
}

fn hash_token(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

fn new_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
}

async fn editor_workflow(
    state: &AppState,
    headers: &HeaderMap,
    tenant_id: &str,
    project_id: &str,
    workflow_id: &str,
) -> Result<(i64, crate::workflows::WorkflowRecord), Response> {
    // Kept separate so both creation and listing share the same permission
    // sequence: authenticated user, project editor, workflow in scope.
    let user = crate::billing_api::require_user(state, headers)
        .await
        .map_err(|response| response)?;
    let pool = state.identity_pool.as_ref().ok_or_else(|| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            "Database is unavailable.",
        )
    })?;
    if !crate::tenancy::project_editor(pool, tenant_id, project_id, user.id)
        .await
        .unwrap_or(false)
    {
        return Err(error(
            StatusCode::FORBIDDEN,
            "PROJECT_EDITOR_REQUIRED",
            "Project editor permission required.",
        ));
    }
    let record = crate::workflows::workflow_access(pool, state, workflow_id, user.id)
        .await
        .map_err(|cause| error(StatusCode::SERVICE_UNAVAILABLE, "UNAVAILABLE", cause))?
        .ok_or_else(|| {
            error(
                StatusCode::NOT_FOUND,
                "WORKFLOW_NOT_FOUND",
                "Workflow not found.",
            )
        })?;
    if record.tenant_id != tenant_id || record.project_id != project_id {
        return Err(error(
            StatusCode::NOT_FOUND,
            "WORKFLOW_NOT_FOUND",
            "Workflow not found.",
        ));
    }
    Ok((user.id, record))
}

/// `POST /api/v1/tenants/{t}/projects/{p}/workflows/{workflow_id}/webhooks/`
pub async fn create_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id, workflow_id)): Path<(String, String, String)>,
    Json(payload): Json<Value>,
) -> Response {
    let (user_id, workflow) =
        match editor_workflow(&state, &headers, &tenant_id, &project_id, &workflow_id).await {
            Ok(value) => value,
            Err(response) => return response,
        };
    let label = payload
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if label.chars().count() > 120 {
        return error(
            StatusCode::BAD_REQUEST,
            "WEBHOOK_LABEL_INVALID",
            "label must be at most 120 characters.",
        );
    }
    let Some(pool) = state.identity_pool.as_ref() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            "Database is unavailable.",
        );
    };
    let postgres = crate::tenancy::is_postgres(&state);
    let raw_token = new_token();
    let token_hash = hash_token(&raw_token);
    let id = uuid::Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false);
    let insert = if postgres {
        "INSERT INTO core_workflowwebhook \
         (id, workflow_id, tenant_id, project_id, token_hash, label, enabled, created_by_id, \
          created_at, updated_at, last_triggered_at) \
         VALUES (?, ?, ?, ?, ?, ?, 1, ?, ?::timestamptz, ?::timestamptz, NULL)"
    } else {
        "INSERT INTO core_workflowwebhook \
         (id, workflow_id, tenant_id, project_id, token_hash, label, enabled, created_by_id, \
          created_at, updated_at, last_triggered_at) \
         VALUES (?, ?, ?, ?, ?, ?, 1, ?, ?, ?, NULL)"
    };
    if let Err(cause) = sqlx::query(insert)
        .bind(&id)
        .bind(&workflow.id)
        .bind(&workflow.tenant_id)
        .bind(&workflow.project_id)
        .bind(&token_hash)
        .bind(label)
        .bind(user_id)
        .bind(&now)
        .bind(&now)
        .execute(pool)
        .await
    {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            cause.to_string(),
        );
    }
    let _ = crate::audit::record_event(
        pool,
        state.config.database_url.as_deref().unwrap_or(""),
        crate::audit::AuditEvent {
            tenant_id: Some(&workflow.tenant_id),
            project_id: Some(&workflow.project_id),
            event_type: "workflow.webhook.created",
            resource_type: "workflow_webhook",
            resource_id: &id,
            outcome: "success",
            actor_id: Some(user_id),
            request_id: header(&headers, "x-request-id"),
            remote_addr: None,
            user_agent: header(&headers, "user-agent"),
            metadata: json!({"workflow_id": workflow.id}),
        },
    )
    .await;
    (
        StatusCode::CREATED,
        Json(json!({
            "id": id,
            "label": label,
            "enabled": true,
            "path": format!("/api/v1/workflow-hooks/{raw_token}/"),
            "token": raw_token,
        })),
    )
        .into_response()
}

/// `GET /api/v1/tenants/{t}/projects/{p}/workflows/{workflow_id}/webhooks/`
pub async fn list_webhooks(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id, workflow_id)): Path<(String, String, String)>,
) -> Response {
    let (_, workflow) =
        match editor_workflow(&state, &headers, &tenant_id, &project_id, &workflow_id).await {
            Ok(value) => value,
            Err(response) => return response,
        };
    let Some(pool) = state.identity_pool.as_ref() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            "Database is unavailable.",
        );
    };
    let rows = match sqlx::query(
        "SELECT CAST(id AS TEXT) AS id, label, CAST(enabled AS INTEGER) AS enabled_int, \
         CAST(created_at AS TEXT) AS created_text, CAST(last_triggered_at AS TEXT) AS last_text \
         FROM core_workflowwebhook WHERE CAST(workflow_id AS TEXT) = ? \
         ORDER BY created_at DESC",
    )
    .bind(&workflow.id)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(cause) => {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "UNAVAILABLE",
                cause.to_string(),
            )
        }
    };
    Json(json!(rows
        .iter()
        .map(|row| json!({
            "id": row.try_get::<String, _>("id").unwrap_or_default(),
            "label": row.try_get::<String, _>("label").unwrap_or_default(),
            "enabled": row.try_get::<i64, _>("enabled_int").unwrap_or(0) != 0,
            "created_at": row.try_get::<Option<String>, _>("created_text").unwrap_or(None),
            "last_triggered_at": row.try_get::<Option<String>, _>("last_text").unwrap_or(None),
        }))
        .collect::<Vec<Value>>()))
    .into_response()
}

/// `DELETE /api/v1/workflow-webhooks/{webhook_id}/`
pub async fn revoke_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(webhook_id): Path<String>,
) -> Response {
    let user = match crate::billing_api::require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            "Database is unavailable.",
        );
    };
    let row = match sqlx::query(
        "SELECT CAST(tenant_id AS TEXT) AS tenant_id, CAST(project_id AS TEXT) AS project_id \
         FROM core_workflowwebhook WHERE CAST(id AS TEXT) = ? LIMIT 1",
    )
    .bind(&webhook_id)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => {
            return error(
                StatusCode::NOT_FOUND,
                "WEBHOOK_NOT_FOUND",
                "Webhook not found.",
            )
        }
        Err(cause) => {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "UNAVAILABLE",
                cause.to_string(),
            )
        }
    };
    let tenant_id: String = row.try_get("tenant_id").unwrap_or_default();
    let project_id: String = row.try_get("project_id").unwrap_or_default();
    if !crate::tenancy::project_editor(pool, &tenant_id, &project_id, user.id)
        .await
        .unwrap_or(false)
    {
        return error(
            StatusCode::FORBIDDEN,
            "PROJECT_EDITOR_REQUIRED",
            "Project editor permission required.",
        );
    }
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false);
    let postgres = crate::tenancy::is_postgres(&state);
    let sql = if postgres {
        "UPDATE core_workflowwebhook SET enabled = ?, updated_at = ?::timestamptz \
         WHERE CAST(id AS TEXT) = ?"
    } else {
        "UPDATE core_workflowwebhook SET enabled = ?, updated_at = ? \
         WHERE CAST(id AS TEXT) = ?"
    };
    if let Err(cause) = sqlx::query(sql)
        .bind(0_i64)
        .bind(&now)
        .bind(&webhook_id)
        .execute(pool)
        .await
    {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            cause.to_string(),
        );
    }
    Json(json!({"id": webhook_id, "enabled": false})).into_response()
}

/// `POST /api/v1/workflow-hooks/{token}/`
pub async fn trigger_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(token): Path<String>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_INPUT_BYTES {
        return error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "WEBHOOK_INPUT_TOO_LARGE",
            "Webhook input must be at most 64 KiB.",
        );
    }
    let Some(pool) = state.identity_pool.as_ref() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            "Database is unavailable.",
        );
    };
    let token_hash = hash_token(&token);
    let webhook = match sqlx::query(
        "SELECT CAST(id AS TEXT) AS id, CAST(workflow_id AS TEXT) AS workflow_id, \
         CAST(tenant_id AS TEXT) AS tenant_id, CAST(project_id AS TEXT) AS project_id, \
         created_by_id, CAST(enabled AS INTEGER) AS enabled_int \
         FROM core_workflowwebhook WHERE token_hash = ? LIMIT 1",
    )
    .bind(&token_hash)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => {
            return error(
                StatusCode::NOT_FOUND,
                "WEBHOOK_NOT_FOUND",
                "This webhook does not exist.",
            )
        }
        Err(cause) => {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "UNAVAILABLE",
                cause.to_string(),
            )
        }
    };
    if webhook.try_get::<i64, _>("enabled_int").unwrap_or(0) == 0 {
        return error(
            StatusCode::NOT_FOUND,
            "WEBHOOK_NOT_FOUND",
            "This webhook is disabled.",
        );
    }
    let webhook_id: String = webhook.try_get("id").unwrap_or_default();
    let workflow_id: String = webhook.try_get("workflow_id").unwrap_or_default();
    let tenant_id: String = webhook.try_get("tenant_id").unwrap_or_default();
    let project_id: String = webhook.try_get("project_id").unwrap_or_default();
    let created_by_id: i64 = webhook.try_get("created_by_id").unwrap_or(0);
    if !crate::tenancy::project_editor(pool, &tenant_id, &project_id, created_by_id)
        .await
        .unwrap_or(false)
    {
        return error(
            StatusCode::FORBIDDEN,
            "WEBHOOK_CREATOR_REVOKED",
            "The user who created this webhook no longer edits this project.",
        );
    }
    let workflow = match sqlx::query(
        "SELECT CAST(current_version AS INTEGER) AS current_version, \
         CAST(is_archived AS INTEGER) AS archived_int FROM core_workflowdefinition \
         WHERE CAST(id AS TEXT) = ? LIMIT 1",
    )
    .bind(&workflow_id)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => {
            return error(
                StatusCode::NOT_FOUND,
                "WORKFLOW_NOT_FOUND",
                "Workflow not found.",
            )
        }
        Err(cause) => {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "UNAVAILABLE",
                cause.to_string(),
            )
        }
    };
    let current_version: i64 = workflow.try_get("current_version").unwrap_or(0);
    if current_version <= 0 || workflow.try_get::<i64, _>("archived_int").unwrap_or(0) != 0 {
        return error(
            StatusCode::CONFLICT,
            "WORKFLOW_NOT_PUBLISHED",
            "Workflow must be published and not archived.",
        );
    }
    let version_id = match sqlx::query_scalar::<_, String>(
        "SELECT CAST(id AS TEXT) AS id FROM core_workflowversion \
         WHERE CAST(workflow_id AS TEXT) = ? AND version = ? LIMIT 1",
    )
    .bind(&workflow_id)
    .bind(current_version)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(id)) => id,
        Ok(None) => {
            return error(
                StatusCode::CONFLICT,
                "WORKFLOW_NOT_PUBLISHED",
                "The current workflow version is missing.",
            )
        }
        Err(cause) => {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "UNAVAILABLE",
                cause.to_string(),
            )
        }
    };
    let input_data: Value = if body.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&body) {
            Ok(value @ Value::Object(_)) => value,
            _ => {
                return error(
                    StatusCode::BAD_REQUEST,
                    "WEBHOOK_INPUT_INVALID",
                    "Webhook input must be a JSON object.",
                )
            }
        }
    };
    let supplied_key = header(&headers, "idempotency-key").trim();
    let idempotency_key = if supplied_key.is_empty() {
        format!("webhook:{webhook_id}:{}", uuid::Uuid::new_v4().simple())
    } else {
        format!("webhook:{webhook_id}:{supplied_key}")
    };
    if idempotency_key.chars().count() > 128 {
        return error(
            StatusCode::BAD_REQUEST,
            "IDEMPOTENCY_KEY_INVALID",
            "Idempotency-Key must be at most 80 characters.",
        );
    }
    let postgres = crate::tenancy::is_postgres(&state);
    if let Ok(Some(existing_task)) = sqlx::query_scalar::<_, String>(
        "SELECT CAST(id AS TEXT) AS id FROM core_task \
         WHERE CAST(tenant_id AS TEXT) = ? AND idempotency_key = ? LIMIT 1",
    )
    .bind(&tenant_id)
    .bind(&idempotency_key)
    .fetch_optional(pool)
    .await
    {
        if let Ok(Some(run_id)) = sqlx::query_scalar::<_, String>(
            "SELECT CAST(id AS TEXT) AS id FROM core_workflowrun \
             WHERE CAST(task_id AS TEXT) = ? LIMIT 1",
        )
        .bind(&existing_task)
        .fetch_optional(pool)
        .await
        {
            return (
                StatusCode::OK,
                Json(json!({"run_id": run_id, "webhook_id": webhook_id, "reused": true})),
            )
                .into_response();
        }
    }
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false);
    let deadline_text = (Utc::now() + chrono::Duration::seconds(86400))
        .to_rfc3339_opts(SecondsFormat::Micros, false);
    let task_id = uuid::Uuid::new_v4().to_string();
    let run_id = uuid::Uuid::new_v4().to_string();
    let task_payload = json!({
        "workflow_version_id": version_id,
        "input_data": input_data,
        "deadline_seconds": 86400,
        "trigger": "webhook",
        "webhook_id": webhook_id,
    });
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(cause) => {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "UNAVAILABLE",
                cause.to_string(),
            )
        }
    };
    let task_insert = if postgres {
        "INSERT INTO core_task (id, tenant_id, project_id, created_by_id, task_type, payload, \
         status, idempotency_key, attempts, max_attempts, available_at, created_at, updated_at) \
         VALUES (?, ?, ?, ?, 'workflow.run', ?, 'queued', ?, 0, 3, \
         ?::timestamptz, ?::timestamptz, ?::timestamptz)"
    } else {
        "INSERT INTO core_task (id, tenant_id, project_id, created_by_id, task_type, payload, \
         status, idempotency_key, attempts, max_attempts, available_at, created_at, updated_at) \
         VALUES (?, ?, ?, ?, 'workflow.run', ?, 'queued', ?, 0, 3, ?, ?, ?)"
    };
    if let Err(cause) = sqlx::query(task_insert)
        .bind(&task_id)
        .bind(&tenant_id)
        .bind(&project_id)
        .bind(created_by_id)
        .bind(task_payload.to_string())
        .bind(&idempotency_key)
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .execute(&mut *transaction)
        .await
    {
        let _ = transaction.rollback().await;
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            cause.to_string(),
        );
    }
    let run_insert = if postgres {
        "INSERT INTO core_workflowrun (id, task_id, workflow_version_id, input_data, state, \
         deadline_at, created_at) VALUES (?, ?, ?, ?, ?, ?::timestamptz, ?::timestamptz)"
    } else {
        "INSERT INTO core_workflowrun (id, task_id, workflow_version_id, input_data, state, \
         deadline_at, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)"
    };
    if let Err(cause) = sqlx::query(run_insert)
        .bind(&run_id)
        .bind(&task_id)
        .bind(&version_id)
        .bind(input_data.to_string())
        .bind(json!({"input": input_data}).to_string())
        .bind(&deadline_text)
        .bind(&now)
        .execute(&mut *transaction)
        .await
    {
        let _ = transaction.rollback().await;
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            cause.to_string(),
        );
    }
    let touched = if postgres {
        "UPDATE core_workflowwebhook SET last_triggered_at = ?::timestamptz, updated_at = ?::timestamptz \
         WHERE CAST(id AS TEXT) = ?"
    } else {
        "UPDATE core_workflowwebhook SET last_triggered_at = ?, updated_at = ? \
         WHERE CAST(id AS TEXT) = ?"
    };
    if let Err(cause) = sqlx::query(touched)
        .bind(&now)
        .bind(&now)
        .bind(&webhook_id)
        .execute(&mut *transaction)
        .await
    {
        let _ = transaction.rollback().await;
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            cause.to_string(),
        );
    }
    if let Err(cause) = transaction.commit().await {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            cause.to_string(),
        );
    }
    let _ = crate::audit::record_event(
        pool,
        state.config.database_url.as_deref().unwrap_or(""),
        crate::audit::AuditEvent {
            tenant_id: Some(&tenant_id),
            project_id: Some(&project_id),
            event_type: "workflow.run.created",
            resource_type: "workflow_run",
            resource_id: &run_id,
            outcome: "success",
            actor_id: Some(created_by_id),
            request_id: header(&headers, "x-request-id"),
            remote_addr: None,
            user_agent: header(&headers, "user-agent"),
            metadata: json!({
                "workflow_id": workflow_id,
                "task_id": task_id,
                "workflow_version_id": version_id,
                "trigger": "webhook",
                "webhook_id": webhook_id,
            }),
        },
    )
    .await;
    (
        StatusCode::ACCEPTED,
        Json(json!({"run_id": run_id, "webhook_id": webhook_id, "status": "queued"})),
    )
        .into_response()
}
