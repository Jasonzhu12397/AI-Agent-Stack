#![allow(clippy::result_large_err)]

use std::collections::BTreeMap;

use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::NaiveDateTime;
use futures_util::{StreamExt, TryStreamExt};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use sqlx::{AnyPool, Row};

use crate::context::{authenticate, AuthError};
use crate::proxy::AppState;
use crate::tenancy::timestamp_field_expr;

fn created_expr(postgres: bool, alias: &str) -> String {
    if postgres {
        timestamp_field_expr(postgres, alias, "created_at")
    } else {
        format!("CAST({alias}.created_at AS TEXT)")
    }
}
use crate::tenancy::{is_postgres, normalize_timestamp, tenant_role};

#[derive(Deserialize, Default)]
pub struct AuditQuery {
    project_id: Option<String>,
    limit: Option<String>,
    offset: Option<String>,
    q: Option<String>,
    outcome: Option<String>,
    from: Option<String>,
    to: Option<String>,
}

/// Native replacement for tenant and global audit list/verify endpoints.
pub async fn list_tenant_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    Query(query): Query<AuditQuery>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let role = match tenant_role(pool, &tenant_id, user.id).await {
        Ok(Some(role)) => role,
        Ok(None) => return not_found("Not found."),
        Err(error) => return database_error_message(error),
    };
    if role != "owner" && role != "admin" {
        return (
            StatusCode::FORBIDDEN,
            Json(
                json!({"detail": "Tenant administrator permission required to view audit events."}),
            ),
        )
            .into_response();
    }
    let (limit, offset) = match audit_window(&query) {
        Ok(window) => window,
        Err(response) => return response,
    };
    let filters = match audit_filters(&query) {
        Ok(filters) => filters,
        Err(response) => return response,
    };
    let project_id = match query.project_id.as_deref() {
        Some(project_id) => {
            let exists = sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM core_project \
                 WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?",
            )
            .bind(project_id)
            .bind(&tenant_id)
            .fetch_one(pool)
            .await;
            match exists {
                Ok(0) => return not_found("Project not found."),
                Ok(_) => Some(project_id.to_string()),
                Err(error) => return database_error(error),
            }
        }
        None => None,
    };
    list_events(
        pool,
        &state,
        Some(&tenant_id),
        project_id.as_deref(),
        &filters,
        limit,
        offset,
    )
    .await
}

#[derive(Deserialize, Default)]
pub struct AuditExportQuery {
    project_id: Option<String>,
    q: Option<String>,
    outcome: Option<String>,
    from: Option<String>,
    to: Option<String>,
}

fn export_filters(query: &AuditExportQuery) -> Result<AuditFilters, Response> {
    audit_filters(&AuditQuery {
        project_id: query.project_id.clone(),
        limit: None,
        offset: None,
        q: query.q.clone(),
        outcome: query.outcome.clone(),
        from: query.from.clone(),
        to: query.to.clone(),
    })
}

fn csv_field(value: &str) -> String {
    // Spreadsheet formula injection is a real risk because actor names, user
    // agents and resource ids can be attacker-controlled. A leading quote
    // forces the cell to remain text in Excel, LibreOffice and Sheets.
    let mut value = value.to_string();
    if value
        .chars()
        .next()
        .is_some_and(|ch| matches!(ch, '=' | '+' | '-' | '@' | '\t' | '\r'))
    {
        value.insert(0, '\'');
    }
    if value
        .chars()
        .any(|ch| matches!(ch, ',' | '"' | '\n' | '\r'))
    {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value
    }
}

#[cfg(test)]
mod csv_tests {
    use super::csv_field;

    #[test]
    fn neutralises_spreadsheet_formulas_and_quotes_separators() {
        assert_eq!(
            csv_field("=HYPERLINK(\"https://x\")"),
            "\"'=HYPERLINK(\"\"https://x\"\")\""
        );
        assert_eq!(csv_field("+cmd"), "'+cmd");
        assert_eq!(csv_field("@SUM(1)"), "'@SUM(1)");
        assert_eq!(csv_field("-2"), "'-2");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("normal"), "normal");
    }
}

