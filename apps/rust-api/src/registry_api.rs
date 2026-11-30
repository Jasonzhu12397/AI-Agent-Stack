//! Central container image registry: register, scan, sign, promote and pull.
//!
//! Deployments reference a digest only; a tag can move and is rejected on write.
//! The catalog is the single source agents read when they build pull refs.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Map, Value};
use sqlx::{AnyPool, Row};
use std::collections::HashMap;

const CATEGORIES: [&str; 7] = [
    "platform",
    "agent",
    "infrastructure",
    "kubernetes",
    "network",
    "observability",
    "workload",
];
const STATUSES: [&str; 5] = ["building", "scanning", "ready", "blocked", "retired"];
const SCAN_STATUSES: [&str; 3] = ["pending", "passed", "failed"];
const STAGES: [&str; 3] = ["dev", "staging", "production"];

fn registry_host() -> String {
    std::env::var("PLATFORM_REGISTRY_HOST")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "registry.ai-agent-stack.internal".to_string())
}

fn fail(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message}})),
    )
        .into_response()
}

#[allow(clippy::result_large_err)]
async fn authorized(
    state: &crate::proxy::AppState,
    headers: &HeaderMap,
    tenant_id: &str,
    project_id: &str,
) -> Result<(sqlx::AnyPool, i64), Response> {
    let user = crate::billing_api::require_user(state, headers).await?;
    let pool = state.identity_pool.as_ref().ok_or_else(|| {
        fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            "Database unavailable.",
        )
    })?;
    let allowed = crate::tenancy::project_access(pool, tenant_id, project_id, user.id)
        .await
        .unwrap_or(false);
    if !allowed {
        return Err(fail(
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
            "Project not found.",
        ));
    }
    Ok((pool.clone(), user.id))
}

#[allow(clippy::result_large_err)]
async fn authorized_editor(
    state: &crate::proxy::AppState,
    headers: &HeaderMap,
    tenant_id: &str,
    project_id: &str,
) -> Result<(sqlx::AnyPool, i64), Response> {
    let user = crate::billing_api::require_user(state, headers).await?;
    let pool = state.identity_pool.as_ref().ok_or_else(|| {
        fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            "Database unavailable.",
        )
    })?;
    match crate::tenancy::project_editor(pool, tenant_id, project_id, user.id).await {
        Ok(true) => Ok((pool.clone(), user.id)),
        Ok(false) => Err(fail(
            StatusCode::FORBIDDEN,
            "PERMISSION_DENIED",
            "Project editor permission required.",
        )),
        Err(error) => Err(fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "DATABASE_ERROR",
            &error,
        )),
    }
}

#[allow(clippy::result_large_err)]
async fn find_image(
    pool: &AnyPool,
    project_id: &str,
    image_id: &str,
) -> Result<sqlx::any::AnyRow, Response> {
    let sql = "SELECT image.id, image.name, image.category, image.source_repository, \
         image.build_ref, image.digest, image.size_bytes, image.status, image.stage, \
         image.scan_status, image.scan_findings, image.sbom_ref, image.signed, \
         CAST(image.promoted_at AS TEXT) AS promoted, CAST(image.created_at AS TEXT) AS created, \
         CAST(image.updated_at AS TEXT) AS updated \
         FROM core_registryimage image WHERE CAST(image.project_id AS TEXT) = ? \
         AND CAST(image.id AS TEXT) = ? LIMIT 1";
    sqlx::query(sql)
        .bind(project_id)
        .bind(image_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "NOT_FOUND", "Image not found."))
}

fn boolish(row: &sqlx::any::AnyRow, name: &str) -> bool {
    if let Ok(value) = row.try_get::<bool, _>(name) {
        return value;
    }
    row.try_get::<i64, _>(name)
        .map(|value| value != 0)
        .unwrap_or(false)
}

