#![allow(clippy::result_large_err)]

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{Datelike, Timelike, Utc};
use serde_json::{json, Value};
use sqlx::{AnyPool, Row};

use crate::context::{authenticate, AuthError};
use crate::proxy::AppState;
use crate::tenancy::{is_postgres, normalize_timestamp};

pub async fn list_jobs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    match crate::tenancy::project_access(pool, &tenant_id, &project_id, user.id).await {
        Ok(true) => {}
        Ok(false) => return not_found(),
        Err(error) => return database_error(error),
    }
    match jobs(pool, &state, &tenant_id, &project_id).await {
        Ok(items) => Json(json!({"items": items})).into_response(),
        Err(error) => database_error(error),
    }
}

pub async fn create_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
    Json(payload): Json<Value>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    match crate::tenancy::project_editor(pool, &tenant_id, &project_id, user.id).await {
        Ok(true) => {}
        Ok(false) => return forbidden(),
        Err(error) => return database_error(error),
    }
    let name = payload
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let prompt = payload
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if name.is_empty() || prompt.is_empty() {
        return invalid_job("name and prompt are required.");
    }
    if prompt.chars().count() > 4000 {
        return invalid_job("prompt must be at most 4000 characters.");
    }
    let cadence = payload
        .get("cadence")
        .and_then(Value::as_str)
        .unwrap_or("daily")
        .to_string();
    if !["hourly", "daily", "weekly"].contains(&cadence.as_str()) {
        return invalid_job("Unknown cadence.");
    }
    let hour = match integer(payload.get("hour"), 9) {
        Ok(value) if (0..=23).contains(&value) => value,
        _ => return invalid_job("hour must be 0-23 and weekday 0-6."),
    };
    let weekday = match integer(payload.get("weekday"), 0) {
        Ok(value) if (0..=6).contains(&value) => value,
        _ => return invalid_job("hour must be 0-23 and weekday 0-6."),
    };
    let target = payload
        .get("execution_target")
        .and_then(Value::as_str)
        .unwrap_or("cloud")
        .to_string();
    if !crate::execution_targets::is_known(&target) {
        return invalid_job(
            "execution_target must be one of external_ai, cloud, eph, target or local.",
        );
    }
    if let Ok(state_row) = crate::execution_targets::availability(
        pool,
        crate::tenancy::is_postgres(&state),
        &tenant_id,
        &project_id,
        &target,
    )
    .await
    {
        if !state_row.available {
            return invalid_job(&state_row.detail);
        }
    }
    let external_agent_id = match crate::external_ai_gateway::selected_agent(
        pool,
        crate::tenancy::is_postgres(&state),
        &tenant_id,
        &project_id,
        &target,
        payload.get("external_agent_id").and_then(Value::as_str),
    )
    .await
    {
        Ok(value) => value,
        Err(cause) => return invalid_job(&cause.message),
    };
    let effort = payload
        .get("effort")
        .and_then(Value::as_str)
        .unwrap_or("auto")
        .to_string();
    if !["auto", "low"].contains(&effort.as_str()) {
        return invalid_job("effort must be auto or low.");
    }
    let model_id = payload
        .get("model_config_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if let Some(model_id) = model_id.as_deref() {
        match visible_model(pool, &tenant_id, user.id, model_id).await {
            Ok(true) => {}
            Ok(false) => return invalid_job("Unknown model configuration."),
            Err(error) => return database_error(error),
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    let now = Utc::now();
    let next = next_occurrence(&cadence, hour as u32, weekday as u32, now);
    let ts = crate::sqldialect::timestamp(crate::tenancy::is_postgres(&state));
    let sql = format!(
        "INSERT INTO core_scheduledchatjob (id, tenant_id, project_id, created_by_id, \
               name, prompt, cadence, hour, weekday, execution_target, effort, status, \
               next_run_at, last_run_at, last_error_code, created_at, updated_at, \
               model_config_id, thread_id, external_agent_id) \
               VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'active', {ts}, NULL, '', {ts}, {ts}, ?, NULL, ?)"
    );
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(&id)
        .bind(&tenant_id)
        .bind(&project_id)
        .bind(user.id)
        .bind(name.chars().take(160).collect::<String>())
        .bind(&prompt)
        .bind(&cadence)
        .bind(hour)
        .bind(weekday)
        .bind(&target)
        .bind(&effort)
        .bind(format_time(&next))
        .bind(format_time(&now))
        .bind(format_time(&now))
        .bind(model_id)
        .bind(external_agent_id)
        .execute(pool)
        .await
    {
        return database_error(error.to_string());
    }
    match job(pool, &state, &tenant_id, &project_id, &id).await {
        Ok(Some(item)) => (StatusCode::CREATED, Json(item)).into_response(),
        Ok(None) => not_found(),
        Err(error) => database_error(error),
    }
}

pub async fn get_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id, job_id)): Path<(String, String, String)>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    match crate::tenancy::project_access(pool, &tenant_id, &project_id, user.id).await {
        Ok(true) => {}
        Ok(false) => return not_found(),
        Err(error) => return database_error(error),
    }
    match job(pool, &state, &tenant_id, &project_id, &job_id).await {
        Ok(Some(item)) => Json(item).into_response(),
        Ok(None) => not_found(),
        Err(error) => database_error(error),
    }
}

