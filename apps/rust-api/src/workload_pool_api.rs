#![allow(clippy::result_large_err)]

//! Project-defined workload pools.
//!
//! Pool names and selectors are operator data, not fixed constants: a pool is
//! a name plus a namespace or label selector, and its role says whether it is
//! expected to host VNF virtual machines, CNF pods or both.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Map, Value};
use sqlx::{AnyPool, Row};

use crate::proxy::AppState;

const ROLES: &[&str] = &["VNF_VM", "CNF_POD", "MIXED"];
const SELECTOR_TYPES: &[&str] = &["namespace", "label"];

fn now_sql(state: &AppState) -> &'static str {
    if state
        .config
        .database_url
        .as_deref()
        .unwrap_or("")
        .starts_with("postgres")
    {
        "NOW()"
    } else {
        "datetime('now')"
    }
}

async fn require_project(
    state: &AppState,
    headers: &HeaderMap,
    tenant_id: &str,
    project_id: &str,
) -> Result<AnyPool, Response> {
    let user = crate::billing_api::require_user(state, headers).await?;
    let Some(pool) = state.identity_pool.as_ref() else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"detail": "Database is unavailable."})),
        )
            .into_response());
    };
    match crate::tenancy::project_access(pool, tenant_id, project_id, user.id).await {
        Ok(true) => Ok(pool.clone()),
        Ok(false) => Err((
            StatusCode::NOT_FOUND,
            Json(json!({"detail": "Project not found."})),
        )
            .into_response()),
        Err(error) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail": error.to_string()})),
        )
            .into_response()),
    }
}

fn parse_object(body: &Bytes) -> Result<Map<String, Value>, Response> {
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"detail": "Request body must be a JSON object."})),
        )
            .into_response()),
    }
}

fn validate(payload: &Map<String, Value>, partial: bool) -> Result<(), Response> {
    let name = payload.get("name").and_then(Value::as_str).unwrap_or("");
    if !partial && name.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"detail": "name is required."})),
        )
            .into_response());
    }
    if !name.is_empty() && (name.len() > 80 || name.trim().is_empty()) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"detail": "name must be 1-80 characters."})),
        )
            .into_response());
    }
    if let Some(role) = payload.get("role").and_then(Value::as_str) {
        if !ROLES.contains(&role) {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({"detail": "role must be VNF_VM, CNF_POD or MIXED."})),
            )
                .into_response());
        }
    }
    if let Some(kind) = payload.get("selector_type").and_then(Value::as_str) {
        if !SELECTOR_TYPES.contains(&kind) {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({"detail": "selector_type must be namespace or label."})),
            )
                .into_response());
        }
        let value = payload
            .get("selector_value")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if value.is_empty() {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({"detail": "selector_value is required."})),
            )
                .into_response());
        }
        if kind == "label" && !value.contains('=') {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({"detail": "A label selector must be key=value."})),
            )
                .into_response());
        }
    }
    Ok(())
}

fn pool_json(row: &sqlx::any::AnyRow) -> Value {
    json!({
        "id": row.try_get::<String, _>("id").unwrap_or_default(),
        "name": row.try_get::<String, _>("name").unwrap_or_default(),
        "role": row.try_get::<String, _>("role").unwrap_or_default(),
        "selector_type": row.try_get::<String, _>("selector_type").unwrap_or_default(),
        "selector_value": row.try_get::<String, _>("selector_value").unwrap_or_default(),
        "description": row.try_get::<String, _>("description").unwrap_or_default(),
        "created_at": row.try_get::<String, _>("created_at").unwrap_or_default(),
        "updated_at": row.try_get::<String, _>("updated_at").unwrap_or_default(),
    })
}

/// `GET /api/v1/tenants/{t}/projects/{p}/workload-pools/`
pub async fn list_pools(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
) -> Response {
    let pool = match require_project(&state, &headers, &tenant_id, &project_id).await {
        Ok(pool) => pool,
        Err(response) => return response,
    };
    let sql = "SELECT CAST(id AS TEXT) AS id, name, role, selector_type, selector_value, \
               description, CAST(created_at AS TEXT) AS created_at, \
               CAST(updated_at AS TEXT) AS updated_at \
               FROM core_workloadpool WHERE CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ? \
               ORDER BY name";
    match sqlx::query(sqlx::AssertSqlSafe(sql.to_string()))
        .bind(&tenant_id)
        .bind(&project_id)
        .fetch_all(&pool)
        .await
    {
        Ok(rows) => Json(json!({
            "count": rows.len(),
            "results": rows.iter().map(pool_json).collect::<Vec<_>>(),
        }))
        .into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail": error.to_string()})),
        )
            .into_response(),
    }
}