fn serialize(row: &sqlx::any::AnyRow) -> Value {
    let text = |name: &str| row.try_get::<Option<String>, _>(name).ok().flatten();
    let name = text("name").unwrap_or_default();
    let digest = text("digest").unwrap_or_default();
    json!({
        "id": text("id").unwrap_or_default(),
        "name": name,
        "category": text("category").unwrap_or_default(),
        "source_repository": text("source_repository").unwrap_or_default(),
        "build_ref": text("build_ref").unwrap_or_default(),
        "digest": digest,
        "internal_ref": format!("{}/{}@{}", registry_host(), name, digest),
        "size_bytes": row.try_get::<i64, _>("size_bytes").unwrap_or(0),
        "status": text("status").unwrap_or_default(),
        "stage": text("stage").unwrap_or_default(),
        "scan_status": text("scan_status").unwrap_or_default(),
        "scan_findings": row.try_get::<i64, _>("scan_findings").unwrap_or(0),
        "sbom_ref": text("sbom_ref").unwrap_or_default(),
        "signed": boolish(row, "signed"),
        "promoted_at": text("promoted").map(Value::String).unwrap_or(Value::Null),
        "created_at": text("created").map(Value::String).unwrap_or(Value::Null),
        "updated_at": text("updated").map(Value::String).unwrap_or(Value::Null),
    })
}

async fn log_event(
    pool: &AnyPool,
    image_id: &str,
    action: &str,
    actor: i64,
    detail: Value,
    now: &str,
) -> Result<(), String> {
    let sql = format!(
        "INSERT INTO core_registryevent (id, image_id, action, detail, created_at, actor_id) \
         VALUES (?, ?, ?, ?, {now}, ?)"
    );
    sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(image_id)
        .bind(action)
        .bind(serde_json::to_string(&detail).unwrap_or_else(|_| "{}".to_string()))
        .bind(actor)
        .execute(pool)
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
}

#[allow(clippy::too_many_arguments)]
async fn audit(
    state: &crate::proxy::AppState,
    pool: &AnyPool,
    tenant_id: &str,
    project_id: &str,
    actor: i64,
    action: &str,
    image_id: &str,
    metadata: Value,
) {
    let _ = crate::audit::record_event(
        pool,
        state.config.database_url.as_deref().unwrap_or(""),
        crate::audit::AuditEvent {
            tenant_id: Some(tenant_id),
            project_id: Some(project_id),
            event_type: action,
            resource_type: "registry_image",
            resource_id: image_id,
            outcome: "success",
            actor_id: Some(actor),
            request_id: "",
            remote_addr: None,
            user_agent: "",
            metadata,
        },
    )
    .await;
}

pub async fn list_images(
    State(state): State<crate::proxy::AppState>,
    Path((tenant_id, project_id)): Path<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let (pool, _) = match authorized(&state, &headers, &tenant_id, &project_id).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let mut sql = String::from(
        "SELECT image.id, image.name, image.category, image.source_repository, image.build_ref, \
         image.digest, image.size_bytes, image.status, image.stage, image.scan_status, \
         image.scan_findings, image.sbom_ref, image.signed, \
         CAST(image.promoted_at AS TEXT) AS promoted, CAST(image.created_at AS TEXT) AS created, \
         CAST(image.updated_at AS TEXT) AS updated \
         FROM core_registryimage image WHERE CAST(image.project_id AS TEXT) = ?",
    );
    let mut filters = Vec::new();
    for key in ["category", "stage", "status"] {
        if query.contains_key(key) {
            sql.push_str(&format!(" AND image.{key} = ?"));
            filters.push(query[key].clone());
        }
    }
    sql.push_str(" ORDER BY image.category, image.name, image.created_at DESC");
    let mut request = sqlx::query(sqlx::AssertSqlSafe((sql).to_string())).bind(&project_id);
    for filter in &filters {
        request = request.bind(filter);
    }
    let rows = match request.fetch_all(&pool).await {
        Ok(rows) => rows,
        Err(error) => {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "DATABASE_ERROR",
                &error.to_string(),
            )
        }
    };
    let images: Vec<Value> = rows.iter().map(serialize).collect();
    Json(json!({"images": images})).into_response()
}