pub async fn update_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id, job_id)): Path<(String, String, String)>,
    Json(payload): Json<Value>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    match crate::tenancy::project_editor(pool, &tenant_id, &project_id, user.id).await {
        Ok(true) => {}
        Ok(false) => return forbidden(),
        Err(error) => return database_error(error),
    }
    let current = match job(pool, &state, &tenant_id, &project_id, &job_id).await {
        Ok(Some(item)) => item,
        Ok(None) => return not_found(),
        Err(error) => return database_error(error),
    };
    let mut name = current["name"].as_str().unwrap_or("").to_string();
    let mut prompt = current["prompt"].as_str().unwrap_or("").to_string();
    let mut cadence = current["cadence"].as_str().unwrap_or("daily").to_string();
    let mut hour = current["hour"].as_i64().unwrap_or(9);
    let mut weekday = current["weekday"].as_i64().unwrap_or(0);
    let mut target = current["execution_target"]
        .as_str()
        .unwrap_or("cloud")
        .to_string();
    let mut external_agent_id = current["external_agent_id"].as_str().map(str::to_string);
    let mut effort = current["effort"].as_str().unwrap_or("auto").to_string();
    let mut status = current["status"].as_str().unwrap_or("active").to_string();
    let mut reschedule = false;
    if let Some(value) = payload.get("name").and_then(Value::as_str) {
        if !value.trim().is_empty() {
            name = value.trim().chars().take(160).collect();
        }
    }
    if payload.get("prompt").is_some() {
        let value = payload
            .get("prompt")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if value.is_empty() || value.chars().count() > 4000 {
            return invalid_job("prompt is invalid.");
        }
        prompt = value;
    }
    if payload.get("cadence").is_some() {
        let value = payload
            .get("cadence")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if !["hourly", "daily", "weekly"].contains(&value.as_str()) {
            return invalid_job("Unknown cadence.");
        }
        cadence = value;
        reschedule = true;
    }
    if payload.get("hour").is_some() {
        match integer(payload.get("hour"), 0) {
            Ok(value) if (0..=23).contains(&value) => {
                hour = value;
                reschedule = true;
            }
            _ => return invalid_job("hour must be 0-23."),
        }
    }
    if payload.get("weekday").is_some() {
        match integer(payload.get("weekday"), 0) {
            Ok(value) if (0..=6).contains(&value) => {
                weekday = value;
                reschedule = true;
            }
            _ => return invalid_job("weekday must be 0-6."),
        }
    }
    if payload.get("enabled").is_some() {
        status = if payload
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            "active".to_string()
        } else {
            "paused".to_string()
        };
        reschedule = true;
    }
    if payload.get("effort").is_some() {
        let value = payload
            .get("effort")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if !["auto", "low"].contains(&value.as_str()) {
            return invalid_job("effort must be auto or low.");
        }
        effort = value;
    }
    if payload.get("execution_target").is_some() {
        let value = payload
            .get("execution_target")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if !crate::execution_targets::is_known(&value) {
            return invalid_job(
                "execution_target must be one of external_ai, cloud, eph, target or local.",
            );
        }
        if let Ok(state_row) = crate::execution_targets::availability(
            pool,
            crate::tenancy::is_postgres(&state),
            &tenant_id,
            &project_id,
            &value,
        )
        .await
        {
            if !state_row.available {
                return invalid_job(&state_row.detail);
            }
        }
        target = value;
        external_agent_id = None;
    }
    if payload.get("external_agent_id").is_some() {
        let requested = payload.get("external_agent_id").and_then(Value::as_str);
        match crate::external_ai_gateway::selected_agent(
            pool,
            crate::tenancy::is_postgres(&state),
            &tenant_id,
            &project_id,
            &target,
            requested,
        )
        .await
        {
            Ok(value) => external_agent_id = value,
            Err(cause) => return invalid_job(&cause.message),
        }
    }
    let now = Utc::now();
    let next = if reschedule {
        format_time(&next_occurrence(&cadence, hour as u32, weekday as u32, now))
    } else {
        current["next_run_at"].as_str().unwrap_or("").to_string()
    };
    let ts = crate::sqldialect::timestamp(crate::tenancy::is_postgres(&state));
    let sql = format!(
        "UPDATE core_scheduledchatjob SET name = ?, prompt = ?, cadence = ?, hour = ?, \
               weekday = ?, execution_target = ?, external_agent_id = ?, effort = ?, status = ?, \
               next_run_at = {ts}, updated_at = {ts} WHERE CAST(id AS TEXT) = ?"
    );
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(&name)
        .bind(&prompt)
        .bind(&cadence)
        .bind(hour)
        .bind(weekday)
        .bind(&target)
        .bind(external_agent_id)
        .bind(&effort)
        .bind(&status)
        .bind(&next)
        .bind(format_time(&now))
        .bind(&job_id)
        .execute(pool)
        .await
    {
        return database_error(error.to_string());
    }
    match job(pool, &state, &tenant_id, &project_id, &job_id).await {
        Ok(Some(item)) => Json(item).into_response(),
        Ok(None) => not_found(),
        Err(error) => database_error(error),
    }
}