fn audit_csv_line(row: &sqlx::any::AnyRow) -> String {
    let fields = [
        row.try_get::<Option<String>, _>("created_text")
            .ok()
            .flatten()
            .map(|value| normalize_timestamp(&value))
            .unwrap_or_default(),
        row.try_get::<String, _>("id").unwrap_or_default(),
        row.try_get::<Option<i64>, _>("actor_id")
            .ok()
            .flatten()
            .map(|value| value.to_string())
            .unwrap_or_default(),
        row.try_get::<Option<String>, _>("actor_username")
            .ok()
            .flatten()
            .unwrap_or_default(),
        row.try_get::<String, _>("event_type").unwrap_or_default(),
        row.try_get::<String, _>("resource_type")
            .unwrap_or_default(),
        row.try_get::<String, _>("resource_id").unwrap_or_default(),
        row.try_get::<String, _>("outcome").unwrap_or_default(),
        row.try_get::<String, _>("request_id").unwrap_or_default(),
        row.try_get::<Option<String>, _>("remote_addr")
            .ok()
            .flatten()
            .unwrap_or_default(),
        row.try_get::<String, _>("user_agent").unwrap_or_default(),
        row.try_get::<Option<String>, _>("metadata_text")
            .ok()
            .flatten()
            .unwrap_or_else(|| "{}".to_string()),
        row.try_get::<String, _>("previous_hash")
            .unwrap_or_default(),
        row.try_get::<String, _>("event_hash").unwrap_or_default(),
    ];
    fields
        .iter()
        .map(|field| csv_field(field))
        .collect::<Vec<_>>()
        .join(",")
}

/// Stream one audit chain as CSV in hash-chain order.
///
/// `tenant_id = None` selects the tenant-less global authentication chain.
/// Rows are converted and yielded one at a time, so export memory stays bounded
/// by a single CSV row instead of the whole chain.
async fn export_events_csv(
    pool: &AnyPool,
    state: &AppState,
    tenant_id: Option<&str>,
    project_id: Option<&str>,
    filters: &AuditFilters,
    filename: &str,
) -> Response {
    let postgres = is_postgres(state);
    let json_cast = if postgres { "::text" } else { "" };
    let mut params = Vec::new();
    let clauses = audit_scope_clauses(tenant_id, project_id, filters, &mut params);
    let where_clause = clauses.join(" AND ");
    let sql = format!(
        "SELECT CAST(e.id AS TEXT) AS id, e.actor_id, u.username AS actor_username, \
         e.event_type, e.resource_type, e.resource_id, e.outcome, e.request_id, e.remote_addr, \
         e.user_agent, e.metadata{json_cast} AS metadata_text, e.previous_hash, e.event_hash, \
         {created} AS created_text FROM core_auditevent e \
         LEFT JOIN platform_users u ON u.id = e.actor_id \
         WHERE {where_clause} \
         ORDER BY e.created_at ASC, e.id ASC",
        created = created_expr(postgres, "e"),
    );
    let mut statement = sqlx::query(sqlx::AssertSqlSafe(sql));
    for param in &params {
        statement = statement.bind(param);
    }
    let rows = statement
        .fetch(pool)
        .map_ok(|row| Bytes::from(audit_csv_line(&row) + "\r\n"));
    let header_chunk = futures_util::stream::once(async {
        Ok::<Bytes, sqlx::Error>(Bytes::from_static(
            b"created_at,id,actor_id,actor_username,event_type,resource_type,resource_id,outcome,request_id,remote_addr,user_agent,metadata,previous_hash,event_hash\r\n",
        ))
    });
    let body = Body::from_stream(header_chunk.chain(rows));
    let mut response = (StatusCode::OK, body).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")).unwrap_or_else(
            |_| HeaderValue::from_static("attachment; filename=\"audit-events.csv\""),
        ),
    );
    response
}