pub async fn create_image(
    State(state): State<crate::proxy::AppState>,
    Path((tenant_id, project_id)): Path<(String, String)>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let (pool, user_id) = match authorized_editor(&state, &headers, &tenant_id, &project_id).await {
        Ok(value) => value,
        Err(response) => return response,
    };

    let name = payload
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let digest = payload
        .get("digest")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let category = payload
        .get("category")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_lowercase();
    if name.is_empty() {
        return fail(
            StatusCode::BAD_REQUEST,
            "REGISTRY_NAME_REQUIRED",
            "Image name is required",
        );
    }
    if !CATEGORIES.contains(&category.as_str()) {
        return fail(
            StatusCode::BAD_REQUEST,
            "REGISTRY_CATEGORY_INVALID",
            "Unknown image category",
        );
    }
    let valid_digest = digest
        .strip_prefix("sha256:")
        .is_some_and(|hex| hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()));
    if !valid_digest {
        return fail(
            StatusCode::BAD_REQUEST,
            "REGISTRY_DIGEST_REQUIRED",
            "Deployments must reference an sha256 digest",
        );
    }
    let exists: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM core_registryimage WHERE CAST(project_id AS TEXT) = ? \
         AND name = ? AND digest = ?",
    )
    .bind(&project_id)
    .bind(&name)
    .bind(&digest)
    .fetch_one(&pool)
    .await
    .unwrap_or(0);
    if exists > 0 {
        return fail(
            StatusCode::CONFLICT,
            "REGISTRY_IMAGE_EXISTS",
            "This digest is already registered",
        );
    }
    let image_id = uuid::Uuid::new_v4().to_string();
    let source = payload
        .get("source_repository")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let build_ref = payload
        .get("build_ref")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let size = payload
        .get("size_bytes")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let now = crate::cluster_create_api::now_sql(&state);
    let sql = format!(
        "INSERT INTO core_registryimage (id, tenant_id, project_id, created_by_id, name, category, \
         source_repository, build_ref, digest, size_bytes, status, stage, scan_status, scan_findings, \
         sbom_ref, signed, promoted_at, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'scanning', 'dev', 'pending', 0, '', false, NULL, \
         {now}, {now})"
    );
    let result = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&image_id)
        .bind(&tenant_id)
        .bind(&project_id)
        .bind(user_id)
        .bind(&name)
        .bind(&category)
        .bind(source)
        .bind(build_ref)
        .bind(&digest)
        .bind(size)
        .execute(&pool)
        .await;
    if let Err(error) = result {
        return fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "DATABASE_ERROR",
            &error.to_string(),
        );
    }
    let _ = log_event(
        &pool,
        &image_id,
        "registered",
        user_id,
        json!({"digest": digest}),
        crate::cluster_create_api::now_sql(&state),
    )
    .await;
    audit(
        &state,
        &pool,
        &tenant_id,
        &project_id,
        user_id,
        "registry.image.register",
        &image_id,
        json!({"name": name, "digest": digest}),
    )
    .await;
    match find_image(&pool, &project_id, &image_id).await {
        Ok(row) => (StatusCode::CREATED, Json(serialize(&row))).into_response(),
        Err(response) => response,
    }
}