pub async fn delete_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id, job_id)): Path<(String, String, String)>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    match crate::tenancy::project_editor(pool, &tenant_id, &project_id, user.id).await {
        Ok(true) => {}
        Ok(false) => return forbidden(),
        Err(error) => return database_error(error),
    }
    let deleted = match sqlx::query(
        "DELETE FROM core_scheduledchatjob WHERE CAST(id AS TEXT) = ? \
         AND CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ?",
    )
    .bind(&job_id)
    .bind(&tenant_id)
    .bind(&project_id)
    .execute(pool)
    .await
    {
        Ok(result) => result.rows_affected(),
        Err(error) => return database_error(error.to_string()),
    };
    if deleted == 0 {
        return not_found();
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn jobs(
    pool: &AnyPool,
    state: &AppState,
    tenant_id: &str,
    project_id: &str,
) -> Result<Vec<Value>, String> {
    let sql = job_sql(state);
    let rows = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(tenant_id)
        .bind(project_id)
        .fetch_all(pool)
        .await
        .map_err(|error| error.to_string())?;
    Ok(rows.iter().map(job_json).collect())
}

async fn job(
    pool: &AnyPool,
    state: &AppState,
    tenant_id: &str,
    project_id: &str,
    job_id: &str,
) -> Result<Option<Value>, String> {
    let sql = format!(
        "{} AND CAST(job.id AS TEXT) = ? ORDER BY job.next_run_at, job.created_at LIMIT 1",
        job_sql(state)
    );
    let row = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(tenant_id)
        .bind(project_id)
        .bind(job_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| error.to_string())?;
    Ok(row.as_ref().map(job_json))
}

fn job_sql(state: &AppState) -> String {
    let next = timestamp(state, "job", "next_run_at");
    let last = timestamp(state, "job", "last_run_at");
    let created = timestamp(state, "job", "created_at");
    let updated = timestamp(state, "job", "updated_at");
    format!(
        "SELECT CAST(job.id AS TEXT) AS id, job.name, job.prompt, job.cadence, job.hour, \
         job.weekday, job.execution_target, job.effort, job.status, \
         CAST(job.external_agent_id AS TEXT) AS external_agent_id, \
         CAST(job.thread_id AS TEXT) AS thread_id, CAST(job.model_config_id AS TEXT) AS model_config_id, \
         {next} AS next_run_at, {last} AS last_run_at, job.last_error_code, {created} AS created_at, \
         {updated} AS updated_at FROM core_scheduledchatjob job \
         WHERE CAST(job.tenant_id AS TEXT) = ? AND CAST(job.project_id AS TEXT) = ?"
    )
}

fn job_json(row: &sqlx::any::AnyRow) -> Value {
    let next: Option<String> = row.try_get("next_run_at").ok().flatten();
    let last: Option<String> = row.try_get("last_run_at").ok().flatten();
    json!({
        "id": row.try_get::<String, _>("id").unwrap_or_default(),
        "name": row.try_get::<String, _>("name").unwrap_or_default(),
        "prompt": row.try_get::<String, _>("prompt").unwrap_or_default(),
        "cadence": row.try_get::<String, _>("cadence").unwrap_or_default(),
        "hour": row.try_get::<i64, _>("hour").unwrap_or(0),
        "weekday": row.try_get::<i64, _>("weekday").unwrap_or(0),
        "execution_target": row.try_get::<String, _>("execution_target").unwrap_or_default(),
        "external_agent_id": row.try_get::<Option<String>, _>("external_agent_id").ok().flatten(),
        "effort": row.try_get::<String, _>("effort").unwrap_or_default(),
        "status": row.try_get::<String, _>("status").unwrap_or_default(),
        "enabled": row.try_get::<String, _>("status").unwrap_or_default() == "active",
        "thread_id": row.try_get::<Option<String>, _>("thread_id").ok().flatten(),
        "model_config_id": row.try_get::<Option<String>, _>("model_config_id").ok().flatten(),
        "next_run_at": next.as_deref().map(normalize_timestamp),
        "last_run_at": last.as_deref().map(normalize_timestamp),
        "last_error_code": row.try_get::<String, _>("last_error_code").unwrap_or_default(),
        "created_at": row.try_get::<Option<String>, _>("created_at").ok().flatten().as_deref().map(normalize_timestamp),
        "updated_at": row.try_get::<Option<String>, _>("updated_at").ok().flatten().as_deref().map(normalize_timestamp),
    })
}

/// Claim due scheduled jobs and execute one turn for each of them.
pub async fn dispatch_due_jobs(state: &AppState, limit: i64) -> Result<usize, String> {
    let pool = state
        .identity_pool
        .as_ref()
        .ok_or_else(|| "Database is unavailable.".to_string())?;
    let now = Utc::now();
    let now_text = now.to_rfc3339_opts(chrono::SecondsFormat::Micros, false);
    let postgres = is_postgres(state);
    let due_sql = "SELECT CAST(job.id AS TEXT) AS id, job.name, job.prompt, job.cadence, \
         CAST(job.hour AS INTEGER) AS hour, CAST(job.weekday AS INTEGER) AS weekday, \
         job.execution_target, job.effort, CAST(job.next_run_at AS TEXT) AS next_run_at, \
         CAST(job.thread_id AS TEXT) AS thread_id, CAST(job.model_config_id AS TEXT) AS model_config_id, \
         CAST(job.tenant_id AS TEXT) AS tenant_id, CAST(job.project_id AS TEXT) AS project_id, \
         CAST(job.created_by_id AS BIGINT) AS created_by_id \
         FROM core_scheduledchatjob job WHERE job.status = 'active' AND job.next_run_at <= {now} \
         ORDER BY job.next_run_at, job.created_at LIMIT ?";
    let now_expr = if postgres {
        "?::timestamptz".to_string()
    } else {
        "?".to_string()
    };
    let due_sql = due_sql.replace("{now}", &now_expr);
    let rows = sqlx::query(sqlx::AssertSqlSafe((due_sql).to_string()))
        .bind(&now_text)
        .bind(limit)
        .fetch_all(pool)
        .await
        .map_err(|error| error.to_string())?;
    let mut ran = 0;
    for row in rows {
        let id: String = row.try_get("id").unwrap_or_default();
        let cadence: String = row.try_get("cadence").unwrap_or_else(|_| "daily".into());
        let hour: i64 = row.try_get("hour").unwrap_or(0);
        let weekday: i64 = row.try_get("weekday").unwrap_or(0);
        let stored_next: Option<String> = row.try_get("next_run_at").ok();
        let Some(stored_next) = stored_next else {
            continue;
        };
        let next = next_occurrence(&cadence, hour as u32, weekday as u32, now);
        let next_text = next.to_rfc3339_opts(chrono::SecondsFormat::Micros, false);
        let claim_sql = if postgres {
            "UPDATE core_scheduledchatjob SET next_run_at = ?::timestamptz, updated_at = ?::timestamptz \
             WHERE CAST(id AS TEXT) = ? AND status = 'active' AND next_run_at = ?::timestamptz"
        } else {
            "UPDATE core_scheduledchatjob SET next_run_at = ?, updated_at = ? \
             WHERE CAST(id AS TEXT) = ? AND status = 'active' AND next_run_at = ?"
        };
        let claimed = sqlx::query(claim_sql)
            .bind(&next_text)
            .bind(&now_text)
            .bind(&id)
            .bind(&stored_next)
            .execute(pool)
            .await
            .map(|result| result.rows_affected())
            .unwrap_or(0);
        if claimed == 0 {
            continue;
        }
        let tenant_id: String = row.try_get("tenant_id").unwrap_or_default();
        let project_id: String = row.try_get("project_id").unwrap_or_default();
        let user_id: i64 = row.try_get("created_by_id").unwrap_or(0);
        let name: String = row.try_get("name").unwrap_or_default();
        let prompt: String = row.try_get("prompt").unwrap_or_default();
        let execution_target: String = row
            .try_get("execution_target")
            .unwrap_or_else(|_| "cloud".into());
        let effort: String = row.try_get("effort").unwrap_or_else(|_| "auto".into());
        let external_agent_id: Option<String> = row.try_get("external_agent_id").ok().flatten();
        let thread_id: Option<String> = row.try_get("thread_id").ok().flatten();
        let model_id: Option<String> = row.try_get("model_config_id").ok().flatten();
        let outcome = crate::chat_api::scheduled_run(
            pool,
            state,
            &tenant_id,
            &project_id,
            user_id,
            thread_id.as_deref(),
            &name,
            model_id.as_deref(),
            &prompt,
            &execution_target,
            external_agent_id.as_deref(),
            &effort,
            &id,
            "schedule",
        )
        .await;
        let ts = crate::sqldialect::timestamp(crate::tenancy::is_postgres(state));
        let error_code = match outcome {
            Ok((thread_id, _, _, error_code)) => {
                let _ = sqlx::query(sqlx::AssertSqlSafe(format!(
                    "UPDATE core_scheduledchatjob SET thread_id = ?, last_run_at = {ts}, \
                     last_error_code = ?, updated_at = {ts} WHERE CAST(id AS TEXT) = ?"
                )))
                .bind(&thread_id)
                .bind(&now_text)
                .bind(&error_code)
                .bind(&now_text)
                .bind(&id)
                .execute(pool)
                .await;
                error_code
            }
            Err(error) => {
                tracing::warn!(job_id = %id, %error, "scheduled job execution failed");
                let code = "SCHEDULED_RUN_FAILED";
                let _ = sqlx::query(sqlx::AssertSqlSafe(format!(
                    "UPDATE core_scheduledchatjob SET last_run_at = {ts}, last_error_code = ?, \
                     updated_at = {ts} WHERE CAST(id AS TEXT) = ?"
                )))
                .bind(&now_text)
                .bind(code)
                .bind(&now_text)
                .bind(&id)
                .execute(pool)
                .await;
                code.to_string()
            }
        };
        let _ = error_code;
        ran += 1;
    }
    Ok(ran)
}

fn next_occurrence(
    cadence: &str,
    hour: u32,
    weekday: u32,
    after: chrono::DateTime<Utc>,
) -> chrono::DateTime<Utc> {
    let mut candidate = after
        .with_minute(0)
        .and_then(|value| value.with_second(0))
        .and_then(|value| value.with_nanosecond(0))
        .unwrap_or(after);
    if cadence == "hourly" {
        candidate += chrono::Duration::hours(1);
        if candidate <= after {
            candidate += chrono::Duration::hours(1);
        }
        return candidate;
    }
    candidate = candidate
        .with_hour(hour)
        .and_then(|value| value.with_minute(0))
        .and_then(|value| value.with_second(0))
        .and_then(|value| value.with_nanosecond(0))
        .unwrap_or(after);
    if candidate <= after {
        candidate += chrono::Duration::days(1);
    }
    if cadence == "weekly" {
        while candidate.weekday().num_days_from_monday() != weekday {
            candidate += chrono::Duration::days(1);
        }
    }
    candidate
}

fn integer(value: Option<&Value>, default: i64) -> Result<i64, ()> {
    match value {
        None => Ok(default),
        Some(Value::Number(number)) => number.as_i64().ok_or(()),
        Some(Value::Null) => Ok(default),
        Some(Value::String(text)) => text.parse::<i64>().map_err(|_| ()),
        Some(_) => Err(()),
    }
}

fn format_time(value: &chrono::DateTime<Utc>) -> String {
    value.format("%Y-%m-%d %H:%M:%S").to_string()
}

async fn visible_model(
    pool: &AnyPool,
    tenant_id: &str,
    user_id: i64,
    model_id: &str,
) -> Result<bool, String> {
    let count = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM core_modelconfig config JOIN core_modelprovider provider \
         ON CAST(provider.id AS TEXT) = CAST(config.provider_id AS TEXT) \
         WHERE CAST(config.id AS TEXT) = ? AND config.enabled = TRUE AND provider.enabled = TRUE \
         AND (CAST(provider.tenant_id AS TEXT) = ? OR provider.tenant_id IS NULL) \
         AND (provider.auth_mode <> 'user_account' OR provider.created_by_id = ?)",
    )
    .bind(model_id)
    .bind(tenant_id)
    .bind(user_id)
    .fetch_one(pool)
    .await
    .map_err(|error| error.to_string())?;
    Ok(count > 0)
}