/// Export one tenant's audit chain as CSV in chain order.
pub async fn export_tenant_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    Query(query): Query<AuditExportQuery>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let role = match tenant_role(pool, &tenant_id, user.id).await {
        Ok(Some(role)) => role,
        Ok(None) => return not_found("Not found."),
        Err(error) => return database_error_message(error),
    };
    if role != "owner" && role != "admin" {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"detail": "Tenant administrator permission required to export audit events."})),
        )
            .into_response();
    }
    if let Some(project_id) = query.project_id.as_deref() {
        let exists = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM core_project \
             WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?",
        )
        .bind(project_id)
        .bind(&tenant_id)
        .fetch_one(pool)
        .await;
        match exists {
            Ok(0) => return not_found("Project not found."),
            Ok(_) => {}
            Err(error) => return database_error(error),
        }
    }
    let filters = match export_filters(&query) {
        Ok(filters) => filters,
        Err(response) => return response,
    };
    export_events_csv(
        pool,
        &state,
        Some(&tenant_id),
        query.project_id.as_deref(),
        &filters,
        &format!("audit-events-{tenant_id}.csv"),
    )
    .await
}

/// Export the tenant-less global authentication chain for platform staff.
pub async fn export_global_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AuditExportQuery>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    if !user.is_staff {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"detail": "Platform administrator permission required to export the global audit chain."})),
        )
            .into_response();
    }
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let filters = match export_filters(&query) {
        Ok(filters) => filters,
        Err(response) => return response,
    };
    export_events_csv(
        pool,
        &state,
        None,
        None,
        &filters,
        "audit-events-global.csv",
    )
    .await
}

pub async fn verify_tenant_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let role = match tenant_role(pool, &tenant_id, user.id).await {
        Ok(Some(role)) => role,
        Ok(None) => return not_found("Not found."),
        Err(error) => return database_error_message(error),
    };
    if role != "owner" && role != "admin" {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"detail": "Tenant administrator permission required to verify audit events."})),
        )
            .into_response();
    }
    match verify_chain(pool, &state, Some(&tenant_id)).await {
        Ok(result) => Json(result).into_response(),
        Err(error) => database_error_message(error),
    }
}

pub async fn list_global_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AuditQuery>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    if !user.is_staff {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"detail": "Platform administrator permission required to view the global audit chain."})),
        )
            .into_response();
    }
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let (limit, offset) = match audit_window(&query) {
        Ok(window) => window,
        Err(response) => return response,
    };
    let filters = match audit_filters(&query) {
        Ok(filters) => filters,
        Err(response) => return response,
    };
    list_events(pool, &state, None, None, &filters, limit, offset).await
}

pub async fn verify_global_events(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    if !user.is_staff {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"detail": "Platform administrator permission required to view the global audit chain."})),
        )
            .into_response();
    }
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    match verify_chain(pool, &state, None).await {
        Ok(result) => Json(result).into_response(),
        Err(error) => database_error_message(error),
    }
}

fn audit_scope_clauses(
    tenant_id: Option<&str>,
    project_id: Option<&str>,
    filters: &AuditFilters,
    params: &mut Vec<String>,
) -> Vec<String> {
    let mut clauses = vec![if tenant_id.is_some() {
        "CAST(e.tenant_id AS TEXT) = ?".to_string()
    } else {
        "e.tenant_id IS NULL".to_string()
    }];
    if let Some(tenant_id) = tenant_id {
        params.push(tenant_id.to_string());
    }
    if let Some(project_id) = project_id {
        clauses.push("CAST(e.project_id AS TEXT) = ?".to_string());
        params.push(project_id.to_string());
    }
    if let Some(q) = filters.q.as_deref() {
        clauses.push("(e.event_type || ' ' || e.resource_type || ' ' || e.resource_id || ' ' || COALESCE(u.username, '')) LIKE ? ESCAPE '\\'".to_string());
        params.push(like_pattern(q));
    }
    if let Some(outcome) = filters.outcome.as_deref() {
        clauses.push("e.outcome = ?".to_string());
        params.push(outcome.to_string());
    }
    if let Some(from) = filters.from.as_deref() {
        clauses.push("DATE(e.created_at) >= ?".to_string());
        params.push(from.to_string());
    }
    if let Some(to) = filters.to.as_deref() {
        clauses.push("DATE(e.created_at) <= ?".to_string());
        params.push(to.to_string());
    }
    clauses
}

