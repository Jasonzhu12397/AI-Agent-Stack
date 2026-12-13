//! UTC cron schedules for published workflows.
//!
//! A schedule stores the same JSON input a console run would submit. The
//! worker claims a due row with a compare-and-swap on `next_run_at`, computes
//! the following minute, and only then enqueues through the shared trigger
//! path. That means two replicas cannot enqueue the same occurrence, and a
//! retry uses `schedule:{id}:{due}` as the tenant-scoped idempotency key.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{json, Value};
use sqlx::Row;

use crate::cron_schedule::CronSchedule;
use crate::proxy::AppState;

const MAX_INPUT_BYTES: usize = 64 * 1024;
const SQL_TIME: &str = "%Y-%m-%d %H:%M:%S";

fn error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({"detail": message.into(), "code": code})),
    )
        .into_response()
}

fn sql_time(at: DateTime<Utc>) -> String {
    at.format(SQL_TIME).to_string()
}

fn parse_sql_time(value: &str) -> Option<DateTime<Utc>> {
    use chrono::{NaiveDateTime, TimeZone};
    NaiveDateTime::parse_from_str(value.trim(), SQL_TIME)
        .ok()
        .map(|naive| Utc.from_utc_datetime(&naive))
}

fn api_time(value: Option<String>) -> Option<String> {
    let text = value?;
    let parsed = parse_sql_time(&text).or_else(|| {
        DateTime::parse_from_rfc3339(&text)
            .ok()
            .map(|at| at.with_timezone(&Utc))
    });
    Some(
        parsed
            .map(|at| at.to_rfc3339_opts(SecondsFormat::Secs, true))
            .unwrap_or(text),
    )
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
}

#[allow(clippy::result_large_err)]
// axum handlers return Response directly; boxing would add an allocation to every error path.
async fn editor_workflow(
    state: &AppState,
    headers: &HeaderMap,
    tenant_id: &str,
    project_id: &str,
    workflow_id: &str,
) -> Result<(i64, crate::workflows::WorkflowRecord), Response> {
    let user = crate::billing_api::require_user(state, headers).await?;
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

#[allow(clippy::result_large_err)]
// axum handlers return Response directly; boxing would add an allocation to every error path.
async fn list_scope(
    state: &AppState,
    headers: &HeaderMap,
    tenant_id: &str,
    project_id: &str,
    workflow_id: &str,
) -> Result<crate::workflows::WorkflowRecord, Response> {
    let user = crate::billing_api::require_user(state, headers).await?;
    let pool = state.identity_pool.as_ref().ok_or_else(|| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            "Database is unavailable.",
        )
    })?;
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
    Ok(record)
}

/// `GET /api/v1/tenants/{t}/projects/{p}/workflows/{workflow_id}/schedules/`
pub async fn list_schedules(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id, workflow_id)): Path<(String, String, String)>,
) -> Response {
    let workflow = match list_scope(&state, &headers, &tenant_id, &project_id, &workflow_id).await {
        Ok(workflow) => workflow,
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
        "SELECT CAST(id AS TEXT) AS id, cron, CAST(input_data AS TEXT) AS input_text, \
         CAST(enabled AS INTEGER) AS enabled_int, CAST(next_run_at AS TEXT) AS next_text, \
         CAST(last_run_at AS TEXT) AS last_text, CAST(created_at AS TEXT) AS created_text \
         FROM core_workflowschedule WHERE CAST(workflow_id AS TEXT) = ? \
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
            "cron": row.try_get::<String, _>("cron").unwrap_or_default(),
            "input": row.try_get::<String, _>("input_text").ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .unwrap_or_else(|| json!({})),
            "enabled": row.try_get::<i64, _>("enabled_int").unwrap_or(0) != 0,
            "next_run_at": api_time(row.try_get::<Option<String>, _>("next_text").unwrap_or(None)),
            "last_run_at": api_time(row.try_get::<Option<String>, _>("last_text").unwrap_or(None)),
            "created_at": api_time(row.try_get::<Option<String>, _>("created_text").unwrap_or(None)),
        }))
        .collect::<Vec<Value>>()))
    .into_response()
}