fn timestamp(state: &AppState, alias: &str, field: &str) -> String {
    if is_postgres(state) {
        format!("to_char({alias}.{field} AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')")
    } else {
        format!("strftime('%Y-%m-%dT%H:%M:%fZ', {alias}.{field})")
    }
}

fn invalid_job(message: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"detail": message, "code": "INVALID_SCHEDULED_JOB"})),
    )
        .into_response()
}

async fn require_user(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<crate::context::SessionUser, Response> {
    let Some(pool) = state.identity_pool.as_ref() else {
        return Err(unavailable());
    };
    match authenticate(pool, headers).await {
        Ok(user) => Ok(user),
        Err(AuthError::Unauthenticated(message)) => {
            Err((StatusCode::UNAUTHORIZED, Json(json!({"detail": message}))).into_response())
        }
        Err(AuthError::Unavailable(message)) => {
            tracing::error!(%message, "rust scheduled api could not resolve the session");
            Err(unavailable())
        }
    }
}

fn forbidden() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({"detail": "Project editor permission required."})),
    )
        .into_response()
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, Json(json!({"detail": "Not found."}))).into_response()
}

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"detail": "The service is temporarily unavailable."})),
    )
        .into_response()
}

fn database_error(error: String) -> Response {
    tracing::error!(%error, "rust scheduled api database operation failed");
    unavailable()
}

