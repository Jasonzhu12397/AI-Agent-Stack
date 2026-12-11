#![allow(clippy::result_large_err)]

//! Coding Workbench control plane.
//!
//! Qoderwork is an external desktop product; it is not a module inside this
//! repository. Replacing it therefore means owning the lifecycle it used to
//! own: repository registration, a queue of coding objectives, an execution
//! lease for the runner that picks the work up, and the evidence (diff, test
//! report, commit and pull request) that a reviewer needs before merging.
//!
//! The API deliberately does not execute shell commands or embed an editor.
//! A runner such as Pi agent claims a run with a repository-scoped token,
//! works in its own checkout, and reports back. That keeps arbitrary command
//! execution outside the control plane and makes the runner replaceable.

use crate::sqldialect::timestamp as ts_bind;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{Duration, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{AnyPool, Row};
use url::Url;

use crate::context::{authenticate, AuthError};
use crate::proxy::AppState;
use crate::tenancy::{is_postgres, project_access, project_editor};

const MAX_NAME: usize = 80;
const MAX_BRANCH: usize = 120;
const MAX_OBJECTIVE: usize = 8000;
const MAX_DIFF: usize = 2 * 1024 * 1024;
const MAX_TEST_REPORT: usize = 512 * 1024;
const MAX_EVENT_MESSAGE: usize = 2000;
const MAX_EVENT_PAYLOAD: usize = 64 * 1024;
const RUN_LEASE_MINUTES: i64 = 15;
const STATUSES: [&str; 5] = ["queued", "running", "succeeded", "failed", "cancelled"];

#[derive(Deserialize, Default)]
pub struct PageQuery {
    limit: Option<String>,
    offset: Option<String>,
    status: Option<String>,
}

struct RunnerRepository {
    id: String,
    tenant_id: String,
    project_id: String,
    remote_url: String,
    default_branch: String,
}

/// `GET /api/v1/tenants/{tenant}/projects/{project}/coding/repositories/`
pub async fn list_repositories(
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
    if !access(pool, &tenant_id, &project_id, user.id).await {
        return not_found("No project matches the given query.");
    }
    let rows = sqlx::query(
        "SELECT id, tenant_id, project_id, name, remote_url, default_branch, created_by_id, \
         created_at, updated_at FROM core_codingrepository \
         WHERE CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ? \
         ORDER BY created_at ASC",
    )
    .bind(&tenant_id)
    .bind(&project_id)
    .fetch_all(pool)
    .await;
    match rows {
        Ok(rows) => Json(json!({
            "count": rows.len(),
            "results": rows.iter().map(repository_json).collect::<Vec<_>>(),
        }))
        .into_response(),
        Err(error) => database_error(error),
    }
}

/// `POST /api/v1/tenants/{tenant}/projects/{project}/coding/repositories/`
///
/// The response is the only time the runner token is visible. The database
/// stores its SHA-256 hash, exactly like a session token.
pub async fn create_repository(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !editor(pool, &tenant_id, &project_id, user.id).await {
        return not_found("No project matches the given query.");
    }
    let payload = match json_object(&body) {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    let name = match required_text(&payload, "name", MAX_NAME) {
        Some(value) => value,
        None => return bad_request("name is required and must be at most 80 characters."),
    };
    let remote_url = match required_text(&payload, "remote_url", 2048) {
        Some(value) if valid_remote_url(&value) => value,
        _ => return bad_request(
            "remote_url must be a credential-free HTTPS repository URL without query or fragment.",
        ),
    };
    let default_branch = payload
        .get("default_branch")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("main")
        .to_string();
    if !valid_branch(&default_branch) {
        return bad_request("default_branch is not a valid Git branch name.");
    }

    let repository_id = uuid::Uuid::new_v4().to_string();
    let runner_token = format!(
        "cw_{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let token_hash = crate::identity::session_token_hash(&runner_token);
    let now = timestamp();
    let pg = crate::tenancy::is_postgres(&state);
    let insert = sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO core_codingrepository \
         (id, tenant_id, project_id, name, remote_url, default_branch, runner_token_hash, \
          created_by_id, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, {}, {})",
        ts_bind(pg),
        ts_bind(pg)
    )))
    .bind(&repository_id)
    .bind(&tenant_id)
    .bind(&project_id)
    .bind(&name)
    .bind(&remote_url)
    .bind(&default_branch)
    .bind(&token_hash)
    .bind(user.id)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await;
    if let Err(error) = insert {
        let duplicate = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM core_codingrepository \
             WHERE CAST(project_id AS TEXT) = ? AND name = ?",
        )
        .bind(&project_id)
        .bind(&name)
        .fetch_one(pool)
        .await
        .unwrap_or(0);
        if duplicate > 0 {
            return conflict("A repository with this name already exists in the project.");
        }
        return database_error(error);
    }
    if let Err(error) = audit(
        pool,
        &state,
        &headers,
        &tenant_id,
        &project_id,
        "coding.repository.created",
        &repository_id,
        user.id,
        json!({"name": name, "remote_url": remote_url}),
    )
    .await
    {
        return database_error_message(error);
    }
    (
        StatusCode::CREATED,
        Json(json!({
            "id": repository_id,
            "tenant_id": tenant_id,
            "project_id": project_id,
            "name": name,
            "remote_url": remote_url,
            "default_branch": default_branch,
            "runner_token": runner_token,
            "created_by_id": user.id,
            "created_at": now,
            "updated_at": now,
        })),
    )
        .into_response()
}