pub async fn image(
    State(state): State<crate::proxy::AppState>,
    Path((tenant_id, project_id, image_id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    let (pool, _) = match authorized(&state, &headers, &tenant_id, &project_id).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    match find_image(&pool, &project_id, &image_id).await {
        Ok(row) => Json(serialize(&row)).into_response(),
        Err(response) => response,
    }
}

pub async fn scan(
    State(state): State<crate::proxy::AppState>,
    Path((tenant_id, project_id, image_id)): Path<(String, String, String)>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let (pool, user_id) = match authorized_editor(&state, &headers, &tenant_id, &project_id).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    if find_image(&pool, &project_id, &image_id).await.is_err() {
        return fail(StatusCode::NOT_FOUND, "NOT_FOUND", "Image not found.");
    }
    let scan_status = payload
        .get("scan_status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_lowercase();
    if !SCAN_STATUSES.contains(&scan_status.as_str()) {
        return fail(
            StatusCode::BAD_REQUEST,
            "REGISTRY_SCAN_STATUS_INVALID",
            "Unknown scan status",
        );
    }
    let findings = payload.get("findings").and_then(Value::as_i64).unwrap_or(0);
    let sbom = payload
        .get("sbom_ref")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let status = if scan_status == "passed" {
        "ready"
    } else {
        "blocked"
    };
    let now = crate::cluster_create_api::now_sql(&state);
    let sql = format!(
        "UPDATE core_registryimage SET scan_status = ?, scan_findings = ?, \
         sbom_ref = CASE WHEN ? = '' THEN sbom_ref ELSE ? END, status = ?, updated_at = {now} \
         WHERE CAST(id AS TEXT) = ?"
    );
    let result = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&scan_status)
        .bind(findings)
        .bind(&sbom)
        .bind(&sbom)
        .bind(status)
        .bind(&image_id)
        .execute(&pool)
        .await;
    if let Err(error) = result {
        return fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "DATABASE_ERROR",
            &error.to_string(),
        );
    }
    let _ = log_event(
        &pool,
        &image_id,
        "scanned",
        user_id,
        json!({"scan_status": scan_status, "findings": findings}),
        now,
    )
    .await;
    match find_image(&pool, &project_id, &image_id).await {
        Ok(row) => Json(serialize(&row)).into_response(),
        Err(response) => response,
    }
}

pub async fn sign(
    State(state): State<crate::proxy::AppState>,
    Path((tenant_id, project_id, image_id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    let (pool, user_id) = match authorized_editor(&state, &headers, &tenant_id, &project_id).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let row = match find_image(&pool, &project_id, &image_id).await {
        Ok(row) => row,
        Err(response) => return response,
    };
    if row
        .try_get::<Option<String>, _>("scan_status")
        .ok()
        .flatten()
        .as_deref()
        != Some("passed")
    {
        return fail(
            StatusCode::CONFLICT,
            "REGISTRY_SIGN_REQUIRES_SCAN",
            "An image must pass scanning before it can be signed",
        );
    }
    let now = crate::cluster_create_api::now_sql(&state);
    let sql = format!(
        "UPDATE core_registryimage SET signed = true, updated_at = {now} \
         WHERE CAST(id AS TEXT) = ?"
    );
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&image_id)
        .execute(&pool)
        .await
    {
        return fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "DATABASE_ERROR",
            &error.to_string(),
        );
    }
    let _ = log_event(
        &pool,
        &image_id,
        "signed",
        user_id,
        json!({}),
        crate::cluster_create_api::now_sql(&state),
    )
    .await;
    match find_image(&pool, &project_id, &image_id).await {
        Ok(row) => Json(serialize(&row)).into_response(),
        Err(response) => response,
    }
}

pub async fn promote(
    State(state): State<crate::proxy::AppState>,
    Path((tenant_id, project_id, image_id)): Path<(String, String, String)>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let (pool, user_id) = match authorized_editor(&state, &headers, &tenant_id, &project_id).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let row = match find_image(&pool, &project_id, &image_id).await {
        Ok(row) => row,
        Err(response) => return response,
    };
    let target = payload
        .get("stage")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_lowercase();
    if !STAGES.contains(&target.as_str()) {
        return fail(
            StatusCode::BAD_REQUEST,
            "REGISTRY_STAGE_INVALID",
            "Unknown promotion stage",
        );
    }
    let current_stage = row
        .try_get::<Option<String>, _>("stage")
        .ok()
        .flatten()
        .unwrap_or_default();
    let allowed = match target.as_str() {
        "staging" => current_stage == "dev",
        "production" => current_stage == "staging",
        _ => true,
    };
    if !allowed {
        return fail(
            StatusCode::CONFLICT,
            "REGISTRY_PROMOTION_ORDER",
            "Promotion must follow dev, staging, production",
        );
    }
    let status = row
        .try_get::<Option<String>, _>("status")
        .ok()
        .flatten()
        .unwrap_or_default();
    let scan_status = row
        .try_get::<Option<String>, _>("scan_status")
        .ok()
        .flatten()
        .unwrap_or_default();
    let signed = boolish(&row, "signed");
    if status != "ready" {
        return fail(
            StatusCode::CONFLICT,
            "REGISTRY_NOT_READY",
            "Only a ready image can be promoted",
        );
    }
    if scan_status != "passed" {
        return fail(
            StatusCode::CONFLICT,
            "REGISTRY_SCAN_REQUIRED",
            "A passed scan is required before promotion",
        );
    }
    if target == "production" && !signed {
        return fail(
            StatusCode::CONFLICT,
            "REGISTRY_SIGNATURE_REQUIRED",
            "Production requires a signed image",
        );
    }
    let now = crate::cluster_create_api::now_sql(&state);
    let sql = format!(
        "UPDATE core_registryimage SET stage = ?, promoted_at = {now}, \
         updated_at = {now} WHERE CAST(id AS TEXT) = ?"
    );
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&target)
        .bind(&image_id)
        .execute(&pool)
        .await
    {
        return fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "DATABASE_ERROR",
            &error.to_string(),
        );
    }
    let _ = log_event(
        &pool,
        &image_id,
        "promoted",
        user_id,
        json!({"from": current_stage, "to": target}),
        crate::cluster_create_api::now_sql(&state),
    )
    .await;
    audit(
        &state,
        &pool,
        &tenant_id,
        &project_id,
        user_id,
        "registry.image.promote",
        &image_id,
        json!({"from": current_stage, "to": target}),
    )
    .await;
    match find_image(&pool, &project_id, &image_id).await {
        Ok(row) => Json(serialize(&row)).into_response(),
        Err(response) => response,
    }
}

