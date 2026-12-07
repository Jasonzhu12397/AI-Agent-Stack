//! Reviewed node-files bundles served to EPH and Target Agents.
//!
//! The platform never executes a bundle. It stores a digest-pinned tar.gz,
//! lists it for operators, and issues a short-lived signed download URL that
//! the Agent verifies again against the digest in its command payload.

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use chrono::Utc;
use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::path::{Path as FsPath, PathBuf};

use crate::proxy::AppState;

const MAX_ARCHIVE_BYTES: usize = 16 * 1024 * 1024;
const MAX_BASE64_CHARS: usize = 24 * 1024 * 1024;
const TICKET_SECONDS: i64 = 600;
const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];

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
        // A tenant administrator may manage the project without membership.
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

/// Export a digest-pinned image build lockfile.
///
/// The image builder must not trust a moving registry listing: this response
/// names every reviewed bundle, its SHA-256 and a short-lived signed archive
/// URL. The build verifies each digest again before installing it.
pub async fn lockfile(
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
    let pool = match editor(&state, &headers, &tenant_id, &project_id).await {
        Ok((pool, _)) => pool,
        Err(response) => return response,
    };
    let Some(secret) = state.config.platform_secret_key.as_deref() else {
        return fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "SIGNING_KEY_MISSING",
            "The platform signing key is not configured.",
        );
    };
    let rows = match sqlx::query(
        "SELECT CAST(id AS TEXT) AS id, name, version, sha256          FROM core_nodebundle WHERE tenant_id = ? AND project_id = ? ORDER BY created_at ASC",
    )
    .bind(&tenant_id)
    .bind(&project_id)
    .fetch_all(&pool)
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            return fail(StatusCode::SERVICE_UNAVAILABLE, "DATABASE_ERROR", &error.to_string())
        }
    };
    let bundles: Vec<Value> = rows
        .iter()
        .map(|row| {
            let id = row.try_get::<String, _>("id").unwrap_or_default();
            let name = row.try_get::<String, _>("name").unwrap_or_default();
            let version = row.try_get::<String, _>("version").unwrap_or_default();
            let (url, expires) = issue_download_ticket(secret, &id);
            json!({
                "id": id,
                "name": name,
                "version": version,
                "sha256": row.try_get::<String, _>("sha256").unwrap_or_default(),
                "archive": archive_filename(&name, &version),
                "download_url": url,
                "expires_at": expires,
            })
        })
        .collect();
    Json(json!({
        "format": "ai-agent-stack-node-image-lock/v1",
        "tenant_id": tenant_id,
        "project_id": project_id,
        "generated_at": Utc::now().to_rfc3339(),
        "bundles": bundles,
    }))
    .into_response()
}

#[derive(Deserialize)]
pub struct UploadBody {
    name: String,
    version: String,
    sha256: String,
    archive_base64: String,
}

pub async fn upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
    Json(body): Json<UploadBody>,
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
    let expected = body.sha256.trim().to_ascii_lowercase();
    if expected.len() != 64 || !expected.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return fail(
            StatusCode::BAD_REQUEST,
            "INVALID_DIGEST",
            "sha256 must be a 64-character hex digest.",
        );
    }
    if body.archive_base64.len() > MAX_BASE64_CHARS {
        return fail(
            StatusCode::PAYLOAD_TOO_LARGE,
            "ARCHIVE_TOO_LARGE",
            "The bundle archive exceeds 16 MiB.",
        );
    }
    let bytes =
        match base64::engine::general_purpose::STANDARD.decode(body.archive_base64.as_bytes()) {
            Ok(bytes) => bytes,
            Err(_) => {
                return fail(
                    StatusCode::BAD_REQUEST,
                    "INVALID_ARCHIVE",
                    "archive_base64 is not valid base64.",
                )
            }
        };
    if bytes.is_empty() || bytes.len() > MAX_ARCHIVE_BYTES || !bytes.starts_with(&GZIP_MAGIC) {
        return fail(
            StatusCode::BAD_REQUEST,
            "INVALID_ARCHIVE",
            "The bundle must be a non-empty gzip-compressed tar archive of at most 16 MiB.",
        );
    }
    let actual = hex::encode(Sha256::digest(&bytes));
    if actual != expected {
        return fail(
            StatusCode::BAD_REQUEST,
            "DIGEST_MISMATCH",
            &format!("Archive digest is {actual}, not the reviewed digest."),
        );
    }
    let (pool, user_id) = match editor(&state, &headers, &tenant_id, &project_id).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let id = uuid::Uuid::new_v4().simple().to_string();
    let root = FsPath::new(&state.config.media_root).join("node-bundles");
    let directory = root.join(&tenant_id);
    if let Err(error) = std::fs::create_dir_all(&directory) {
        return fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "STORAGE_ERROR",
            &error.to_string(),
        );
    }
    let path = directory.join(format!("{id}.tar.gz"));
    if let Err(error) = std::fs::write(&path, &bytes) {
        return fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "STORAGE_ERROR",
            &error.to_string(),
        );
    }
    let insert = sqlx::query(
        "INSERT INTO core_nodebundle \
         (id, tenant_id, project_id, name, version, sha256, size_bytes, storage_path, created_by_id, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
    )
    .bind(&id)
    .bind(&tenant_id)
    .bind(&project_id)
    .bind(name)
    .bind(version)
    .bind(&actual)
    .bind(bytes.len() as i64)
    .bind(path.to_string_lossy().to_string())
    .bind(user_id)
    .execute(&pool)
    .await;
    if let Err(error) = insert {
        let _ = std::fs::remove_file(&path);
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
            event_type: "node_bundle.uploaded",
            resource_type: "node_bundle",
            resource_id: id.as_str(),
            outcome: "success",
            actor_id: Some(user_id),
            request_id: "",
            remote_addr: None,
            user_agent: "",
            metadata: json!({"name": name, "version": version, "sha256": actual, "size_bytes": bytes.len()}),
        },
    )
    .await;
    Json(json!({
        "id": id,
        "name": name,
        "version": version,
        "sha256": actual,
        "size_bytes": bytes.len(),
        "created_at": Utc::now().format("%Y-%m-%d %H:%M:%S").to_string(),
    }))
    .into_response()
}