/// `POST /api/v1/tenants/{tenant}/projects/{project}/coding/repositories/{repo_id}/rotate-token/`
///
/// A leaked runner token is a supply-chain risk: rotation invalidates the old
/// value before returning the new one, and queued runs stay queued for the
/// rotated runner.
pub async fn rotate_repository_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id, repository_id)): Path<(String, String, String)>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !editor(pool, &tenant_id, &project_id, user.id).await {
        return not_found("No repository matches the given query.");
    }
    let runner_token = format!(
        "cw_{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let token_hash = crate::identity::session_token_hash(&runner_token);
    let now = timestamp();
    let pg = crate::tenancy::is_postgres(&state);
    let update = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE core_codingrepository SET runner_token_hash = ?, updated_at = {} \
         WHERE id = ? AND CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ?",
        ts_bind(pg)
    )))
    .bind(&token_hash)
    .bind(&now)
    .bind(&repository_id)
    .bind(&tenant_id)
    .bind(&project_id)
    .execute(pool)
    .await;
    match update {
        Ok(result) if result.rows_affected() == 0 => {
            not_found("No repository matches the given query.")
        }
        Ok(_) => {
            if let Err(error) = audit(
                pool,
                &state,
                &headers,
                &tenant_id,
                &project_id,
                "coding.repository.token_rotated",
                &repository_id,
                user.id,
                json!({}),
            )
            .await
            {
                return database_error_message(error);
            }
            Json(json!({"id": repository_id, "runner_token": runner_token})).into_response()
        }
        Err(error) => database_error(error),
    }
}

/// `GET /api/v1/tenants/{tenant}/projects/{project}/coding/runs/`
pub async fn list_runs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
    Query(query): Query<PageQuery>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !access(pool, &tenant_id, &project_id, user.id).await {
        return not_found("No project matches the given query.");
    }
    let (limit, offset) = match page(&query) {
        Ok(page) => page,
        Err(response) => return response,
    };
    let status = query.status.as_deref().unwrap_or("").trim();
    if !status.is_empty() && !STATUSES.contains(&status) {
        return bad_request("status must be queued, running, succeeded, failed or cancelled.");
    }
    let rows = if status.is_empty() {
        sqlx::query(
            "SELECT id, tenant_id, project_id, repository_id, created_by_id, objective, \
             base_branch, status, runner_id, lease_expires_at, commit_sha, pull_request_url, \
             error, retry_of, review_status, reviewed_by_id, reviewed_at, review_note, \
             created_at, started_at, finished_at, updated_at FROM core_codingrun \
             WHERE CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ? \
             ORDER BY created_at DESC LIMIT ? OFFSET ?",
        )
        .bind(&tenant_id)
        .bind(&project_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await
    } else {
        sqlx::query(
            "SELECT id, tenant_id, project_id, repository_id, created_by_id, objective, \
             base_branch, status, runner_id, lease_expires_at, commit_sha, pull_request_url, \
             error, retry_of, review_status, reviewed_by_id, reviewed_at, review_note, \
             created_at, started_at, finished_at, updated_at FROM core_codingrun \
             WHERE CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ? AND status = ? \
             ORDER BY created_at DESC LIMIT ? OFFSET ?",
        )
        .bind(&tenant_id)
        .bind(&project_id)
        .bind(status)
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await
    };
    match rows {
        Ok(rows) => Json(json!({
            "count": rows.len(),
            "limit": limit,
            "offset": offset,
            "results": rows.iter().map(run_json).collect::<Vec<_>>(),
        }))
        .into_response(),
        Err(error) => database_error(error),
    }
}

/// `POST /api/v1/tenants/{tenant}/projects/{project}/coding/runs/`
pub async fn create_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !editor(pool, &tenant_id, &project_id, user.id).await {
        return not_found("No project matches the given query.");
    }
    let payload = match json_object(&body) {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    let repository_id = match required_text(&payload, "repository_id", 64) {
        Some(value) => value,
        None => return bad_request("repository_id is required."),
    };
    let objective = match required_text(&payload, "objective", MAX_OBJECTIVE) {
        Some(value) => value,
        None => return bad_request("objective is required and must be at most 8000 characters."),
    };
    let repository =
        match repository_for_project(pool, &tenant_id, &project_id, &repository_id).await {
            Ok(Some(repository)) => repository,
            Ok(None) => return not_found("No repository matches the given query."),
            Err(error) => return database_error_message(error),
        };
    let base_branch = payload
        .get("base_branch")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(&repository.default_branch)
        .to_string();
    if !valid_branch(&base_branch) {
        return bad_request("base_branch is not a valid Git branch name.");
    }
    let idempotency_key = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_string();
    if idempotency_key.is_empty() || idempotency_key.chars().count() > 128 {
        return bad_request("A valid Idempotency-Key header is required.");
    }
    if let Ok(Some(existing)) = find_run_by_key(pool, &project_id, &idempotency_key).await {
        let same = existing
            .get("repository_id")
            .and_then(Value::as_str)
            .is_some_and(|value| value == repository.id)
            && existing
                .get("objective")
                .and_then(Value::as_str)
                .is_some_and(|value| value == objective)
            && existing
                .get("base_branch")
                .and_then(Value::as_str)
                .is_some_and(|value| value == base_branch);
        if !same {
            return conflict("Idempotency-Key was already used with a different request.");
        }
        return (StatusCode::OK, Json(existing)).into_response();
    }

    let run_id = uuid::Uuid::new_v4().to_string();
    let now = timestamp();
    let pg = crate::tenancy::is_postgres(&state);
    let insert = sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO core_codingrun \
         (id, tenant_id, project_id, repository_id, created_by_id, objective, base_branch, \
          status, idempotency_key, runner_id, lease_expires_at, commit_sha, pull_request_url, \
          diff, test_report, error, created_at, started_at, finished_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, 'queued', ?, '', NULL, '', '', '', '', '', {}, NULL, NULL, {})",
        ts_bind(pg),
        ts_bind(pg)
    )))
    .bind(&run_id)
    .bind(&tenant_id)
    .bind(&project_id)
    .bind(&repository.id)
    .bind(user.id)
    .bind(&objective)
    .bind(&base_branch)
    .bind(&idempotency_key)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await;
    if let Err(error) = insert {
        if let Ok(Some(existing)) = find_run_by_key(pool, &project_id, &idempotency_key).await {
            return (StatusCode::OK, Json(existing)).into_response();
        }
        return database_error(error);
    }
    if let Err(error) = audit(
        pool,
        &state,
        &headers,
        &tenant_id,
        &project_id,
        "coding.run.created",
        &run_id,
        user.id,
        json!({"repository_id": repository.id, "base_branch": base_branch}),
    )
    .await
    {
        return database_error_message(error);
    }
    match fetch_run(pool, &run_id).await {
        Ok(Some(run)) => (StatusCode::CREATED, Json(run)).into_response(),
        Ok(None) => unavailable(),
        Err(error) => database_error_message(error),
    }
}