/// `POST /api/v1/tenants/{t}/projects/{p}/workflows/{workflow_id}/schedules/`
pub async fn create_schedule(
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
    if workflow.current_version <= 0 || workflow.is_archived {
        return error(
            StatusCode::CONFLICT,
            "WORKFLOW_NOT_PUBLISHED",
            "Workflow must be published and not archived.",
        );
    }
    let expression = payload
        .get("cron")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let cron = match CronSchedule::parse(&expression) {
        Ok(cron) => cron,
        Err(message) => return error(StatusCode::BAD_REQUEST, "CRON_INVALID", message),
    };
    let input = payload.get("input").cloned().unwrap_or_else(|| json!({}));
    if !input.is_object() || input.to_string().len() > MAX_INPUT_BYTES {
        return error(
            StatusCode::BAD_REQUEST,
            "SCHEDULE_INPUT_INVALID",
            "input must be a JSON object no larger than 64 KiB.",
        );
    }
    let enabled = payload
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let now = Utc::now();
    let next = match cron.next_after(now) {
        Some(next) => next,
        None => {
            return error(
                StatusCode::BAD_REQUEST,
                "CRON_INVALID",
                "cron has no occurrence in the next year.",
            )
        }
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            "Database is unavailable.",
        );
    };
    let id = uuid::Uuid::new_v4().to_string();
    let now_text = now.to_rfc3339_opts(SecondsFormat::Micros, false);
    // All four time columns are plain TIMESTAMP in UTC; bind text rather than
    // cast to timestamptz so a session TimeZone cannot shift the occurrence.
    let insert = "INSERT INTO core_workflowschedule \
         (id, workflow_id, tenant_id, project_id, cron, input_data, enabled, created_by_id, \
          next_run_at, last_run_at, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, ?, ?)";
    let enabled_value = if enabled { 1_i64 } else { 0_i64 };
    if let Err(cause) = sqlx::query(insert)
        .bind(&id)
        .bind(&workflow.id)
        .bind(&workflow.tenant_id)
        .bind(&workflow.project_id)
        .bind(&expression)
        .bind(input.to_string())
        .bind(enabled_value)
        .bind(user_id)
        .bind(sql_time(next))
        .bind(&now_text)
        .bind(&now_text)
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
            event_type: "workflow.schedule.created",
            resource_type: "workflow_schedule",
            resource_id: &id,
            outcome: "success",
            actor_id: Some(user_id),
            request_id: header(&headers, "x-request-id"),
            remote_addr: None,
            user_agent: header(&headers, "user-agent"),
            metadata: json!({"workflow_id": workflow.id, "cron": expression}),
        },
    )
    .await;
    (
        StatusCode::CREATED,
        Json(json!({
            "id": id,
            "cron": expression,
            "enabled": enabled,
            "next_run_at": next.to_rfc3339_opts(SecondsFormat::Secs, true),
            "timezone": "UTC",
        })),
    )
        .into_response()
}

/// `DELETE /api/v1/workflow-schedules/{schedule_id}/`
pub async fn delete_schedule(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(schedule_id): Path<String>,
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
         FROM core_workflowschedule WHERE CAST(id AS TEXT) = ? LIMIT 1",
    )
    .bind(&schedule_id)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => {
            return error(
                StatusCode::NOT_FOUND,
                "SCHEDULE_NOT_FOUND",
                "Schedule not found.",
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
        "UPDATE core_workflowschedule SET enabled = ?, updated_at = ?::timestamptz \
         WHERE CAST(id AS TEXT) = ?"
    } else {
        "UPDATE core_workflowschedule SET enabled = ?, updated_at = ? WHERE CAST(id AS TEXT) = ?"
    };
    if let Err(cause) = sqlx::query(sql)
        .bind(0_i64)
        .bind(&now)
        .bind(&schedule_id)
        .execute(pool)
        .await
    {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            cause.to_string(),
        );
    }
    Json(json!({"id": schedule_id, "enabled": false})).into_response()
}