pub async fn events(
    State(state): State<crate::proxy::AppState>,
    Path((tenant_id, project_id, image_id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    let (pool, _) = match authorized(&state, &headers, &tenant_id, &project_id).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    if find_image(&pool, &project_id, &image_id).await.is_err() {
        return fail(StatusCode::NOT_FOUND, "NOT_FOUND", "Image not found.");
    }
    let rows = sqlx::query(
        "SELECT CAST(event.id AS TEXT) AS id, event.action, CAST(event.detail AS TEXT) AS detail, \
         CAST(event.created_at AS TEXT) AS created, actor.username AS actor \
         FROM core_registryevent event \
         LEFT JOIN platform_users actor ON actor.id = event.actor_id \
         WHERE CAST(event.image_id AS TEXT) = ? ORDER BY event.created_at DESC, event.id DESC LIMIT 50",
    )
    .bind(&image_id)
    .fetch_all(&pool)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "DATABASE_ERROR",
                &error.to_string(),
            )
        }
    };
    let events: Vec<Value> = rows
        .iter()
        .map(|row| {
            let detail = row
                .try_get::<Option<String>, _>("detail")
                .ok()
                .flatten()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .unwrap_or_else(|| json!({}));
            json!({
                "id": row.try_get::<Option<String>, _>("id").ok().flatten(),
                "action": row.try_get::<Option<String>, _>("action").ok().flatten(),
                "actor": row.try_get::<Option<String>, _>("actor").ok().flatten(),
                "detail": detail,
                "created_at": row.try_get::<Option<String>, _>("created").ok().flatten(),
            })
        })
        .collect();
    Json(json!({"events": events})).into_response()
}