/// `GET /api/v1/coding/runs/{run_id}/`
pub async fn get_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let Some((tenant_id, project_id)) = run_scope(pool, &run_id).await else {
        return not_found("No coding run matches the given query.");
    };
    if !access(pool, &tenant_id, &project_id, user.id).await {
        return not_found("No coding run matches the given query.");
    }
    match fetch_run(pool, &run_id).await {
        Ok(Some(run)) => Json(run).into_response(),
        Ok(None) => not_found("No coding run matches the given query."),
        Err(error) => database_error_message(error),
    }
}

/// `GET /api/v1/coding/runs/{run_id}/events/`
pub async fn list_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
    Query(query): Query<PageQuery>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let Some((tenant_id, project_id)) = run_scope(pool, &run_id).await else {
        return not_found("No coding run matches the given query.");
    };
    if !access(pool, &tenant_id, &project_id, user.id).await {
        return not_found("No coding run matches the given query.");
    }
    let (limit, offset) = match page(&query) {
        Ok(page) => page,
        Err(response) => return response,
    };
    let rows = sqlx::query(
        "SELECT id, sequence, level, message, payload, created_at FROM core_codingrunevent \
         WHERE run_id = ? ORDER BY created_at ASC, id ASC LIMIT ? OFFSET ?",
    )
    .bind(&run_id)
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await;
    match rows {
        Ok(rows) => Json(json!({
            "count": rows.len(),
            "results": rows.iter().map(event_json).collect::<Vec<_>>(),
        }))
        .into_response(),
        Err(error) => database_error(error),
    }
}

/// `POST /api/v1/coding/runs/{run_id}/cancel/`
pub async fn cancel_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let Some((tenant_id, project_id)) = run_scope(pool, &run_id).await else {
        return not_found("No coding run matches the given query.");
    };
    if !editor(pool, &tenant_id, &project_id, user.id).await {
        return not_found("No coding run matches the given query.");
    }
    let now = timestamp();
    let pg = crate::tenancy::is_postgres(&state);
    let update = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE core_codingrun SET status = 'cancelled', finished_at = {}, updated_at = {} \
         WHERE id = ? AND status IN ('queued', 'running')",
        ts_bind(pg),
        ts_bind(pg)
    )))
    .bind(&now)
    .bind(&now)
    .bind(&run_id)
    .execute(pool)
    .await;
    match update {
        Ok(result) if result.rows_affected() == 1 => {
            if let Err(error) = append_event_row(
                pool,
                &run_id,
                &tenant_id,
                &project_id,
                "warning",
                "Run cancelled by the operator.",
                "",
                crate::tenancy::is_postgres(&state),
            )
            .await
            {
                return database_error_message(error);
            }
            match fetch_run(pool, &run_id).await {
                Ok(Some(run)) => Json(run).into_response(),
                Ok(None) => unavailable(),
                Err(error) => database_error_message(error),
            }
        }
        Ok(_) => conflict("Only queued or running coding runs can be cancelled."),
        Err(error) => database_error(error),
    }
}