async fn list_events(
    pool: &AnyPool,
    state: &AppState,
    tenant_id: Option<&str>,
    project_id: Option<&str>,
    filters: &AuditFilters,
    limit: i64,
    offset: i64,
) -> Response {
    let postgres = is_postgres(state);
    let json_cast = if postgres { "::text" } else { "" };
    let mut params = Vec::new();
    let clauses = audit_scope_clauses(tenant_id, project_id, filters, &mut params);
    let where_clause = clauses.join(" AND ");
    let table = "core_auditevent e LEFT JOIN platform_users u ON u.id = e.actor_id";
    let count_sql = format!("SELECT COUNT(*) FROM {table} WHERE {where_clause}");
    let mut count = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe((count_sql).to_string()));
    for param in &params {
        count = count.bind(param);
    }
    let total = match count.fetch_one(pool).await {
        Ok(value) => value,
        Err(error) => return database_error(error),
    };
    let sql = format!(
        "SELECT CAST(e.id AS TEXT) AS id, CAST(e.tenant_id AS TEXT) AS tenant_id, \
         CAST(e.project_id AS TEXT) AS project_id, e.actor_id, u.username AS actor_username, \
         e.event_type, e.resource_type, e.resource_id, e.outcome, e.request_id, e.remote_addr, \
         e.user_agent, e.metadata{json_cast} AS metadata_text, e.previous_hash, e.event_hash, \
         {created} FROM {table} WHERE {where_clause} \
         ORDER BY e.created_at DESC, e.id DESC LIMIT ? OFFSET ?",
        created = created_expr(postgres, "e"),
    );
    let mut query = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()));
    for param in &params {
        query = query.bind(param);
    }
    let rows = match query.bind(limit).bind(offset).fetch_all(pool).await {
        Ok(rows) => rows,
        Err(error) => return database_error(error),
    };
    let results: Vec<Value> = rows
        .iter()
        .map(|row| {
            let metadata: Value = row
                .try_get::<Option<String>, _>("metadata_text")
                .ok()
                .flatten()
                .and_then(|text| serde_json::from_str(&text).ok())
                .unwrap_or_else(|| json!({}));
            json!({
                "id": row.try_get::<String, _>("id").unwrap_or_default(),
                "tenant_id": row.try_get::<Option<String>, _>("tenant_id").ok().flatten(),
                "project_id": row.try_get::<Option<String>, _>("project_id").ok().flatten(),
                "actor_id": row.try_get::<Option<i64>, _>("actor_id").ok().flatten(),
                "actor_username": row.try_get::<Option<String>, _>("actor_username").ok().flatten(),
                "event_type": row.try_get::<String, _>("event_type").unwrap_or_default(),
                "resource_type": row.try_get::<String, _>("resource_type").unwrap_or_default(),
                "resource_id": row.try_get::<String, _>("resource_id").unwrap_or_default(),
                "outcome": row.try_get::<String, _>("outcome").unwrap_or_default(),
                "request_id": row.try_get::<String, _>("request_id").unwrap_or_default(),
                "remote_addr": row.try_get::<Option<String>, _>("remote_addr").ok().flatten(),
                "user_agent": row.try_get::<String, _>("user_agent").unwrap_or_default(),
                "metadata": metadata,
                "previous_hash": row.try_get::<String, _>("previous_hash").unwrap_or_default(),
                "event_hash": row.try_get::<String, _>("event_hash").unwrap_or_default(),
                "created_at": row.try_get::<String, _>("created").ok().map(|value| normalize_timestamp(&value)),
            })
        })
        .collect();
    Json(json!({
        "count": total,
        "limit": limit,
        "offset": offset,
        "results": results,
    }))
    .into_response()
}