pub async fn delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id, bundle_id)): Path<(String, String, String)>,
) -> Response {
    let (pool, user_id) = match editor(&state, &headers, &tenant_id, &project_id).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let path: Option<String> = match sqlx::query_scalar(
        "SELECT storage_path FROM core_nodebundle WHERE CAST(id AS TEXT) = ? AND tenant_id = ? AND project_id = ?",
    )
    .bind(&bundle_id)
    .bind(&tenant_id)
    .bind(&project_id)
    .fetch_optional(&pool)
    .await
    {
        Ok(value) => value,
        Err(error) => return fail(StatusCode::SERVICE_UNAVAILABLE, "DATABASE_ERROR", &error.to_string()),
    };
    let Some(path) = path else {
        return fail(StatusCode::NOT_FOUND, "NOT_FOUND", "Bundle not found.");
    };
    if let Err(error) = sqlx::query(
        "DELETE FROM core_nodebundle WHERE CAST(id AS TEXT) = ? AND tenant_id = ? AND project_id = ?",
    )
    .bind(&bundle_id)
    .bind(&tenant_id)
    .bind(&project_id)
    .execute(&pool)
    .await
    {
        return fail(StatusCode::SERVICE_UNAVAILABLE, "DATABASE_ERROR", &error.to_string());
    }
    let _ = std::fs::remove_file(path);
    let _ = crate::audit::record_event(
        &pool,
        state.config.database_url.as_deref().unwrap_or(""),
        crate::audit::AuditEvent {
            tenant_id: Some(tenant_id.as_str()),
            project_id: Some(project_id.as_str()),
            event_type: "node_bundle.deleted",
            resource_type: "node_bundle",
            resource_id: bundle_id.as_str(),
            outcome: "success",
            actor_id: Some(user_id),
            request_id: "",
            remote_addr: None,
            user_agent: "",
            metadata: json!({}),
        },
    )
    .await;
    Json(json!({"id": bundle_id, "deleted": true})).into_response()
}

pub fn issue_download_ticket(secret: &str, bundle_id: &str) -> (String, i64) {
    let expires = Utc::now().timestamp() + TICKET_SECONDS;
    let signature = ticket_signature(secret, bundle_id, expires);
    let url = format!(
        "{}/api/v1/node-bundles/{bundle_id}/download/?expires={expires}&signature={signature}",
        public_base()
    );
    (url, expires)
}

fn public_base() -> String {
    std::env::var("PLATFORM_PUBLIC_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:18080".to_string())
        .trim_end_matches('/')
        .to_string()
}