/// `POST /api/v1/coding/runner/claim/`
///
/// The runner presents its repository token and receives one queued run plus
/// the checkout coordinates. The conditional UPDATE is the lease: two runners
/// racing on the same run cannot both claim it.
pub async fn claim_run(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let repository = match runner_repository(pool, &headers).await {
        Ok(Some(repository)) => repository,
        Ok(None) => return unauthorized("A valid coding runner token is required."),
        Err(error) => return database_error_message(error),
    };
    let runner_id = match runner_id(&headers) {
        Some(value) => value,
        None => return bad_request("X-Coding-Runner-Id is required and at most 120 characters."),
    };
    // A runner that died after claiming a run must not strand it forever. The
    // lease is the only truth: once it expires the run returns to the queue and
    // the previous runner can no longer append events or complete it.
    let now_text = timestamp();
    let pg = crate::tenancy::is_postgres(&state);
    let requeue = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE core_codingrun SET status = 'queued', runner_id = '', lease_expires_at = NULL, \
         updated_at = {} WHERE repository_id = ? AND status = 'running' \
         AND lease_expires_at IS NOT NULL AND lease_expires_at < {}",
        ts_bind(pg),
        ts_bind(pg)
    )))
    .bind(&now_text)
    .bind(&repository.id)
    .bind(&now_text)
    .execute(pool)
    .await;
    if let Err(error) = requeue {
        return database_error(error);
    }
    let queued = sqlx::query(
        "SELECT id, objective, base_branch FROM core_codingrun \
         WHERE repository_id = ? AND status = 'queued' \
         ORDER BY created_at ASC LIMIT 1",
    )
    .bind(&repository.id)
    .fetch_optional(pool)
    .await;
    let queued = match queued {
        Ok(Some(row)) => row,
        Ok(None) => return (StatusCode::NO_CONTENT, Json(Value::Null)).into_response(),
        Err(error) => return database_error(error),
    };
    let run_id: String = queued.try_get("id").unwrap_or_default();
    let now = Utc::now();
    let lease =
        (now + Duration::minutes(RUN_LEASE_MINUTES)).to_rfc3339_opts(SecondsFormat::Micros, false);
    let update = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE core_codingrun SET status = 'running', runner_id = ?, lease_expires_at = {}, \
         started_at = COALESCE(started_at, {}), updated_at = {} \
         WHERE id = ? AND status = 'queued'",
        ts_bind(pg),
        ts_bind(pg),
        ts_bind(pg)
    )))
    .bind(&runner_id)
    .bind(&lease)
    .bind(timestamp())
    .bind(timestamp())
    .bind(&run_id)
    .execute(pool)
    .await;
    match update {
        Ok(result) if result.rows_affected() == 0 => {
            (StatusCode::NO_CONTENT, Json(Value::Null)).into_response()
        }
        Ok(_) => {
            if let Err(error) = append_event_row(
                pool,
                &run_id,
                &repository.tenant_id,
                &repository.project_id,
                "info",
                &format!("Run claimed by {runner_id}."),
                "",
                crate::tenancy::is_postgres(&state),
            )
            .await
            {
                return database_error_message(error);
            }
            let run = fetch_run(pool, &run_id).await.ok().flatten();
            Json(json!({
                "run": run,
                "repository": {
                    "id": repository.id,
                    "remote_url": repository.remote_url,
                    "default_branch": repository.default_branch,
                },
                "objective": queued.try_get::<String, _>("objective").unwrap_or_default(),
                "base_branch": queued.try_get::<String, _>("base_branch").unwrap_or_default(),
                "lease_expires_at": lease,
                "runner_token": Value::Null,
            }))
            .into_response()
        }
        Err(error) => database_error(error),
    }
}

/// `POST /api/v1/coding/runs/{run_id}/events/`
pub async fn append_event(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
    body: Bytes,
) -> Response {
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let repository = match runner_repository(pool, &headers).await {
        Ok(Some(repository)) => repository,
        Ok(None) => return unauthorized("A valid coding runner token is required."),
        Err(error) => return database_error_message(error),
    };
    let Some((tenant_id, project_id)) = run_scope(pool, &run_id).await else {
        return not_found("No coding run matches the given query.");
    };
    if tenant_id != repository.tenant_id || project_id != repository.project_id {
        return not_found("No coding run matches the given query.");
    }
    if !runner_owns_run(pool, &run_id, &headers).await {
        return conflict("The coding run is not leased by this runner.");
    }
    let payload = match json_object(&body) {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    let level = payload
        .get("level")
        .and_then(Value::as_str)
        .unwrap_or("info")
        .trim()
        .to_string();
    if !matches!(level.as_str(), "info" | "warning" | "error") {
        return bad_request("level must be info, warning or error.");
    }
    let message = match required_text(&payload, "message", MAX_EVENT_MESSAGE) {
        Some(value) => value,
        None => return bad_request("message is required and must be at most 2000 characters."),
    };
    let extra = payload.get("payload").cloned().unwrap_or(Value::Null);
    let extra_text = if extra.is_null() {
        String::new()
    } else {
        if !extra.is_object() {
            return bad_request("payload must be a JSON object.");
        }
        let text = extra.to_string();
        if text.len() > MAX_EVENT_PAYLOAD {
            return bad_request("payload is larger than 64 KiB.");
        }
        text
    };
    if let Err(error) = append_event_row(
        pool,
        &run_id,
        &tenant_id,
        &project_id,
        &level,
        &message,
        &extra_text,
        crate::tenancy::is_postgres(&state),
    )
    .await
    {
        return database_error_message(error);
    }
    let lease = (Utc::now() + Duration::minutes(RUN_LEASE_MINUTES))
        .to_rfc3339_opts(SecondsFormat::Micros, false);
    let pg = crate::tenancy::is_postgres(&state);
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE core_codingrun SET lease_expires_at = {}, updated_at = {} WHERE id = ?",
        ts_bind(pg),
        ts_bind(pg)
    )))
    .bind(&lease)
    .bind(timestamp())
    .bind(&run_id)
    .execute(pool)
    .await
    {
        return database_error(error);
    }
    (
        StatusCode::CREATED,
        Json(json!({"ok": true, "lease_expires_at": lease})),
    )
        .into_response()
}