async fn verify_chain(
    pool: &AnyPool,
    state: &AppState,
    tenant_id: Option<&str>,
) -> Result<Value, String> {
    let postgres = is_postgres(state);
    let json_cast = if postgres { "::text" } else { "" };
    let filter = if tenant_id.is_some() {
        "CAST(tenant_id AS TEXT) = ?"
    } else {
        "tenant_id IS NULL"
    };
    let sql = format!(
        "SELECT CAST(id AS TEXT) AS id, CAST(tenant_id AS TEXT) AS tenant_id, \
         CAST(project_id AS TEXT) AS project_id, actor_id, event_type, resource_type, \
         resource_id, outcome, request_id, remote_addr, user_agent, metadata{json_cast} AS metadata_text, \
         previous_hash, event_hash, {created} AS created_text \
         FROM core_auditevent WHERE {filter} ORDER BY created_at ASC, id ASC",
        created = created_expr(postgres, "core_auditevent"),
    );
    let mut query = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()));
    if let Some(tenant_id) = tenant_id {
        query = query.bind(tenant_id);
    }
    let rows = query
        .fetch_all(pool)
        .await
        .map_err(|error| error.to_string())?;
    let mut previous_hash = String::new();
    let mut verified_count = 0i64;
    for row in rows {
        let id: String = row.try_get("id").map_err(|error| error.to_string())?;
        let canonical = canonical_event(
            &id,
            row.try_get::<Option<String>, _>("tenant_id")
                .map_err(|error| error.to_string())?
                .as_deref(),
            row.try_get::<Option<String>, _>("project_id")
                .map_err(|error| error.to_string())?
                .as_deref(),
            row.try_get::<Option<i64>, _>("actor_id")
                .map_err(|error| error.to_string())?,
            row.try_get::<String, _>("event_type")
                .map_err(|error| error.to_string())?,
            row.try_get::<String, _>("resource_type")
                .map_err(|error| error.to_string())?,
            row.try_get::<String, _>("resource_id")
                .map_err(|error| error.to_string())?,
            row.try_get::<String, _>("outcome")
                .map_err(|error| error.to_string())?,
            row.try_get::<String, _>("request_id")
                .map_err(|error| error.to_string())?,
            row.try_get::<Option<String>, _>("remote_addr")
                .map_err(|error| error.to_string())?,
            row.try_get::<String, _>("user_agent")
                .map_err(|error| error.to_string())?,
            &row.try_get::<Option<String>, _>("metadata_text")
                .ok()
                .flatten()
                .unwrap_or_else(|| "{}".to_string()),
            row.try_get::<String, _>("previous_hash")
                .map_err(|error| error.to_string())?,
            &row.try_get::<String, _>("created_text")
                .map_err(|error| error.to_string())?,
        );
        let expected_hash = hex::encode(Sha256::digest(canonical.as_bytes()));
        let stored_previous: String = row
            .try_get("previous_hash")
            .map_err(|error| error.to_string())?;
        let stored_hash: String = row
            .try_get("event_hash")
            .map_err(|error| error.to_string())?;
        if stored_previous != previous_hash || stored_hash != expected_hash {
            return Ok(json!({
                "valid": false,
                "verified_count": verified_count,
                "invalid_event_id": id,
                "expected_previous_hash": previous_hash,
                "stored_previous_hash": stored_previous,
            }));
        }
        previous_hash = stored_hash;
        verified_count += 1;
    }
    Ok(json!({
        "valid": true,
        "verified_count": verified_count,
        "invalid_event_id": Value::Null,
        "head_hash": previous_hash,
    }))
}

#[allow(clippy::too_many_arguments)]
fn canonical_event(
    id: &str,
    tenant_id: Option<&str>,
    project_id: Option<&str>,
    actor_id: Option<i64>,
    event_type: String,
    resource_type: String,
    resource_id: String,
    outcome: String,
    request_id: String,
    remote_addr: Option<String>,
    user_agent: String,
    metadata_text: &str,
    previous_hash: String,
    created_at: &str,
) -> String {
    let metadata = serde_json::from_str::<Value>(metadata_text)
        .map(sort_value)
        .unwrap_or_else(|_| json!({}));
    let mut map: BTreeMap<&str, Value> = BTreeMap::new();
    map.insert("id", json!(id));
    map.insert("tenant_id", json!(tenant_id));
    map.insert("project_id", json!(project_id));
    map.insert("actor_id", json!(actor_id));
    map.insert("event_type", json!(event_type));
    map.insert("resource_type", json!(resource_type));
    map.insert("resource_id", json!(resource_id));
    map.insert("outcome", json!(outcome));
    map.insert("request_id", json!(request_id));
    map.insert("remote_addr", json!(remote_addr));
    map.insert("user_agent", json!(user_agent));
    map.insert("metadata", metadata);
    map.insert("previous_hash", json!(previous_hash));
    map.insert("created_at", json!(canonical_timestamp(created_at)));
    serde_json::to_string(&map).unwrap_or_default()
}