/// `POST /api/v1/tenants/{t}/projects/{p}/workload-pools/`
pub async fn create_pool(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let pool = match require_project(&state, &headers, &tenant_id, &project_id).await {
        Ok(pool) => pool,
        Err(response) => return response,
    };
    let payload = match parse_object(&body) {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    if let Err(response) = validate(&payload, false) {
        return response;
    }
    let Some(role) = payload.get("role").and_then(Value::as_str) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail": "role is required."})),
        )
            .into_response();
    };
    let Some(kind) = payload.get("selector_type").and_then(Value::as_str) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail": "selector_type is required."})),
        )
            .into_response();
    };
    let id = uuid::Uuid::new_v4().simple().to_string();
    let now = now_sql(&state);
    let sql = format!(
        "INSERT INTO core_workloadpool (id, tenant_id, project_id, name, role, selector_type, \
         selector_value, description, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, {now}, {now})"
    );
    let name = payload
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let value = payload
        .get("selector_value")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let description = payload
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("");
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(&id)
        .bind(&tenant_id)
        .bind(&project_id)
        .bind(name)
        .bind(role)
        .bind(kind)
        .bind(value)
        .bind(description)
        .execute(&pool)
        .await
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({"detail": format!("Pool could not be created: {error}")})),
        )
            .into_response();
    }
    Json(json!({"id": id, "name": name, "role": role, "selector_type": kind, "selector_value": value}))
        .into_response()
}

/// `PUT /api/v1/tenants/{t}/projects/{p}/workload-pools/{pool_id}/`
pub async fn update_pool(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id, pool_id)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let pool = match require_project(&state, &headers, &tenant_id, &project_id).await {
        Ok(pool) => pool,
        Err(response) => return response,
    };
    let payload = match parse_object(&body) {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    if let Err(response) = validate(&payload, true) {
        return response;
    }
    let now = now_sql(&state);
    let mut assignments = Vec::new();
    for field in [
        "name",
        "role",
        "selector_type",
        "selector_value",
        "description",
    ] {
        if let Some(value) = payload.get(field).and_then(Value::as_str) {
            assignments.push((field, value));
        }
    }
    if assignments.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail": "At least one field is required."})),
        )
            .into_response();
    }
    let mut sql = format!("UPDATE core_workloadpool SET updated_at = {now}");
    for (field, _) in &assignments {
        sql.push_str(&format!(", {field} = ?"));
    }
    sql.push_str(" WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ?");
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
    for (_, value) in &assignments {
        query = query.bind(value);
    }
    match query
        .bind(&pool_id)
        .bind(&tenant_id)
        .bind(&project_id)
        .execute(&pool)
        .await
    {
        Ok(result) if result.rows_affected() > 0 => {
            Json(json!({"status": "updated"})).into_response()
        }
        Ok(_) => (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": "Pool not found."})),
        )
            .into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail": error.to_string()})),
        )
            .into_response(),
    }
}

/// `DELETE /api/v1/tenants/{t}/projects/{p}/workload-pools/{pool_id}/`
pub async fn delete_pool(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id, pool_id)): Path<(String, String, String)>,
) -> Response {
    let pool = match require_project(&state, &headers, &tenant_id, &project_id).await {
        Ok(pool) => pool,
        Err(response) => return response,
    };
    let sql = "DELETE FROM core_workloadpool WHERE CAST(id AS TEXT) = ? \
               AND CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ?";
    match sqlx::query(sqlx::AssertSqlSafe(sql.to_string()))
        .bind(&pool_id)
        .bind(&tenant_id)
        .bind(&project_id)
        .execute(&pool)
        .await
    {
        Ok(result) if result.rows_affected() > 0 => StatusCode::NO_CONTENT.into_response(),
        Ok(_) => (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": "Pool not found."})),
        )
            .into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail": error.to_string()})),
        )
            .into_response(),
    }
}