/// `POST /api/v1/coding/runs/{run_id}/complete/`
pub async fn complete_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
    body: Bytes,
) -> Response {
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let repository = match runner_repository(pool, &headers).await {
        Ok(Some(repository)) => repository,
        Ok(None) => return unauthorized("A valid coding runner token is required."),
        Err(error) => return database_error_message(error),
    };
    let Some((tenant_id, project_id)) = run_scope(pool, &run_id).await else {
        return not_found("No coding run matches the given query.");
    };
    if tenant_id != repository.tenant_id || project_id != repository.project_id {
        return not_found("No coding run matches the given query.");
    }
    if !runner_owns_run(pool, &run_id, &headers).await {
        return conflict("The coding run is not leased by this runner.");
    }
    let payload = match json_object(&body) {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    let status = payload
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if !matches!(status, "succeeded" | "failed") {
        return bad_request("status must be succeeded or failed.");
    }
    let diff = payload.get("diff").and_then(Value::as_str).unwrap_or("");
    if diff.len() > MAX_DIFF {
        return bad_request("diff is larger than 2 MiB.");
    }
    let test_report = payload
        .get("test_report")
        .and_then(Value::as_str)
        .unwrap_or("");
    if test_report.len() > MAX_TEST_REPORT {
        return bad_request("test_report is larger than 512 KiB.");
    }
    let commit_sha = payload
        .get("commit_sha")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if !commit_sha.is_empty()
        && (commit_sha.len() < 7
            || commit_sha.len() > 64
            || !commit_sha.chars().all(|value| value.is_ascii_hexdigit()))
    {
        return bad_request("commit_sha must be a hexadecimal Git object id.");
    }
    let pull_request_url = payload
        .get("pull_request_url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if !pull_request_url.is_empty() && !valid_pull_request_url(&pull_request_url) {
        return bad_request("pull_request_url must be a credential-free HTTPS URL.");
    }
    let error_text = payload
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if error_text.len() > 4000 {
        return bad_request("error is at most 4000 characters.");
    }
    let now = timestamp();
    let pg = crate::tenancy::is_postgres(&state);
    let update = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE core_codingrun SET status = ?, commit_sha = ?, pull_request_url = ?, diff = ?, \
         test_report = ?, error = ?, finished_at = {}, updated_at = {} \
         WHERE id = ? AND status = 'running' AND runner_id = ? AND lease_expires_at >= {}",
        ts_bind(pg),
        ts_bind(pg),
        ts_bind(pg)
    )))
    .bind(status)
    .bind(&commit_sha)
    .bind(&pull_request_url)
    .bind(diff)
    .bind(test_report)
    .bind(&error_text)
    .bind(&now)
    .bind(&now)
    .bind(&run_id)
    .bind(runner_id(&headers).unwrap_or_default())
    .bind(&now)
    .execute(pool)
    .await;
    match update {
        Ok(result) if result.rows_affected() == 0 => {
            conflict("Only a running coding run can be completed.")
        }
        Ok(_) => {
            if let Err(error) = append_event_row(
                pool,
                &run_id,
                &tenant_id,
                &project_id,
                if status == "succeeded" {
                    "info"
                } else {
                    "error"
                },
                if status == "succeeded" {
                    "Runner completed the coding run."
                } else {
                    "Runner reported a failed coding run."
                },
                "",
                crate::tenancy::is_postgres(&state),
            )
            .await
            {
                return database_error_message(error);
            }
            match fetch_run(pool, &run_id).await {
                Ok(Some(run)) => Json(run).into_response(),
                Ok(None) => unavailable(),
                Err(error) => database_error_message(error),
            }
        }
        Err(error) => database_error(error),
    }
}

/// `POST /api/v1/coding/runs/{run_id}/review/`
///
/// A succeeded run still needs a human decision. Approval is one-shot: a second
/// reviewer cannot overwrite the first decision, and a rejected run can be
/// retried without editing its original evidence.
pub async fn review_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
    body: Bytes,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let Some((tenant_id, project_id)) = run_scope(pool, &run_id).await else {
        return not_found("No coding run matches the given query.");
    };
    if !editor(pool, &tenant_id, &project_id, user.id).await {
        return not_found("No coding run matches the given query.");
    }
    let payload = match json_object(&body) {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    let decision = payload
        .get("decision")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if !matches!(decision, "approve" | "reject") {
        return bad_request("decision must be approve or reject.");
    }
    let note = payload
        .get("note")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if note.chars().count() > 2000 {
        return bad_request("note is at most 2000 characters.");
    }
    let review_status = if decision == "approve" {
        "approved"
    } else {
        "rejected"
    };
    let now = timestamp();
    let pg = crate::tenancy::is_postgres(&state);
    let update = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE core_codingrun SET review_status = ?, reviewed_by_id = ?, reviewed_at = {}, \
         review_note = ?, updated_at = {} \
         WHERE id = ? AND status = 'succeeded' AND review_status = 'pending'",
        ts_bind(pg),
        ts_bind(pg)
    )))
    .bind(review_status)
    .bind(user.id)
    .bind(&now)
    .bind(&note)
    .bind(&now)
    .bind(&run_id)
    .execute(pool)
    .await;
    match update {
        Ok(result) if result.rows_affected() == 0 => {
            conflict("Only a succeeded run with a pending review can be decided.")
        }
        Ok(_) => {
            if let Err(error) = append_event_row(
                pool,
                &run_id,
                &tenant_id,
                &project_id,
                if review_status == "approved" {
                    "info"
                } else {
                    "warning"
                },
                if review_status == "approved" {
                    "Run approved for merge."
                } else {
                    "Run rejected by a reviewer."
                },
                "",
                crate::tenancy::is_postgres(&state),
            )
            .await
            {
                return database_error_message(error);
            }
            if let Err(error) = audit(
                pool,
                &state,
                &headers,
                &tenant_id,
                &project_id,
                "coding.run.reviewed",
                &run_id,
                user.id,
                json!({"decision": decision}),
            )
            .await
            {
                return database_error_message(error);
            }
            match fetch_run(pool, &run_id).await {
                Ok(Some(run)) => Json(run).into_response(),
                Ok(None) => unavailable(),
                Err(error) => database_error_message(error),
            }
        }
        Err(error) => database_error(error),
    }
}

