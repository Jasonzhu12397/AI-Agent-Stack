//! In-app notification inbox.
//!
//! The console stores a `notification-delivery` preference per user; until now
//! nothing produced the in-app half of it. Tasks that fail now record a row
//! here for their creator, so the bell has a real source and the preference can
//! actually suppress or allow those rows.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use sqlx::{AnyPool, Row};

use crate::context::{authenticate, AuthError};
use crate::proxy::AppState;

/// Read the `in_app` flag from the requesting user's delivery preference.
/// A missing or unreadable preference keeps the default of `true`.
pub async fn allows_in_app(pool: &AnyPool, user_id: i64) -> bool {
    let row = sqlx::query(
        "SELECT CAST(\"values\" AS TEXT) AS values_text FROM core_userpreference \
         WHERE user_id = ? AND namespace = 'notification-delivery' LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await;
    let Ok(Some(row)) = row else {
        return true;
    };
    let text: Option<String> = row.try_get("values_text").ok();
    let Some(text) = text else {
        return true;
    };
    serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|value| value.get("in_app").and_then(Value::as_bool))
        .unwrap_or(true)
}

/// Write one inbox row when the user still accepts in-app delivery.
pub struct Notice<'a> {
    pub tenant_id: &'a str,
    pub project_id: Option<&'a str>,
    pub user_id: i64,
    pub kind: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    pub link: &'a str,
}

pub async fn record(pool: &AnyPool, notice: Notice<'_>) -> Result<bool, String> {
    if !allows_in_app(pool, notice.user_id).await {
        return Ok(false);
    }
    let now: String = sqlx::query_scalar("SELECT CAST(CURRENT_TIMESTAMP AS TEXT)")
        .fetch_one(pool)
        .await
        .map_err(|error| error.to_string())?;
    sqlx::query(
        "INSERT INTO core_inboxnotification \
         (id, tenant_id, project_id, user_id, kind, title, body, link, read_at, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, NULL, ?)",
    )
    .bind(uuid::Uuid::new_v4().simple().to_string())
    .bind(notice.tenant_id)
    .bind(notice.project_id)
    .bind(notice.user_id)
    .bind(notice.kind)
    .bind(truncate(notice.title, 200))
    .bind(notice.body)
    .bind(notice.link)
    .bind(&now)
    .execute(pool)
    .await
    .map_err(|error| error.to_string())?;
    Ok(true)
}

fn truncate(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

pub async fn list(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let user = match authenticate(pool, &headers).await {
        Ok(user) => user,
        Err(AuthError::Unauthenticated(message)) => {
            return (StatusCode::UNAUTHORIZED, Json(json!({"detail": message}))).into_response()
        }
        Err(AuthError::Unavailable(message)) => {
            tracing::error!(%message, "the inbox could not resolve the session");
            return unavailable();
        }
    };
    let rows = sqlx::query(
        "SELECT CAST(id AS TEXT) AS id, CAST(tenant_id AS TEXT) AS tenant_id, \
         CAST(project_id AS TEXT) AS project_id, kind, title, body, link, \
         CAST(created_at AS TEXT) AS created_at, \
         CASE WHEN read_at IS NULL THEN 0 ELSE 1 END AS is_read \
         FROM core_inboxnotification WHERE user_id = ? \
         ORDER BY created_at DESC LIMIT 50",
    )
    .bind(user.id)
    .fetch_all(pool)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => {
            tracing::error!(%error, "the inbox query failed");
            return unavailable();
        }
    };
    let results: Vec<Value> = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.try_get::<String, _>("id").unwrap_or_default(),
                "tenant_id": row.try_get::<Option<String>, _>("tenant_id").ok().flatten(),
                "project_id": row.try_get::<Option<String>, _>("project_id").ok().flatten(),
                "kind": row.try_get::<String, _>("kind").unwrap_or_default(),
                "title": row.try_get::<String, _>("title").unwrap_or_default(),
                "body": row.try_get::<String, _>("body").unwrap_or_default(),
                "link": row.try_get::<String, _>("link").unwrap_or_default(),
                "created_at": row.try_get::<String, _>("created_at").unwrap_or_default(),
                "is_read": row.try_get::<i64, _>("is_read").unwrap_or_default() != 0,
            })
        })
        .collect();
    let unread = results
        .iter()
        .filter(|item| item.get("is_read").and_then(Value::as_bool) != Some(true))
        .count();
    Json(json!({"results": results, "unread": unread})).into_response()
}

pub async fn mark_read(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let user = match authenticate(pool, &headers).await {
        Ok(user) => user,
        Err(AuthError::Unauthenticated(message)) => {
            return (StatusCode::UNAUTHORIZED, Json(json!({"detail": message}))).into_response()
        }
        Err(AuthError::Unavailable(_)) => return unavailable(),
    };
    match sqlx::query(
        "UPDATE core_inboxnotification SET read_at = CURRENT_TIMESTAMP \
         WHERE CAST(id AS TEXT) = ? AND user_id = ?",
    )
    .bind(&id)
    .bind(user.id)
    .execute(pool)
    .await
    {
        Ok(result) if result.rows_affected() == 1 => {
            Json(json!({"id": id, "is_read": true})).into_response()
        }
        Ok(_) => not_found(),
        Err(error) => {
            tracing::error!(%error, "marking a notification read failed");
            unavailable()
        }
    }
}

pub async fn mark_all_read(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let user = match authenticate(pool, &headers).await {
        Ok(user) => user,
        Err(AuthError::Unauthenticated(message)) => {
            return (StatusCode::UNAUTHORIZED, Json(json!({"detail": message}))).into_response()
        }
        Err(AuthError::Unavailable(_)) => return unavailable(),
    };
    match sqlx::query(
        "UPDATE core_inboxnotification SET read_at = CURRENT_TIMESTAMP \
         WHERE user_id = ? AND read_at IS NULL",
    )
    .bind(user.id)
    .execute(pool)
    .await
    {
        Ok(result) => Json(json!({"marked": result.rows_affected()})).into_response(),
        Err(error) => {
            tracing::error!(%error, "marking every notification read failed");
            unavailable()
        }
    }
}

fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({"detail": "No such notification."})),
    )
        .into_response()
}

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"code": "SERVICE_UNAVAILABLE", "detail": "The inbox store is unavailable."})),
    )
        .into_response()
}