/// Claim and enqueue due schedules. Returns the number of runs created.
pub async fn dispatch_due(state: &AppState, limit: i64) -> Result<i64, String> {
    let Some(pool) = state.identity_pool.as_ref() else {
        return Ok(0);
    };
    let now = Utc::now();
    let now_sql = sql_time(now);
    let postgres = crate::tenancy::is_postgres(state);
    let due_sql = if postgres {
        "SELECT CAST(id AS TEXT) AS id, CAST(workflow_id AS TEXT) AS workflow_id, \
         CAST(tenant_id AS TEXT) AS tenant_id, CAST(project_id AS TEXT) AS project_id, \
         cron, CAST(input_data AS TEXT) AS input_text, created_by_id, \
         CAST(next_run_at AS TEXT) AS next_text \
         FROM core_workflowschedule \
         WHERE CAST(enabled AS INTEGER) != 0 AND next_run_at <= CAST(? AS TIMESTAMP) \
         ORDER BY next_run_at ASC LIMIT ?"
    } else {
        "SELECT CAST(id AS TEXT) AS id, CAST(workflow_id AS TEXT) AS workflow_id, \
         CAST(tenant_id AS TEXT) AS tenant_id, CAST(project_id AS TEXT) AS project_id, \
         cron, CAST(input_data AS TEXT) AS input_text, created_by_id, \
         CAST(next_run_at AS TEXT) AS next_text \
         FROM core_workflowschedule WHERE CAST(enabled AS INTEGER) != 0 AND next_run_at <= ? \
         ORDER BY next_run_at ASC LIMIT ?"
    };
    let due = sqlx::query(due_sql)
        .bind(&now_sql)
        .bind(limit)
        .fetch_all(pool)
        .await
        .map_err(|error| error.to_string())?;
    let mut queued = 0;
    for row in due {
        let id: String = row.try_get("id").unwrap_or_default();
        let workflow_id: String = row.try_get("workflow_id").unwrap_or_default();
        let tenant_id: String = row.try_get("tenant_id").unwrap_or_default();
        let project_id: String = row.try_get("project_id").unwrap_or_default();
        let created_by_id: i64 = row.try_get("created_by_id").unwrap_or(0);
        let expression: String = row.try_get("cron").unwrap_or_default();
        let due_text: String = row.try_get("next_text").unwrap_or_default();
        if !crate::tenancy::project_editor(pool, &tenant_id, &project_id, created_by_id)
            .await
            .unwrap_or(false)
        {
            let _ = sqlx::query(
                "UPDATE core_workflowschedule SET enabled = ? WHERE CAST(id AS TEXT) = ?",
            )
            .bind(0_i64)
            .bind(&id)
            .execute(pool)
            .await;
            continue;
        }
        let cron = match CronSchedule::parse(&expression) {
            Ok(cron) => cron,
            Err(_) => {
                let _ = sqlx::query(
                    "UPDATE core_workflowschedule SET enabled = ? WHERE CAST(id AS TEXT) = ?",
                )
                .bind(0_i64)
                .bind(&id)
                .execute(pool)
                .await;
                continue;
            }
        };
        let next = cron.next_after(now);
        let next_text = next.map(sql_time).unwrap_or_default();
        let claim_sql = if postgres {
            "UPDATE core_workflowschedule SET next_run_at = CAST(? AS TIMESTAMP), \
             last_run_at = CAST(? AS TIMESTAMP) \
             WHERE CAST(id AS TEXT) = ? AND next_run_at = CAST(? AS TIMESTAMP) \
             AND CAST(enabled AS INTEGER) != 0"
        } else {
            "UPDATE core_workflowschedule SET next_run_at = ?, last_run_at = ? \
             WHERE CAST(id AS TEXT) = ? AND CAST(next_run_at AS TEXT) = ? \
             AND CAST(enabled AS INTEGER) != 0"
        };
        let claim = sqlx::query(claim_sql)
            .bind(&next_text)
            .bind(&now_sql)
            .bind(&id)
            .bind(&due_text)
            .execute(pool)
            .await;
        let claimed = matches!(claim, Ok(result) if result.rows_affected() == 1);
        if !claimed {
            continue;
        }
        let input = row
            .try_get::<String, _>("input_text")
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .unwrap_or_else(|| json!({}));
        let key = format!("schedule:{id}:{due_text}");
        match crate::workflow_enqueue::enqueue_published_run(
            state,
            pool,
            crate::workflow_enqueue::EnqueueRequest {
                workflow_id: &workflow_id,
                tenant_id: &tenant_id,
                project_id: &project_id,
                created_by_id,
                input_data: input,
                deadline_seconds: 86400,
                idempotency_key: &key,
                trigger: "schedule",
                request_id: "",
                user_agent: "workflow-scheduler",
            },
        )
        .await
        {
            Ok(outcome) => {
                if outcome.created {
                    queued += 1;
                }
            }
            Err(gone) => {
                tracing::warn!(schedule_id = %id, code = gone.code, "schedule enqueue failed");
            }
        }
    }
    Ok(queued)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_time_round_trips_to_utc() {
        let at = "2026-12-04T09:05:00Z".parse::<DateTime<Utc>>().unwrap();
        assert_eq!(parse_sql_time(&sql_time(at)), Some(at));
        assert_eq!(parse_sql_time("not a time"), None);
    }
}