/// `POST /api/v1/coding/runs/{run_id}/retry/`
///
/// Retry never mutates the failed evidence. It queues a new run linked by
/// `retry_of`, reusing the same repository, objective and base branch. The
/// derived idempotency key permits exactly one retry per source run.
pub async fn retry_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let Some((tenant_id, project_id)) = run_scope(pool, &run_id).await else {
        return not_found("No coding run matches the given query.");
    };
    if !editor(pool, &tenant_id, &project_id, user.id).await {
        return not_found("No coding run matches the given query.");
    }
    let source = sqlx::query(
        "SELECT repository_id, base_branch, objective, status, review_status \
         FROM core_codingrun WHERE id = ?",
    )
    .bind(&run_id)
    .fetch_optional(pool)
    .await;
    let source = match source {
        Ok(Some(row)) => row,
        Ok(None) => return not_found("No coding run matches the given query."),
        Err(error) => return database_error(error),
    };
    let status = column_text(&source, "status");
    let review_status = column_text(&source, "review_status");
    let retryable = status == "failed"
        || status == "cancelled"
        || (status == "succeeded" && review_status == "rejected");
    if !retryable {
        return conflict("Only a failed, cancelled or rejected run can be retried.");
    }
    if let Ok(Some(existing)) = find_retry(pool, &run_id).await {
        return (StatusCode::OK, Json(existing)).into_response();
    }
    let retry_id = uuid::Uuid::new_v4().to_string();
    let now = timestamp();
    let key = format!("retry:{run_id}");
    let pg = crate::tenancy::is_postgres(&state);
    let insert = sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO core_codingrun \
         (id, tenant_id, project_id, repository_id, created_by_id, objective, base_branch, \
          status, idempotency_key, runner_id, lease_expires_at, commit_sha, pull_request_url, \
          diff, test_report, error, retry_of, review_status, reviewed_by_id, reviewed_at, \
          review_note, created_at, started_at, finished_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, 'queued', ?, '', NULL, '', '', '', '', '', ?, 'pending', \
          NULL, NULL, '', {}, NULL, NULL, {})",
        ts_bind(pg),
        ts_bind(pg)
    )))
    .bind(&retry_id)
    .bind(&tenant_id)
    .bind(&project_id)
    .bind(column_text(&source, "repository_id"))
    .bind(user.id)
    .bind(column_text(&source, "objective"))
    .bind(column_text(&source, "base_branch"))
    .bind(&key)
    .bind(&run_id)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await;
    if let Err(error) = insert {
        if let Ok(Some(existing)) = find_retry(pool, &run_id).await {
            return (StatusCode::OK, Json(existing)).into_response();
        }
        return database_error(error);
    }
    if let Err(error) = append_event_row(
        pool,
        &run_id,
        &tenant_id,
        &project_id,
        "info",
        &format!("Retry queued as {retry_id}."),
        "",
        crate::tenancy::is_postgres(&state),
    )
    .await
    {
        return database_error_message(error);
    }
    if let Err(error) = audit(
        pool,
        &state,
        &headers,
        &tenant_id,
        &project_id,
        "coding.run.retried",
        &run_id,
        user.id,
        json!({"retry_id": retry_id}),
    )
    .await
    {
        return database_error_message(error);
    }
    match fetch_run(pool, &retry_id).await {
        Ok(Some(run)) => (StatusCode::CREATED, Json(run)).into_response(),
        Ok(None) => unavailable(),
        Err(error) => database_error_message(error),
    }
}

async fn find_retry(pool: &AnyPool, run_id: &str) -> Result<Option<Value>, String> {
    sqlx::query("SELECT * FROM core_codingrun WHERE retry_of = ? ORDER BY created_at ASC LIMIT 1")
        .bind(run_id)
        .fetch_optional(pool)
        .await
        .map(|row| row.as_ref().map(run_json))
        .map_err(|error| error.to_string())
}

fn runner_id(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-coding-runner-id")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty() && value.len() <= 120)
        .map(str::to_string)
}

