//! Queue a workflow run from a non-console trigger.
//!
//! Console, webhook and schedule triggers must produce the same task and
//! `core_workflowrun` rows, otherwise the worker would see a different
//! contract depending on where the run came from. This module owns that
//! insert and the replay check keyed by the tenant-scoped idempotency key.

use axum::http::StatusCode;
use chrono::{SecondsFormat, Utc};
use serde_json::{json, Value};
use sqlx::{AnyPool, Row};

use crate::proxy::AppState;

pub struct EnqueueOutcome {
    pub run_id: String,
    pub created: bool,
}

pub struct TriggerError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
}

impl TriggerError {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }
}

pub struct EnqueueRequest<'a> {
    pub workflow_id: &'a str,
    pub tenant_id: &'a str,
    pub project_id: &'a str,
    pub created_by_id: i64,
    pub input_data: Value,
    pub deadline_seconds: i64,
    pub idempotency_key: &'a str,
    pub trigger: &'a str,
    pub request_id: &'a str,
    pub user_agent: &'a str,
}

pub async fn enqueue_published_run(
    state: &AppState,
    pool: &AnyPool,
    request: EnqueueRequest<'_>,
) -> Result<EnqueueOutcome, TriggerError> {
    let EnqueueRequest {
        workflow_id,
        tenant_id,
        project_id,
        created_by_id,
        input_data,
        deadline_seconds,
        idempotency_key,
        trigger,
        request_id,
        user_agent,
    } = request;
    let postgres = crate::tenancy::is_postgres(state);
    let workflow = sqlx::query(
        "SELECT CAST(current_version AS INTEGER) AS current_version, \
         CAST(is_archived AS INTEGER) AS archived_int FROM core_workflowdefinition \
         WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ? \
         LIMIT 1",
    )
    .bind(workflow_id)
    .bind(tenant_id)
    .bind(project_id)
    .fetch_optional(pool)
    .await
    .map_err(|cause| TriggerError::new(StatusCode::SERVICE_UNAVAILABLE, "UNAVAILABLE", cause.to_string()))?
    .ok_or_else(|| {
        TriggerError::new(
            StatusCode::NOT_FOUND,
            "WORKFLOW_NOT_FOUND",
            "Workflow not found.",
        )
    })?;
    let current_version: i64 = workflow.try_get("current_version").unwrap_or(0);
    if current_version <= 0 || workflow.try_get::<i64, _>("archived_int").unwrap_or(0) != 0 {
        return Err(TriggerError::new(
            StatusCode::CONFLICT,
            "WORKFLOW_NOT_PUBLISHED",
            "Workflow must be published and not archived.",
        ));
    }
    let version_id = sqlx::query_scalar::<_, String>(
        "SELECT CAST(id AS TEXT) AS id FROM core_workflowversion \
         WHERE CAST(workflow_id AS TEXT) = ? AND version = ? LIMIT 1",
    )
    .bind(workflow_id)
    .bind(current_version)
    .fetch_optional(pool)
    .await
    .map_err(|cause| {
        TriggerError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            cause.to_string(),
        )
    })?
    .ok_or_else(|| {
        TriggerError::new(
            StatusCode::CONFLICT,
            "WORKFLOW_NOT_PUBLISHED",
            "The current workflow version is missing.",
        )
    })?;

    if let Ok(Some(existing_task)) = sqlx::query_scalar::<_, String>(
        "SELECT CAST(id AS TEXT) AS id FROM core_task \
         WHERE CAST(tenant_id AS TEXT) = ? AND idempotency_key = ? LIMIT 1",
    )
    .bind(tenant_id)
    .bind(idempotency_key)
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
            return Ok(EnqueueOutcome {
                run_id,
                created: false,
            });
        }
    }

    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false);
    let deadline_text = (Utc::now() + chrono::Duration::seconds(deadline_seconds))
        .to_rfc3339_opts(SecondsFormat::Micros, false);
    let task_id = uuid::Uuid::new_v4().to_string();
    let run_id = uuid::Uuid::new_v4().to_string();
    let task_payload = json!({
        "workflow_version_id": version_id,
        "input_data": input_data,
        "deadline_seconds": deadline_seconds,
        "trigger": trigger,
    });
    let mut transaction = pool.begin().await.map_err(|cause| {
        TriggerError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            cause.to_string(),
        )
    })?;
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
        .bind(tenant_id)
        .bind(project_id)
        .bind(created_by_id)
        .bind(task_payload.to_string())
        .bind(idempotency_key)
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .execute(&mut *transaction)
        .await
    {
        let _ = transaction.rollback().await;
        return Err(TriggerError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            cause.to_string(),
        ));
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
        return Err(TriggerError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            cause.to_string(),
        ));
    }
    if let Err(cause) = transaction.commit().await {
        return Err(TriggerError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            cause.to_string(),
        ));
    }
    let _ = crate::audit::record_event(
        pool,
        state.config.database_url.as_deref().unwrap_or(""),
        crate::audit::AuditEvent {
            tenant_id: Some(tenant_id),
            project_id: Some(project_id),
            event_type: "workflow.run.created",
            resource_type: "workflow_run",
            resource_id: &run_id,
            outcome: "success",
            actor_id: Some(created_by_id),
            request_id,
            remote_addr: None,
            user_agent,
            metadata: json!({
                "workflow_id": workflow_id,
                "task_id": task_id,
                "workflow_version_id": version_id,
                "trigger": trigger,
            }),
        },
    )
    .await;
    crate::workflow_logs::append(
        pool,
        &run_id,
        "info",
        &format!("Run queued by {}.", trigger),
        None,
        json!({"status": "queued", "trigger": trigger}),
    )
    .await;
    Ok(EnqueueOutcome {
        run_id,
        created: true,
    })
}