pub async fn run_job_now(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id, job_id)): Path<(String, String, String)>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    match crate::tenancy::project_editor(pool, &tenant_id, &project_id, user.id).await {
        Ok(true) => {}
        Ok(false) => return forbidden(),
        Err(error) => return database_error(error),
    }
    let current = match job(pool, &state, &tenant_id, &project_id, &job_id).await {
        Ok(Some(item)) => item,
        Ok(None) => return not_found(),
        Err(error) => return database_error(error),
    };
    let prompt = current["prompt"].as_str().unwrap_or("").to_string();
    let name = current["name"].as_str().unwrap_or("").to_string();
    let thread_id = current["thread_id"].as_str().map(str::to_string);
    let model_id = current["model_config_id"].as_str().map(str::to_string);
    let target = current["execution_target"].as_str().unwrap_or("cloud");
    let effort = current["effort"].as_str().unwrap_or("auto");
    let run = crate::chat_api::scheduled_run(
        pool,
        &state,
        &tenant_id,
        &project_id,
        user.id,
        thread_id.as_deref(),
        &name,
        model_id.as_deref(),
        &prompt,
        target,
        current["external_agent_id"].as_str(),
        effort,
        &job_id,
        "manual",
    )
    .await;
    let (thread, user_message, assistant_message, error_code) = match run {
        Ok(result) => result,
        Err(error) => return database_error(error),
    };
    let now = Utc::now();
    let cadence = current["cadence"].as_str().unwrap_or("daily");
    let hour = current["hour"].as_u64().unwrap_or(9) as u32;
    let weekday = current["weekday"].as_u64().unwrap_or(0) as u32;
    let next = next_occurrence(cadence, hour, weekday, now);
    let ts = crate::sqldialect::timestamp(crate::tenancy::is_postgres(&state));
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE core_scheduledchatjob SET thread_id = ?, last_run_at = {ts}, last_error_code = ?, \
         next_run_at = {ts}, updated_at = {ts} WHERE CAST(id AS TEXT) = ?"
    )))
    .bind(&thread)
    .bind(format_time(&now))
    .bind(&error_code)
    .bind(format_time(&next))
    .bind(format_time(&now))
    .bind(&job_id)
    .execute(pool)
    .await
    {
        return database_error(error.to_string());
    }
    if !error_code.is_empty() {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "detail": "The scheduled turn failed.",
                "code": error_code,
                "thread_id": thread,
                "user_message_id": user_message,
                "assistant_message_id": assistant_message,
            })),
        )
            .into_response();
    }
    Json(json!({
        "thread_id": thread,
        "user_message_id": user_message,
        "assistant_message_id": assistant_message,
        "error_code": "",
    }))
    .into_response()
}