/// The lease is enforced twice: the runner id must match and the expiry must
/// still be in the future. This stops a runner that lost its lease after a
/// network partition from reporting a diff for work another runner now owns.
async fn runner_owns_run(pool: &AnyPool, run_id: &str, headers: &HeaderMap) -> bool {
    let Some(current) = runner_id(headers) else {
        return false;
    };
    let row = sqlx::query(
        "SELECT runner_id, lease_expires_at FROM core_codingrun \
         WHERE id = ? AND status = 'running'",
    )
    .bind(run_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let Some(row) = row else {
        return false;
    };
    let owner = column_text(&row, "runner_id");
    let expires = column_text(&row, "lease_expires_at");
    owner == current && !expires.is_empty() && expires >= timestamp()
}

fn repository_json(row: &sqlx::any::AnyRow) -> Value {
    json!({
        "id": column_text(row, "id"),
        "tenant_id": column_text(row, "tenant_id"),
        "project_id": column_text(row, "project_id"),
        "name": column_text(row, "name"),
        "remote_url": column_text(row, "remote_url"),
        "default_branch": column_text(row, "default_branch"),
        "created_by_id": row.try_get::<i64, _>("created_by_id").unwrap_or(0),
        "created_at": normalize(column_text(row, "created_at")),
        "updated_at": normalize(column_text(row, "updated_at")),
    })
}

fn run_json(row: &sqlx::any::AnyRow) -> Value {
    json!({
        "id": column_text(row, "id"),
        "tenant_id": column_text(row, "tenant_id"),
        "project_id": column_text(row, "project_id"),
        "repository_id": column_text(row, "repository_id"),
        "created_by_id": row.try_get::<i64, _>("created_by_id").unwrap_or(0),
        "objective": column_text(row, "objective"),
        "base_branch": column_text(row, "base_branch"),
        "status": column_text(row, "status"),
        "runner_id": column_text(row, "runner_id"),
        "lease_expires_at": optional_time(row, "lease_expires_at"),
        "commit_sha": column_text(row, "commit_sha"),
        "pull_request_url": column_text(row, "pull_request_url"),
        "diff": column_text(row, "diff"),
        "test_report": column_text(row, "test_report"),
        "error": column_text(row, "error"),
        "retry_of": column_text(row, "retry_of"),
        "review_status": column_text(row, "review_status"),
        "reviewed_by_id": row.try_get::<Option<i64>, _>("reviewed_by_id").ok().flatten(),
        "reviewed_at": optional_time(row, "reviewed_at"),
        "review_note": column_text(row, "review_note"),
        "created_at": normalize(column_text(row, "created_at")),
        "started_at": optional_time(row, "started_at"),
        "finished_at": optional_time(row, "finished_at"),
        "updated_at": normalize(column_text(row, "updated_at")),
    })
}

fn event_json(row: &sqlx::any::AnyRow) -> Value {
    json!({
        "id": column_text(row, "id"),
        "sequence": row.try_get::<i64, _>("sequence").unwrap_or(0),
        "level": column_text(row, "level"),
        "message": column_text(row, "message"),
        "payload": column_text(row, "payload"),
        "created_at": normalize(column_text(row, "created_at")),
    })
}

async fn fetch_run(pool: &AnyPool, run_id: &str) -> Result<Option<Value>, String> {
    sqlx::query("SELECT * FROM core_codingrun WHERE id = ?")
        .bind(run_id)
        .fetch_optional(pool)
        .await
        .map(|row| row.as_ref().map(run_json))
        .map_err(|error| error.to_string())
}

async fn find_run_by_key(
    pool: &AnyPool,
    project_id: &str,
    key: &str,
) -> Result<Option<Value>, String> {
    sqlx::query(
        "SELECT * FROM core_codingrun WHERE CAST(project_id AS TEXT) = ? AND idempotency_key = ?",
    )
    .bind(project_id)
    .bind(key)
    .fetch_optional(pool)
    .await
    .map(|row| row.as_ref().map(run_json))
    .map_err(|error| error.to_string())
}

async fn run_scope(pool: &AnyPool, run_id: &str) -> Option<(String, String)> {
    sqlx::query("SELECT tenant_id, project_id FROM core_codingrun WHERE id = ?")
        .bind(run_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .map(|row| {
            (
                column_text(&row, "tenant_id"),
                column_text(&row, "project_id"),
            )
        })
}

async fn repository_for_project(
    pool: &AnyPool,
    tenant_id: &str,
    project_id: &str,
    repository_id: &str,
) -> Result<Option<RunnerRepository>, String> {
    sqlx::query(
        "SELECT id, tenant_id, project_id, remote_url, default_branch FROM core_codingrepository \
         WHERE id = ? AND CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ?",
    )
    .bind(repository_id)
    .bind(tenant_id)
    .bind(project_id)
    .fetch_optional(pool)
    .await
    .map(|row| row.as_ref().map(repository_from_row))
    .map_err(|error| error.to_string())
}

async fn runner_repository(
    pool: &AnyPool,
    headers: &HeaderMap,
) -> Result<Option<RunnerRepository>, String> {
    let token = headers
        .get("x-coding-runner-token")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    if token.is_empty() || token.len() > 256 {
        return Ok(None);
    }
    let hash = crate::identity::session_token_hash(token);
    sqlx::query(
        "SELECT id, tenant_id, project_id, remote_url, default_branch FROM core_codingrepository \
         WHERE runner_token_hash = ?",
    )
    .bind(hash)
    .fetch_optional(pool)
    .await
    .map(|row| row.as_ref().map(repository_from_row))
    .map_err(|error| error.to_string())
}

fn repository_from_row(row: &sqlx::any::AnyRow) -> RunnerRepository {
    RunnerRepository {
        id: column_text(row, "id"),
        tenant_id: column_text(row, "tenant_id"),
        project_id: column_text(row, "project_id"),
        remote_url: column_text(row, "remote_url"),
        default_branch: column_text(row, "default_branch"),
    }
}

#[allow(clippy::too_many_arguments)]
async fn append_event_row(
    pool: &AnyPool,
    run_id: &str,
    tenant_id: &str,
    project_id: &str,
    level: &str,
    message: &str,
    payload: &str,
    postgres: bool,
) -> Result<(), String> {
    let sequence = sqlx::query_scalar::<_, i64>(
        "SELECT COALESCE(MAX(sequence), 0) + 1 FROM core_codingrunevent WHERE run_id = ?",
    )
    .bind(run_id)
    .fetch_one(pool)
    .await
    .map_err(|error| error.to_string())?;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO core_codingrunevent \
         (id, run_id, tenant_id, project_id, sequence, level, message, payload, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, {})",
        ts_bind(postgres)
    )))
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(run_id)
    .bind(tenant_id)
    .bind(project_id)
    .bind(sequence)
    .bind(level)
    .bind(message)
    .bind(payload)
    .bind(timestamp())
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(|error| error.to_string())
}

