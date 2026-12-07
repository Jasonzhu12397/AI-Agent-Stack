//! Read-only catalog of reviewed node-files bundles.
//!
//! Node-files are OS packages, like kubeadm and kubelet. The node image bakes
//! the reviewed archive into `/node_files`; this module only lists the digest
//! metadata operators dispatch. There is no upload, delete, build-lock,
//! ticket or archive-download route.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use sqlx::Row;

use crate::proxy::AppState;

fn fail(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message}})),
    )
        .into_response()
}

fn unavailable() -> Response {
    fail(
        StatusCode::SERVICE_UNAVAILABLE,
        "UNAVAILABLE",
        "Database unavailable.",
    )
}

fn safe_segment(value: &str) -> bool {
    (8..=64).contains(&value.len())
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

#[allow(clippy::result_large_err)]
async fn editor(
    state: &AppState,
    headers: &HeaderMap,
    tenant_id: &str,
    project_id: &str,
) -> Result<(sqlx::AnyPool, i64), Response> {
    let user = crate::billing_api::require_user(state, headers).await?;
    let pool = state.identity_pool.as_ref().ok_or_else(unavailable)?;
    let allowed = crate::tenancy::project_editor(pool, tenant_id, project_id, user.id)
        .await
        .unwrap_or(false);
    if !allowed {
        if crate::billing_api::tenant_admin(pool, tenant_id, user.id)
            .await
            .unwrap_or(false)
        {
            return Ok((pool.clone(), user.id));
        }
        return Err(fail(
            StatusCode::FORBIDDEN,
            "PERMISSION_DENIED",
            "Project editor permission required.",
        ));
    }
    Ok((pool.clone(), user.id))
}

#[allow(clippy::result_large_err)]
async fn member(
    state: &AppState,
    headers: &HeaderMap,
    tenant_id: &str,
    project_id: &str,
) -> Result<sqlx::AnyPool, Response> {
    let user = crate::billing_api::require_user(state, headers).await?;
    let pool = state.identity_pool.as_ref().ok_or_else(unavailable)?;
    if !crate::tenancy::project_access(pool, tenant_id, project_id, user.id)
        .await
        .unwrap_or(false)
    {
        return Err(fail(
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
            "Project not found.",
        ));
    }
    Ok(pool.clone())
}

fn summary(row: &sqlx::any::AnyRow) -> Value {
    json!({
        "id": row.try_get::<String, _>("id").unwrap_or_default(),
        "name": row.try_get::<String, _>("name").unwrap_or_default(),
        "version": row.try_get::<String, _>("version").unwrap_or_default(),
        "sha256": row.try_get::<String, _>("sha256").unwrap_or_default(),
        "size_bytes": row.try_get::<i64, _>("size_bytes").unwrap_or(0),
        "created_at": row.try_get::<String, _>("created_at").unwrap_or_default(),
    })
}

pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
) -> Response {
    if !safe_segment(&tenant_id) || !safe_segment(&project_id) {
        return fail(
            StatusCode::BAD_REQUEST,
            "INVALID_SCOPE",
            "Invalid project scope.",
        );
    }
    let pool = match member(&state, &headers, &tenant_id, &project_id).await {
        Ok(pool) => pool,
        Err(response) => return response,
    };
    let rows = match sqlx::query(
        "SELECT CAST(id AS TEXT) AS id, name, version, sha256, CAST(size_bytes AS INTEGER) AS size_bytes, \
         CAST(created_at AS TEXT) AS created_at FROM core_nodebundle \
         WHERE tenant_id = ? AND project_id = ? ORDER BY created_at DESC",
    )
    .bind(&tenant_id)
    .bind(&project_id)
    .fetch_all(&pool)
    .await
    {
        Ok(rows) => rows,
        Err(error) => return fail(StatusCode::SERVICE_UNAVAILABLE, "DATABASE_ERROR", &error.to_string()),
    };
    let results: Vec<Value> = rows.iter().map(summary).collect();
    Json(json!({"count": results.len(), "results": results})).into_response()
}

#[derive(serde::Deserialize)]
pub struct RegisterBody {
    name: String,
    version: String,
    sha256: String,
    size_bytes: Option<i64>,
}

/// Record a reviewed digest that the release pipeline baked into the OS image.
///
/// This registers metadata only: no archive is uploaded, stored or served. The
/// node reads the digest from its own image, and the catalog exists so operators
/// can dispatch it and see which hosts carry it.
pub async fn register(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
    Json(body): Json<RegisterBody>,
) -> Response {
    if !safe_segment(&tenant_id) || !safe_segment(&project_id) {
        return fail(
            StatusCode::BAD_REQUEST,
            "INVALID_SCOPE",
            "Invalid project scope.",
        );
    }
    let name = body.name.trim();
    let version = body.version.trim();
    if name.is_empty()
        || name.len() > 120
        || version.is_empty()
        || version.len() > 40
        || !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | ' '))
        || !version
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    {
        return fail(
            StatusCode::BAD_REQUEST,
            "INVALID_BUNDLE",
            "Name and version must be 1-120/1-40 characters of letters, digits, dot, dash or underscore.",
        );
    }
    let digest = body.sha256.trim().to_ascii_lowercase();
    if digest.len() != 64 || !digest.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return fail(
            StatusCode::BAD_REQUEST,
            "INVALID_DIGEST",
            "sha256 must be a 64-character hex digest.",
        );
    }
    let size_bytes = body.size_bytes.unwrap_or(0);
    if size_bytes < 0 {
        return fail(
            StatusCode::BAD_REQUEST,
            "INVALID_BUNDLE",
            "size_bytes must not be negative.",
        );
    }
    let (pool, user_id) = match editor(&state, &headers, &tenant_id, &project_id).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let id = uuid::Uuid::new_v4().simple().to_string();
    let insert = sqlx::query(
        "INSERT INTO core_nodebundle \
         (id, tenant_id, project_id, name, version, sha256, size_bytes, storage_path, created_by_id, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, 'image-baked', ?, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
    )
    .bind(&id)
    .bind(&tenant_id)
    .bind(&project_id)
    .bind(name)
    .bind(version)
    .bind(&digest)
    .bind(size_bytes)
    .bind(user_id)
    .execute(&pool)
    .await;
    if let Err(error) = insert {
        let message = error.to_string();
        if message.contains("UNIQUE") || message.contains("unique") {
            return fail(
                StatusCode::CONFLICT,
                "BUNDLE_EXISTS",
                "This name and version already exist in the project.",
            );
        }
        return fail(StatusCode::SERVICE_UNAVAILABLE, "DATABASE_ERROR", &message);
    }
    let _ = crate::audit::record_event(
        &pool,
        state.config.database_url.as_deref().unwrap_or(""),
        crate::audit::AuditEvent {
            tenant_id: Some(tenant_id.as_str()),
            project_id: Some(project_id.as_str()),
            event_type: "node_bundle.registered",
            resource_type: "node_bundle",
            resource_id: id.as_str(),
            outcome: "success",
            actor_id: Some(user_id),
            request_id: "",
            remote_addr: None,
            user_agent: "",
            metadata: json!({"name": name, "version": version, "sha256": digest, "size_bytes": size_bytes}),
        },
    )
    .await;
    Json(json!({
        "id": id,
        "name": name,
        "version": version,
        "sha256": digest,
        "size_bytes": size_bytes,
    }))
    .into_response()
}