fn sort_value(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<String, Value> = map
                .into_iter()
                .map(|(key, value)| (key, sort_value(value)))
                .collect();
            Value::Object(sorted.into_iter().collect::<Map<String, Value>>())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(sort_value).collect()),
        other => other,
    }
}

fn canonical_timestamp(value: &str) -> String {
    for format in ["%Y-%m-%dT%H:%M:%S%.fZ", "%Y-%m-%d %H:%M:%S%.f"] {
        if let Ok(timestamp) = NaiveDateTime::parse_from_str(value, format) {
            return format_python_timestamp(timestamp, 0);
        }
    }
    if let Ok(timestamp) = chrono::DateTime::parse_from_rfc3339(value) {
        return format_python_timestamp(
            timestamp.naive_utc(),
            timestamp.offset().local_minus_utc(),
        );
    }
    value.to_string()
}

fn format_python_timestamp(timestamp: NaiveDateTime, offset_seconds: i32) -> String {
    let base = timestamp.format("%Y-%m-%dT%H:%M:%S").to_string();
    let micros = timestamp.and_utc().timestamp_subsec_micros();
    let offset = if offset_seconds == 0 {
        "+00:00".to_string()
    } else {
        let minutes = offset_seconds / 60;
        format!(
            "{}{:02}:{:02}",
            if minutes >= 0 { "+" } else { "-" },
            minutes.abs() / 60,
            minutes.abs() % 60
        )
    };
    if micros == 0 {
        format!("{base}{offset}")
    } else {
        format!("{base}.{micros:06}{offset}")
    }
}

#[derive(Default)]
struct AuditFilters {
    q: Option<String>,
    outcome: Option<String>,
    from: Option<String>,
    to: Option<String>,
}

fn like_pattern(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 2);
    escaped.push('%');
    for character in value.chars() {
        if matches!(character, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped.push('%');
    escaped
}

fn audit_filters(query: &AuditQuery) -> Result<AuditFilters, Response> {
    let q = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if let Some(value) = q.as_deref() {
        if value.chars().count() > 120 || value.chars().any(char::is_control) {
            return Err(bad_request(
                "q must be 1-120 characters without control characters.",
            ));
        }
    }
    let outcome = query
        .outcome
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if let Some(value) = outcome.as_deref() {
        if value.len() > 40
            || !value.chars().all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '_' | '-')
            })
        {
            return Err(bad_request("outcome contains unsupported characters."));
        }
    }
    let from = query
        .from
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let to = query
        .to
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    for value in [from, to].into_iter().flatten() {
        if chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").is_err() {
            return Err(bad_request("from and to must use YYYY-MM-DD."));
        }
    }
    if let (Some(from), Some(to)) = (from, to) {
        if from > to {
            return Err(bad_request("from must not be after to."));
        }
    }
    Ok(AuditFilters {
        q,
        outcome,
        from: from.map(str::to_string),
        to: to.map(str::to_string),
    })
}

fn audit_window(query: &AuditQuery) -> Result<(i64, i64), Response> {
    let limit = match query.limit.as_deref() {
        Some(value) => value
            .parse::<i64>()
            .map_err(|_| bad_request("limit and offset must be integers."))?,
        None => 50,
    };
    let offset = match query.offset.as_deref() {
        Some(value) => value
            .parse::<i64>()
            .map_err(|_| bad_request("limit and offset must be integers."))?,
        None => 0,
    };
    if !(1..=100).contains(&limit) || offset < 0 {
        return Err(bad_request(
            "limit must be 1–100 and offset must be non-negative.",
        ));
    }
    Ok((limit, offset))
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
            tracing::error!(%message, "rust audit api could not resolve the session");
            Err(unavailable())
        }
    }
}

fn bad_request(message: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"detail": message}))).into_response()
}

fn not_found(message: &str) -> Response {
    (StatusCode::NOT_FOUND, Json(json!({"detail": message}))).into_response()
}

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"detail": "The service is temporarily unavailable."})),
    )
        .into_response()
}

fn database_error(error: sqlx::Error) -> Response {
    tracing::error!(%error, "rust audit api database operation failed");
    unavailable()
}

fn database_error_message(message: String) -> Response {
    tracing::error!(%message, "rust audit api database operation failed");
    unavailable()
}