#[allow(clippy::too_many_arguments)]
async fn audit(
    pool: &AnyPool,
    state: &AppState,
    headers: &HeaderMap,
    tenant_id: &str,
    project_id: &str,
    event_type: &str,
    resource_id: &str,
    actor_id: i64,
    metadata: Value,
) -> Result<(), String> {
    let postgres = is_postgres(state);
    let mut transaction = pool.begin().await.map_err(|error| error.to_string())?;
    crate::audit::record_event_in_transaction(
        &mut transaction,
        postgres,
        &crate::audit::AuditEvent {
            tenant_id: Some(tenant_id),
            project_id: Some(project_id),
            event_type,
            resource_type: "coding_run",
            resource_id,
            outcome: "success",
            actor_id: Some(actor_id),
            request_id: headers
                .get("x-request-id")
                .and_then(|value| value.to_str().ok())
                .unwrap_or(""),
            remote_addr: None,
            user_agent: headers
                .get("user-agent")
                .and_then(|value| value.to_str().ok())
                .unwrap_or(""),
            metadata,
        },
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| error.to_string())
}

async fn access(pool: &AnyPool, tenant_id: &str, project_id: &str, user_id: i64) -> bool {
    project_access(pool, tenant_id, project_id, user_id)
        .await
        .unwrap_or(false)
}

async fn editor(pool: &AnyPool, tenant_id: &str, project_id: &str, user_id: i64) -> bool {
    project_editor(pool, tenant_id, project_id, user_id)
        .await
        .unwrap_or(false)
}

fn page(query: &PageQuery) -> Result<(i64, i64), Response> {
    let limit = match query.limit.as_deref().map(str::parse::<i64>) {
        Some(Ok(value)) => value.clamp(1, 100),
        Some(Err(_)) => return Err(bad_request("limit and offset must be integers.")),
        None => 50,
    };
    let offset = match query.offset.as_deref().map(str::parse::<i64>) {
        Some(Ok(value)) => value.max(0),
        Some(Err(_)) => return Err(bad_request("limit and offset must be integers.")),
        None => 0,
    };
    Ok((limit, offset))
}

fn json_object(body: &Bytes) -> Result<Value, Response> {
    serde_json::from_slice::<Value>(body)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| bad_request("A valid JSON object body is required."))
}

fn required_text(payload: &Value, key: &str, max: usize) -> Option<String> {
    payload
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty() && value.chars().count() <= max)
        .map(str::to_string)
}

fn valid_remote_url(value: &str) -> bool {
    let Ok(url) = Url::parse(value) else {
        return false;
    };
    url.scheme() == "https"
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url.path().len() > 1
        && value.len() <= 2048
}

fn valid_pull_request_url(value: &str) -> bool {
    let Ok(url) = Url::parse(value) else {
        return false;
    };
    url.scheme() == "https"
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
}

fn valid_branch(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_BRANCH
        && !value.starts_with('-')
        && !value.contains("..")
        && !value.contains(' ')
        && !value.contains('~')
        && !value.contains('^')
        && !value.contains(':')
        && !value.contains('?')
        && !value.contains('*')
        && !value.contains('[')
        && !value.contains('\\')
        && !value.ends_with('.')
        && !value.ends_with('/')
}

fn column_text(row: &sqlx::any::AnyRow, column: &str) -> String {
    row.try_get::<String, _>(column).unwrap_or_default()
}

fn optional_time(row: &sqlx::any::AnyRow, column: &str) -> Value {
    row.try_get::<Option<String>, _>(column)
        .ok()
        .flatten()
        .map(|value| Value::String(normalize(value)))
        .unwrap_or(Value::Null)
}

fn normalize(value: String) -> String {
    if value.is_empty() {
        return value;
    }
    if value.contains('T') {
        return value;
    }
    if let Ok(parsed) = chrono::NaiveDateTime::parse_from_str(&value, "%Y-%m-%d %H:%M:%S%.f") {
        return parsed
            .and_utc()
            .to_rfc3339_opts(SecondsFormat::Micros, false);
    }
    value
}

fn timestamp() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false)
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
            tracing::error!(%message, "coding workbench could not resolve the session");
            Err(unavailable())
        }
    }
}

fn bad_request(message: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"detail": message}))).into_response()
}

fn unauthorized(message: &str) -> Response {
    (StatusCode::UNAUTHORIZED, Json(json!({"detail": message}))).into_response()
}

fn not_found(message: &str) -> Response {
    (StatusCode::NOT_FOUND, Json(json!({"detail": message}))).into_response()
}

fn conflict(message: &str) -> Response {
    (StatusCode::CONFLICT, Json(json!({"detail": message}))).into_response()
}

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"detail": "The service is temporarily unavailable."})),
    )
        .into_response()
}

fn database_error(error: sqlx::Error) -> Response {
    tracing::error!(%error, "coding workbench database operation failed");
    unavailable()
}

fn database_error_message(message: String) -> Response {
    tracing::error!(%message, "coding workbench database operation failed");
    unavailable()
}