pub async fn pull_plan(
    State(state): State<crate::proxy::AppState>,
    Path((tenant_id, project_id)): Path<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let (pool, _) = match authorized(&state, &headers, &tenant_id, &project_id).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let category = query.get("category").cloned().unwrap_or_default();
    let mut sql = String::from(
        "SELECT name, category, digest, stage FROM core_registryimage \
         WHERE CAST(project_id AS TEXT) = ? AND status = 'ready'",
    );
    if !category.is_empty() {
        sql.push_str(" AND category = ?");
    }
    let mut request = sqlx::query(sqlx::AssertSqlSafe((sql).to_string())).bind(&project_id);
    if !category.is_empty() {
        request = request.bind(category);
    }
    let rows = match request.fetch_all(&pool).await {
        Ok(rows) => rows,
        Err(error) => {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "DATABASE_ERROR",
                &error.to_string(),
            )
        }
    };
    let images: Vec<Value> = rows
        .iter()
        .map(|row| {
            let name = row
                .try_get::<Option<String>, _>("name")
                .ok()
                .flatten()
                .unwrap_or_default();
            let digest = row
                .try_get::<Option<String>, _>("digest")
                .ok()
                .flatten()
                .unwrap_or_default();
            json!({
                "name": name,
                "category": row.try_get::<Option<String>, _>("category").ok().flatten(),
                "digest": digest,
                "internal_ref": format!("{}/{}@{}", registry_host(), name, digest),
                "stage": row.try_get::<Option<String>, _>("stage").ok().flatten(),
            })
        })
        .collect();
    Json(json!({
        "registry_host": registry_host(),
        "digest_pinned": true,
        "images": images,
    }))
    .into_response()
}

pub async fn summary(
    State(state): State<crate::proxy::AppState>,
    Path((tenant_id, project_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let (pool, _) = match authorized(&state, &headers, &tenant_id, &project_id).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let rows = sqlx::query(
        "SELECT category, stage, status, signed, scan_status FROM core_registryimage \
         WHERE CAST(project_id AS TEXT) = ?",
    )
    .bind(&project_id)
    .fetch_all(&pool)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "DATABASE_ERROR",
                &error.to_string(),
            )
        }
    };
    let mut by_category = Map::new();
    let mut by_stage = Map::new();
    let mut by_status = Map::new();
    for key in CATEGORIES {
        by_category.insert(key.to_string(), json!(0));
    }
    for key in STAGES {
        by_stage.insert(key.to_string(), json!(0));
    }
    for key in STATUSES {
        by_status.insert(key.to_string(), json!(0));
    }
    let mut signed = 0;
    let mut scan_passed = 0;
    for row in &rows {
        let bump = |map: &mut Map<String, Value>, key: Option<String>| {
            if let Some(key) = key {
                let count = map.get(&key).and_then(Value::as_i64).unwrap_or(0);
                map.insert(key, json!(count + 1));
            }
        };
        bump(
            &mut by_category,
            row.try_get::<Option<String>, _>("category").ok().flatten(),
        );
        bump(
            &mut by_stage,
            row.try_get::<Option<String>, _>("stage").ok().flatten(),
        );
        bump(
            &mut by_status,
            row.try_get::<Option<String>, _>("status").ok().flatten(),
        );
        if boolish(row, "signed") {
            signed += 1;
        }
        if row
            .try_get::<Option<String>, _>("scan_status")
            .ok()
            .flatten()
            .as_deref()
            == Some("passed")
        {
            scan_passed += 1;
        }
    }
    Json(json!({
        "total": rows.len(),
        "by_category": by_category,
        "by_stage": by_stage,
        "by_status": by_status,
        "signed": signed,
        "scan_passed": scan_passed,
        "registry_host": registry_host(),
    }))
    .into_response()
}