fn ticket_signature(secret: &str, bundle_id: &str, expires: i64) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key");
    mac.update(format!("node-bundle:{bundle_id}:{expires}").as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

pub async fn ticket(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id, bundle_id)): Path<(String, String, String)>,
) -> Response {
    let (pool, _) = match editor(&state, &headers, &tenant_id, &project_id).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let row = match sqlx::query(
        "SELECT sha256, CAST(size_bytes AS INTEGER) AS size_bytes, name, version \
         FROM core_nodebundle WHERE CAST(id AS TEXT) = ? AND tenant_id = ? AND project_id = ?",
    )
    .bind(&bundle_id)
    .bind(&tenant_id)
    .bind(&project_id)
    .fetch_optional(&pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return fail(StatusCode::NOT_FOUND, "NOT_FOUND", "Bundle not found."),
        Err(error) => {
            return fail(
                StatusCode::SERVICE_UNAVAILABLE,
                "DATABASE_ERROR",
                &error.to_string(),
            )
        }
    };
    let Some(secret) = state.config.platform_secret_key.as_deref() else {
        return fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "SIGNING_KEY_MISSING",
            "The platform signing key is not configured.",
        );
    };
    let (url, expires) = issue_download_ticket(secret, &bundle_id);
    Json(json!({
        "bundle_id": bundle_id,
        "name": row.try_get::<String, _>("name").unwrap_or_default(),
        "version": row.try_get::<String, _>("version").unwrap_or_default(),
        "sha256": row.try_get::<String, _>("sha256").unwrap_or_default(),
        "size_bytes": row.try_get::<i64, _>("size_bytes").unwrap_or(0),
        "download_url": url,
        "expires_at": expires,
    }))
    .into_response()
}

#[derive(Deserialize)]
pub struct TicketQuery {
    expires: i64,
    signature: String,
}

pub async fn download(
    State(state): State<AppState>,
    Path(bundle_id): Path<String>,
    Query(query): Query<TicketQuery>,
) -> Response {
    if query.expires < Utc::now().timestamp() || query.expires > Utc::now().timestamp() + 900 {
        return fail(
            StatusCode::FORBIDDEN,
            "TICKET_EXPIRED",
            "Download ticket is expired.",
        );
    }
    let Some(secret) = state.config.platform_secret_key.as_deref() else {
        return fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "SIGNING_KEY_MISSING",
            "The platform signing key is not configured.",
        );
    };
    let mut mac = match Hmac::<Sha256>::new_from_slice(secret.as_bytes()) {
        Ok(mac) => mac,
        Err(_) => {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "SIGNING_ERROR",
                "Signing key is invalid.",
            )
        }
    };
    mac.update(format!("node-bundle:{bundle_id}:{}", query.expires).as_bytes());
    let expected = hex::encode(mac.finalize().into_bytes());
    if !constant_time_eq(expected.as_bytes(), query.signature.as_bytes()) {
        return fail(
            StatusCode::FORBIDDEN,
            "TICKET_INVALID",
            "Download ticket is invalid.",
        );
    }
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let row = match sqlx::query(
        "SELECT name, version, storage_path, CAST(size_bytes AS INTEGER) AS size_bytes FROM core_nodebundle \
         WHERE CAST(id AS TEXT) = ? LIMIT 1",
    )
    .bind(&bundle_id)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return fail(StatusCode::NOT_FOUND, "NOT_FOUND", "Bundle not found."),
        Err(error) => return fail(StatusCode::SERVICE_UNAVAILABLE, "DATABASE_ERROR", &error.to_string()),
    };
    let path = PathBuf::from(row.try_get::<String, _>("storage_path").unwrap_or_default());
    let media_root = FsPath::new(&state.config.media_root);
    let inside = path
        .canonicalize()
        .ok()
        .zip(media_root.canonicalize().ok())
        .is_some_and(|(path, root)| path.starts_with(root));
    if !inside {
        return fail(
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
            "Bundle file is missing.",
        );
    }
    let data = match std::fs::read(&path) {
        Ok(data) => data,
        Err(_) => {
            return fail(
                StatusCode::NOT_FOUND,
                "NOT_FOUND",
                "Bundle file is missing.",
            )
        }
    };
    let mut response = (StatusCode::OK, Body::from(data)).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/gzip"),
    );
    let filename = archive_filename(
        &row.try_get::<String, _>("name").unwrap_or_default(),
        &row.try_get::<String, _>("version").unwrap_or_default(),
    );
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        header::HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
            .unwrap_or_else(|_| {
                header::HeaderValue::from_static("attachment; filename=\"node-bundle.tar.gz\"")
            }),
    );
    response
}

fn archive_filename(name: &str, version: &str) -> String {
    let clean = |value: &str| {
        value
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_'))
            .collect::<String>()
            .trim_matches('.')
            .to_string()
    };
    let name = clean(name);
    let version = clean(version);
    let name = if name.is_empty() {
        "node-bundle".to_string()
    } else {
        name
    };
    let version = if version.is_empty() {
        "archive".to_string()
    } else {
        version
    };
    format!("{name}-{version}.tar.gz")
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right) {
        diff |= a ^ b;
    }
    diff == 0
}
