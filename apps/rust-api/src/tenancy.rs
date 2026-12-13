#![allow(clippy::result_large_err)]

use std::net::SocketAddr;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{NaiveDateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::audit::{record_event_in_transaction, AuditEvent};
use crate::context::{authenticate, AuthError, SessionUser};
use crate::proxy::AppState;

const TENANT_ROLES: [&str; 4] = ["owner", "admin", "member", "viewer"];
const PROJECT_ROLES: [&str; 3] = ["admin", "editor", "viewer"];

#[derive(Deserialize, Default)]
pub struct PageQuery {
    page: Option<String>,
    page_size: Option<String>,
}

struct RequestMeta {
    request_id: String,
    remote_addr: Option<String>,
    user_agent: String,
}

struct Pagination {
    page: i64,
    page_size: i64,
}

/// Native replacement for the tenant, project and membership endpoints.
///
/// These handlers read and write the same tables the Rust API owns, so the console
/// can switch to the Rust API without a data migration or a second schema.
pub async fn list_tenants(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return service_unavailable();
    };
    let postgres = is_postgres(&state);
    let count = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(DISTINCT t.id) FROM core_tenant t \
         JOIN core_tenantmembership m ON m.tenant_id = t.id WHERE m.user_id = ?",
    )
    .bind(user.id)
    .fetch_one(pool)
    .await;
    let count = match count {
        Ok(count) => count,
        Err(error) => return database_error(error),
    };
    let page = pagination(&query, 10);
    let sql = format!(
        "SELECT CAST(t.id AS TEXT), t.name, t.slug, {} FROM core_tenant t \
         JOIN core_tenantmembership m ON m.tenant_id = t.id \
         WHERE m.user_id = ? ORDER BY t.name LIMIT ? OFFSET ?",
        timestamp_expr(postgres, "t")
    );
    let rows =
        sqlx::query_as::<_, (String, String, String, String)>(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(user.id)
            .bind(page.page_size)
            .bind((page.page - 1) * page.page_size)
            .fetch_all(pool)
            .await;
    match rows {
        Ok(rows) => {
            let results: Vec<Value> = rows
                .into_iter()
                .map(|(id, name, slug, created_at)| {
                    json!({"id": id, "name": name, "slug": slug, "created_at": normalize_timestamp(&created_at)})
                })
                .collect();
            let (next, previous) = page_links(&headers, "/api/v1/tenants/", &page, count);
            Json(json!({"count": count, "next": next, "previous": previous, "results": results}))
                .into_response()
        }
        Err(error) => database_error(error),
    }
}

pub async fn create_tenant(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return service_unavailable();
    };
    let postgres = is_postgres(&state);
    let payload = match parse_body(&body) {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    let name = match required_string(&payload, "name", 120) {
        Ok(name) => name,
        Err(response) => return response,
    };
    let slug = match required_slug(&payload, "slug", 80) {
        Ok(slug) => slug,
        Err(response) => return response,
    };
    let tenant_id = uuid::Uuid::new_v4().to_string();
    let created_at = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false);
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(error) => return database_error(error),
    };
    let insert = if postgres {
        "INSERT INTO core_tenant (id, name, slug, created_at) VALUES (?, ?, ?, ?::timestamptz)"
    } else {
        "INSERT INTO core_tenant (id, name, slug, created_at) VALUES (?, ?, ?, ?)"
    };
    if let Err(error) = sqlx::query(insert)
        .bind(&tenant_id)
        .bind(&name)
        .bind(&slug)
        .bind(&created_at)
        .execute(&mut *transaction)
        .await
    {
        return unique_or_database_error(error, "slug", "Tenant slug already exists.");
    }
    let membership_id = uuid::Uuid::new_v4().to_string();
    let membership_sql = if postgres {
        "INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) \
         VALUES (?, ?, ?, 'owner', ?::timestamptz)"
    } else {
        "INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) \
         VALUES (?, ?, ?, 'owner', ?)"
    };
    if let Err(error) = sqlx::query(membership_sql)
        .bind(&membership_id)
        .bind(&tenant_id)
        .bind(user.id)
        .bind(&created_at)
        .execute(&mut *transaction)
        .await
    {
        return database_error(error);
    }
    let meta = request_meta(&headers);
    let event = AuditEvent {
        tenant_id: Some(&tenant_id),
        project_id: None,
        event_type: "tenant.created",
        resource_type: "tenant",
        resource_id: &tenant_id,
        outcome: "success",
        actor_id: Some(user.id),
        request_id: &meta.request_id,
        remote_addr: meta.remote_addr.as_deref(),
        user_agent: &meta.user_agent,
        metadata: json!({"slug": slug, "name": name}),
    };
    if let Err(error) = record_event_in_transaction(&mut transaction, postgres, &event).await {
        return database_error_message(error);
    }
    if let Err(error) = transaction.commit().await {
        return database_error(error);
    }
    (
        StatusCode::CREATED,
        Json(json!({
            "id": tenant_id,
            "name": name,
            "slug": slug,
            "created_at": normalize_timestamp(&created_at),
        })),
    )
        .into_response()
}

pub const PROJECT_TEMPLATES: [(&str, &str, &str); 4] = [
    (
        "blank",
        "Blank project",
        "An empty project with no preset capabilities.",
    ),
    (
        "enterprise-data-ai",
        "Enterprise Data & AI Connectors",
        "Enterprise APIs, maps, weather, webhooks and governed data connectors.",
    ),
    (
        "infrastructure-sre",
        "Infrastructure & SRE Ops",
        "Kubernetes, monitoring, alerting, automation and cloud operations.",
    ),
    (
        "baremetal-cloud-native",
        "BareMetal & Cloud Native Infra",
        "Metal3, Ironic, CAPI, bare-metal Kubernetes and GPU clusters.",
    ),
];

pub async fn list_projects(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    Query(query): Query<PageQuery>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return service_unavailable();
    };
    let role = match tenant_role(pool, &tenant_id, user.id).await {
        Ok(Some(role)) => role,
        Ok(None) => return not_found(),
        Err(error) => return database_error_message(error),
    };
    let admin = role == "owner" || role == "admin";
    let postgres = is_postgres(&state);
    let page = pagination(&query, 10);
    let count_sql = if admin {
        "SELECT COUNT(DISTINCT p.id) FROM core_project p WHERE CAST(p.tenant_id AS TEXT) = ?"
    } else {
        "SELECT COUNT(DISTINCT p.id) FROM core_project p \
         JOIN core_projectmembership pm ON pm.project_id = p.id \
         WHERE CAST(p.tenant_id AS TEXT) = ? AND pm.user_id = ?"
    };
    let mut count_query = sqlx::query_scalar::<_, i64>(count_sql).bind(&tenant_id);
    if !admin {
        count_query = count_query.bind(user.id);
    }
    let count = match count_query.fetch_one(pool).await {
        Ok(count) => count,
        Err(error) => return database_error(error),
    };
    let sql = if admin {
        format!(
            "SELECT CAST(p.id AS TEXT), p.name, p.slug, COALESCE(p.template, 'blank'), {} FROM core_project p \
             WHERE CAST(p.tenant_id AS TEXT) = ? ORDER BY p.name LIMIT ? OFFSET ?",
            timestamp_expr(postgres, "p")
        )
    } else {
        format!(
            "SELECT CAST(p.id AS TEXT), p.name, p.slug, COALESCE(p.template, 'blank'), {} FROM core_project p \
             JOIN core_projectmembership pm ON pm.project_id = p.id \
             WHERE CAST(p.tenant_id AS TEXT) = ? AND pm.user_id = ? \
             ORDER BY p.name LIMIT ? OFFSET ?",
            timestamp_expr(postgres, "p")
        )
    };
    let mut rows_query = sqlx::query_as::<_, (String, String, String, String, String)>(
        sqlx::AssertSqlSafe(sql.as_str()),
    )
    .bind(&tenant_id);
    if !admin {
        rows_query = rows_query.bind(user.id);
    }
    let rows = match rows_query
        .bind(page.page_size)
        .bind((page.page - 1) * page.page_size)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(error) => return database_error(error),
    };
    let results: Vec<Value> = rows
        .into_iter()
        .map(|(id, name, slug, template, created_at)| {
            json!({
                "id": id,
                "tenant_id": tenant_id,
                "name": name,
                "slug": slug,
                "template": template,
                "created_at": normalize_timestamp(&created_at),
            })
        })
        .collect();
    let (next, previous) = page_links(
        &headers,
        &format!("/api/v1/tenants/{tenant_id}/projects/"),
        &page,
        count,
    );
    let templates: Vec<Value> = PROJECT_TEMPLATES
        .iter()
        .map(|(id, name, description)| json!({"id": id, "name": name, "description": description}))
        .collect();
    Json(json!({
        "count": count,
        "next": next,
        "previous": previous,
        "results": results,
        "templates": templates,
    }))
    .into_response()
}

pub async fn create_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    body: Bytes,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return service_unavailable();
    };
    let role = match tenant_role(pool, &tenant_id, user.id).await {
        Ok(Some(role)) => role,
        Ok(None) => return not_found(),
        Err(error) => return database_error_message(error),
    };
    if role != "owner" && role != "admin" {
        return error(
            "PERMISSION_DENIED",
            "Permission denied.",
            StatusCode::FORBIDDEN,
        );
    }
    let postgres = is_postgres(&state);
    let payload = match parse_body(&body) {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    let name = match required_string(&payload, "name", 120) {
        Ok(name) => name,
        Err(response) => return response,
    };
    let slug = match required_slug(&payload, "slug", 80) {
        Ok(slug) => slug,
        Err(response) => return response,
    };
    let template = payload
        .get("template")
        .and_then(Value::as_str)
        .unwrap_or("blank");
    if !PROJECT_TEMPLATES.iter().any(|(id, _, _)| *id == template) {
        return error(
            "INVALID_PROJECT_TEMPLATE",
            "Unknown project template.",
            StatusCode::BAD_REQUEST,
        );
    }
    let project_id = uuid::Uuid::new_v4().to_string();
    let created_at = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false);
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(error) => return database_error(error),
    };
    let insert = if postgres {
        "INSERT INTO core_project (id, tenant_id, name, slug, template, created_at) \
         VALUES (?, ?, ?, ?, ?, ?::timestamptz)"
    } else {
        "INSERT INTO core_project (id, tenant_id, name, slug, template, created_at) VALUES (?, ?, ?, ?, ?, ?)"
    };
    if let Err(error) = sqlx::query(insert)
        .bind(&project_id)
        .bind(&tenant_id)
        .bind(&name)
        .bind(&slug)
        .bind(template)
        .bind(&created_at)
        .execute(&mut *transaction)
        .await
    {
        return unique_or_database_error(
            error,
            "slug",
            "Project slug already exists in this tenant.",
        );
    }
    let membership_id = uuid::Uuid::new_v4().to_string();
    let membership_sql = if postgres {
        "INSERT INTO core_projectmembership (id, project_id, user_id, role, created_at) \
         VALUES (?, ?, ?, 'admin', ?::timestamptz)"
    } else {
        "INSERT INTO core_projectmembership (id, project_id, user_id, role, created_at) \
         VALUES (?, ?, ?, 'admin', ?)"
    };
    if let Err(error) = sqlx::query(membership_sql)
        .bind(&membership_id)
        .bind(&project_id)
        .bind(user.id)
        .bind(&created_at)
        .execute(&mut *transaction)
        .await
    {
        return database_error(error);
    }
    let metadata = json!({"slug": slug, "name": name, "template": template});
    if let Err(error) = audit_write(
        &mut transaction,
        &state,
        &tenant_id,
        Some(&project_id),
        "project.created",
        "project",
        &project_id,
        "success",
        user.id,
        &headers,
        metadata,
    )
    .await
    {
        return database_error_message(error);
    }
    if let Err(error) = transaction.commit().await {
        return database_error(error);
    }
    (
        StatusCode::CREATED,
        Json(json!({
            "id": project_id,
            "tenant_id": tenant_id,
            "name": name,
            "slug": slug,
            "template": template,
            "created_at": normalize_timestamp(&created_at),
        })),
    )
        .into_response()
}

pub async fn list_tenant_members(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return service_unavailable();
    };
    let role = match tenant_role(pool, &tenant_id, user.id).await {
        Ok(Some(role)) => role,
        Ok(None) => return not_found(),
        Err(error) => return database_error_message(error),
    };
    if role != "owner" && role != "admin" {
        return error(
            "TENANT_ADMIN_REQUIRED",
            "Tenant administrator permission required.",
            StatusCode::FORBIDDEN,
        );
    }
    match tenant_member_rows(pool, &tenant_id).await {
        Ok(rows) => Json(rows).into_response(),
        Err(error) => database_error_message(error),
    }
}

pub async fn create_tenant_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    body: Bytes,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return service_unavailable();
    };
    let role = match tenant_role(pool, &tenant_id, user.id).await {
        Ok(Some(role)) => role,
        Ok(None) => return not_found(),
        Err(error) => return database_error_message(error),
    };
    if role != "owner" && role != "admin" {
        return error(
            "TENANT_ADMIN_REQUIRED",
            "Tenant administrator permission required.",
            StatusCode::FORBIDDEN,
        );
    }
    let payload = match parse_body(&body) {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    let username = match payload.get("username").and_then(Value::as_str) {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => {
            return error(
                "MEMBERSHIP_INPUT_INVALID",
                "A valid username and role are required.",
                StatusCode::BAD_REQUEST,
            )
        }
    };
    let selected_role = payload
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("member")
        .to_string();
    if !TENANT_ROLES.contains(&selected_role.as_str()) {
        return error(
            "MEMBERSHIP_INPUT_INVALID",
            "A valid username and role are required.",
            StatusCode::BAD_REQUEST,
        );
    }
    if selected_role == "owner" && role != "owner" {
        return error(
            "OWNER_ROLE_REQUIRED",
            "Only an owner can grant the owner role.",
            StatusCode::FORBIDDEN,
        );
    }
    let target = sqlx::query_as::<_, (i64, String, String)>(
        "SELECT id, username, email FROM platform_users WHERE username = ?",
    )
    .bind(&username)
    .fetch_optional(pool)
    .await;
    let target = match target {
        Ok(Some(target)) => target,
        Ok(None) => return not_found(),
        Err(error) => return database_error(error),
    };
    if let Ok(Some(_)) = tenant_role(pool, &tenant_id, target.0).await {
        return error(
            "MEMBERSHIP_EXISTS",
            "User is already a tenant member.",
            StatusCode::CONFLICT,
        );
    }
    let postgres = is_postgres(&state);
    let membership_id = uuid::Uuid::new_v4().to_string();
    let created_at = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false);
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(error) => return database_error(error),
    };
    let insert = if postgres {
        "INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) \
         VALUES (?, ?, ?, ?, ?::timestamptz)"
    } else {
        "INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) \
         VALUES (?, ?, ?, ?, ?)"
    };
    if let Err(error) = sqlx::query(insert)
        .bind(&membership_id)
        .bind(&tenant_id)
        .bind(target.0)
        .bind(&selected_role)
        .bind(&created_at)
        .execute(&mut *transaction)
        .await
    {
        return unique_or_database_error(error, "username", "User is already a tenant member.");
    }
    let metadata = json!({"username": target.1, "role": selected_role});
    if let Err(error) = audit_write(
        &mut transaction,
        &state,
        &tenant_id,
        None,
        "tenant.member.added",
        "tenant_membership",
        &membership_id,
        "success",
        user.id,
        &headers,
        metadata,
    )
    .await
    {
        return database_error_message(error);
    }
    if let Err(error) = transaction.commit().await {
        return database_error(error);
    }
    (
        StatusCode::CREATED,
        Json(json!({
            "id": membership_id,
            "user_id": target.0,
            "username": target.1,
            "email": target.2,
            "role": selected_role,
        })),
    )
        .into_response()
}

pub async fn update_tenant_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, membership_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return service_unavailable();
    };
    let actor_role = match tenant_role(pool, &tenant_id, user.id).await {
        Ok(Some(role)) => role,
        Ok(None) => return not_found(),
        Err(error) => return database_error_message(error),
    };
    if actor_role != "owner" && actor_role != "admin" {
        return error(
            "TENANT_ADMIN_REQUIRED",
            "Tenant administrator permission required.",
            StatusCode::FORBIDDEN,
        );
    }
    let payload = match parse_body(&body) {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    let new_role = match payload.get("role").and_then(Value::as_str) {
        Some(role) if TENANT_ROLES.contains(&role) => role.to_string(),
        _ => {
            return error(
                "MEMBERSHIP_ROLE_INVALID",
                "A valid role is required.",
                StatusCode::BAD_REQUEST,
            )
        }
    };
    let postgres = is_postgres(&state);
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(error) => return database_error(error),
    };
    if postgres {
        if let Err(error) = sqlx::query("SELECT id FROM core_tenant WHERE id = $1 FOR UPDATE")
            .bind(&tenant_id)
            .execute(&mut *transaction)
            .await
        {
            return database_error(error);
        }
    }
    let membership = sqlx::query_as::<_, (String, i64, String, String)>(
        "SELECT role, user_id, username, email FROM core_tenantmembership m \
         JOIN platform_users u ON u.id = m.user_id \
         WHERE CAST(m.id AS TEXT) = ? AND CAST(m.tenant_id AS TEXT) = ?",
    )
    .bind(&membership_id)
    .bind(&tenant_id)
    .fetch_optional(&mut *transaction)
    .await;
    let (old_role, target_id, target_username, target_email) = match membership {
        Ok(Some(row)) => row,
        Ok(None) => return not_found(),
        Err(error) => return database_error(error),
    };
    if (old_role == "owner" || new_role == "owner") && actor_role != "owner" {
        let message = if old_role == "owner" {
            "Only an owner can change an owner role."
        } else {
            "Only an owner can grant the owner role."
        };
        return error("OWNER_ROLE_REQUIRED", message, StatusCode::FORBIDDEN);
    }
    if old_role == "owner" && new_role != "owner" {
        let owners = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM core_tenantmembership \
             WHERE CAST(tenant_id AS TEXT) = ? AND role = 'owner'",
        )
        .bind(&tenant_id)
        .fetch_one(&mut *transaction)
        .await;
        match owners {
            Ok(count) if count <= 1 => {
                return error(
                    "LAST_OWNER_PROTECTED",
                    "A tenant must retain at least one owner.",
                    StatusCode::CONFLICT,
                )
            }
            Ok(_) => {}
            Err(error) => return database_error(error),
        }
    }
    if let Err(error) =
        sqlx::query("UPDATE core_tenantmembership SET role = ? WHERE CAST(id AS TEXT) = ?")
            .bind(&new_role)
            .bind(&membership_id)
            .execute(&mut *transaction)
            .await
    {
        return database_error(error);
    }
    let metadata = json!({
        "username": target_username,
        "old_role": old_role,
        "new_role": new_role,
    });
    if let Err(error) = audit_write(
        &mut transaction,
        &state,
        &tenant_id,
        None,
        "tenant.member.role_changed",
        "tenant_membership",
        &membership_id,
        "success",
        user.id,
        &headers,
        metadata,
    )
    .await
    {
        return database_error_message(error);
    }
    if let Err(error) = transaction.commit().await {
        return database_error(error);
    }
    Json(json!({
        "id": membership_id,
        "user_id": target_id,
        "username": target_username,
        "email": target_email,
        "role": new_role,
    }))
    .into_response()
}

pub async fn delete_tenant_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, membership_id)): Path<(String, String)>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return service_unavailable();
    };
    let actor_role = match tenant_role(pool, &tenant_id, user.id).await {
        Ok(Some(role)) => role,
        Ok(None) => return not_found(),
        Err(error) => return database_error_message(error),
    };
    if actor_role != "owner" && actor_role != "admin" {
        return error(
            "TENANT_ADMIN_REQUIRED",
            "Tenant administrator permission required.",
            StatusCode::FORBIDDEN,
        );
    }
    let postgres = is_postgres(&state);
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(error) => return database_error(error),
    };
    if postgres {
        if let Err(error) = sqlx::query("SELECT id FROM core_tenant WHERE id = $1 FOR UPDATE")
            .bind(&tenant_id)
            .execute(&mut *transaction)
            .await
        {
            return database_error(error);
        }
    }
    let membership = sqlx::query_as::<_, (String, i64, String)>(
        "SELECT role, user_id, username FROM core_tenantmembership m \
         JOIN platform_users u ON u.id = m.user_id \
         WHERE CAST(m.id AS TEXT) = ? AND CAST(m.tenant_id AS TEXT) = ?",
    )
    .bind(&membership_id)
    .bind(&tenant_id)
    .fetch_optional(&mut *transaction)
    .await;
    let (role, target_id, target_username) = match membership {
        Ok(Some(row)) => row,
        Ok(None) => return not_found(),
        Err(error) => return database_error(error),
    };
    if role == "owner" {
        if actor_role != "owner" {
            return error(
                "OWNER_ROLE_REQUIRED",
                "Only an owner can remove an owner.",
                StatusCode::FORBIDDEN,
            );
        }
        let owners = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM core_tenantmembership \
             WHERE CAST(tenant_id AS TEXT) = ? AND role = 'owner'",
        )
        .bind(&tenant_id)
        .fetch_one(&mut *transaction)
        .await;
        match owners {
            Ok(count) if count <= 1 => {
                return error(
                    "LAST_OWNER_PROTECTED",
                    "A tenant must retain at least one owner.",
                    StatusCode::CONFLICT,
                )
            }
            Ok(_) => {}
            Err(error) => return database_error(error),
        }
    }
    if let Err(error) = sqlx::query(
        "DELETE FROM core_projectmembership WHERE user_id = ? AND project_id IN \
         (SELECT id FROM core_project WHERE CAST(tenant_id AS TEXT) = ?)",
    )
    .bind(target_id)
    .bind(&tenant_id)
    .execute(&mut *transaction)
    .await
    {
        return database_error(error);
    }
    if let Err(error) = sqlx::query("DELETE FROM core_tenantmembership WHERE CAST(id AS TEXT) = ?")
        .bind(&membership_id)
        .execute(&mut *transaction)
        .await
    {
        return database_error(error);
    }
    let metadata = json!({"username": target_username, "role": role});
    if let Err(error) = audit_write(
        &mut transaction,
        &state,
        &tenant_id,
        None,
        "tenant.member.removed",
        "tenant_membership",
        &membership_id,
        "success",
        user.id,
        &headers,
        metadata,
    )
    .await
    {
        return database_error_message(error);
    }
    if let Err(error) = transaction.commit().await {
        return database_error(error);
    }
    StatusCode::NO_CONTENT.into_response()
}

pub async fn list_project_members(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return service_unavailable();
    };
    if !match project_access(pool, &tenant_id, &project_id, user.id).await {
        Ok(access) => access,
        Err(error) => return database_error_message(error),
    } {
        return not_found();
    }
    let tenant_admin = match tenant_admin(pool, &tenant_id, user.id).await {
        Ok(value) => value,
        Err(error) => return database_error_message(error),
    };
    if !tenant_admin
        && !match project_admin(pool, &project_id, user.id).await {
            Ok(value) => value,
            Err(error) => return database_error_message(error),
        }
    {
        return error(
            "PROJECT_ADMIN_REQUIRED",
            "Project administrator permission required.",
            StatusCode::FORBIDDEN,
        );
    }
    match project_member_rows(pool, &project_id).await {
        Ok(rows) => Json(rows).into_response(),
        Err(error) => database_error_message(error),
    }
}

pub async fn create_project_member(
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
        return service_unavailable();
    };
    if !match project_access(pool, &tenant_id, &project_id, user.id).await {
        Ok(access) => access,
        Err(error) => return database_error_message(error),
    } {
        return not_found();
    }
    let tenant_admin = match tenant_admin(pool, &tenant_id, user.id).await {
        Ok(value) => value,
        Err(error) => return database_error_message(error),
    };
    if !tenant_admin
        && !match project_admin(pool, &project_id, user.id).await {
            Ok(value) => value,
            Err(error) => return database_error_message(error),
        }
    {
        return error(
            "PROJECT_ADMIN_REQUIRED",
            "Project administrator permission required.",
            StatusCode::FORBIDDEN,
        );
    }
    let payload = match parse_body(&body) {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    let username = match payload.get("username").and_then(Value::as_str) {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => {
            return error(
                "MEMBERSHIP_INPUT_INVALID",
                "A valid username and role are required.",
                StatusCode::BAD_REQUEST,
            )
        }
    };
    let selected_role = payload
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("viewer")
        .to_string();
    if !PROJECT_ROLES.contains(&selected_role.as_str()) {
        return error(
            "MEMBERSHIP_INPUT_INVALID",
            "A valid username and role are required.",
            StatusCode::BAD_REQUEST,
        );
    }
    let target = sqlx::query_as::<_, (i64, String, String)>(
        "SELECT id, username, email FROM platform_users WHERE username = ?",
    )
    .bind(&username)
    .fetch_optional(pool)
    .await;
    let target = match target {
        Ok(Some(target)) => target,
        Ok(None) => return not_found(),
        Err(error) => return database_error(error),
    };
    let tenant_member = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM core_tenantmembership \
         WHERE CAST(tenant_id AS TEXT) = ? AND user_id = ?",
    )
    .bind(&tenant_id)
    .bind(target.0)
    .fetch_one(pool)
    .await;
    match tenant_member {
        Ok(0) => {
            return error(
                "PROJECT_MEMBER_NOT_IN_TENANT",
                "User must belong to the tenant before joining a project.",
                StatusCode::CONFLICT,
            )
        }
        Ok(_) => {}
        Err(error) => return database_error(error),
    }
    let exists = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM core_projectmembership \
         WHERE CAST(project_id AS TEXT) = ? AND user_id = ?",
    )
    .bind(&project_id)
    .bind(target.0)
    .fetch_one(pool)
    .await;
    match exists {
        Ok(0) => {}
        Ok(_) => {
            return error(
                "MEMBERSHIP_EXISTS",
                "User is already a project member.",
                StatusCode::CONFLICT,
            )
        }
        Err(error) => return database_error(error),
    }
    let membership_id = uuid::Uuid::new_v4().to_string();
    let created_at = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false);
    let postgres = is_postgres(&state);
    let insert = if postgres {
        "INSERT INTO core_projectmembership (id, project_id, user_id, role, created_at) \
         VALUES (?, ?, ?, ?, ?::timestamptz)"
    } else {
        "INSERT INTO core_projectmembership (id, project_id, user_id, role, created_at) \
         VALUES (?, ?, ?, ?, ?)"
    };
    if let Err(error) = sqlx::query(insert)
        .bind(&membership_id)
        .bind(&project_id)
        .bind(target.0)
        .bind(&selected_role)
        .bind(&created_at)
        .execute(pool)
        .await
    {
        return unique_or_database_error(error, "username", "User is already a project member.");
    }
    (
        StatusCode::CREATED,
        Json(json!({
            "id": membership_id,
            "user_id": target.0,
            "username": target.1,
            "email": target.2,
            "role": selected_role,
        })),
    )
        .into_response()
}

pub async fn update_project_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id, membership_id)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return service_unavailable();
    };
    if !match project_access(pool, &tenant_id, &project_id, user.id).await {
        Ok(access) => access,
        Err(error) => return database_error_message(error),
    } {
        return not_found();
    }
    let tenant_admin = match tenant_admin(pool, &tenant_id, user.id).await {
        Ok(value) => value,
        Err(error) => return database_error_message(error),
    };
    if !tenant_admin
        && !match project_admin(pool, &project_id, user.id).await {
            Ok(value) => value,
            Err(error) => return database_error_message(error),
        }
    {
        return error(
            "PROJECT_ADMIN_REQUIRED",
            "Project administrator permission required.",
            StatusCode::FORBIDDEN,
        );
    }
    let payload = match parse_body(&body) {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    let new_role = match payload.get("role").and_then(Value::as_str) {
        Some(role) if PROJECT_ROLES.contains(&role) => role.to_string(),
        _ => {
            return error(
                "MEMBERSHIP_ROLE_INVALID",
                "A valid role is required.",
                StatusCode::BAD_REQUEST,
            )
        }
    };
    let postgres = is_postgres(&state);
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(error) => return database_error(error),
    };
    if postgres {
        if let Err(error) = sqlx::query("SELECT id FROM core_project WHERE id = $1 FOR UPDATE")
            .bind(&project_id)
            .execute(&mut *transaction)
            .await
        {
            return database_error(error);
        }
    }
    let membership = sqlx::query_as::<_, (String, i64, String, String)>(
        "SELECT role, user_id, username, email FROM core_projectmembership m \
         JOIN platform_users u ON u.id = m.user_id \
         WHERE CAST(m.id AS TEXT) = ? AND CAST(m.project_id AS TEXT) = ?",
    )
    .bind(&membership_id)
    .bind(&project_id)
    .fetch_optional(&mut *transaction)
    .await;
    let (old_role, target_id, target_username, target_email) = match membership {
        Ok(Some(row)) => row,
        Ok(None) => return not_found(),
        Err(error) => return database_error(error),
    };
    if old_role == "admin" && new_role != "admin" {
        let admins = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM core_projectmembership \
             WHERE CAST(project_id AS TEXT) = ? AND role = 'admin'",
        )
        .bind(&project_id)
        .fetch_one(&mut *transaction)
        .await;
        match admins {
            Ok(count) if count <= 1 => {
                return error(
                    "LAST_PROJECT_ADMIN_PROTECTED",
                    "A project must retain at least one administrator.",
                    StatusCode::CONFLICT,
                )
            }
            Ok(_) => {}
            Err(error) => return database_error(error),
        }
    }
    if let Err(error) =
        sqlx::query("UPDATE core_projectmembership SET role = ? WHERE CAST(id AS TEXT) = ?")
            .bind(&new_role)
            .bind(&membership_id)
            .execute(&mut *transaction)
            .await
    {
        return database_error(error);
    }
    if let Err(error) = transaction.commit().await {
        return database_error(error);
    }
    Json(json!({
        "id": membership_id,
        "user_id": target_id,
        "username": target_username,
        "email": target_email,
        "role": new_role,
    }))
    .into_response()
}

pub async fn delete_project_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id, membership_id)): Path<(String, String, String)>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return service_unavailable();
    };
    if !match project_access(pool, &tenant_id, &project_id, user.id).await {
        Ok(access) => access,
        Err(error) => return database_error_message(error),
    } {
        return not_found();
    }
    let tenant_admin = match tenant_admin(pool, &tenant_id, user.id).await {
        Ok(value) => value,
        Err(error) => return database_error_message(error),
    };
    if !tenant_admin
        && !match project_admin(pool, &project_id, user.id).await {
            Ok(value) => value,
            Err(error) => return database_error_message(error),
        }
    {
        return error(
            "PROJECT_ADMIN_REQUIRED",
            "Project administrator permission required.",
            StatusCode::FORBIDDEN,
        );
    }
    let postgres = is_postgres(&state);
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(error) => return database_error(error),
    };
    if postgres {
        if let Err(error) = sqlx::query("SELECT id FROM core_project WHERE id = $1 FOR UPDATE")
            .bind(&project_id)
            .execute(&mut *transaction)
            .await
        {
            return database_error(error);
        }
    }
    let membership = sqlx::query_as::<_, (String,)>(
        "SELECT role FROM core_projectmembership \
         WHERE CAST(id AS TEXT) = ? AND CAST(project_id AS TEXT) = ?",
    )
    .bind(&membership_id)
    .bind(&project_id)
    .fetch_optional(&mut *transaction)
    .await;
    let role = match membership {
        Ok(Some((role,))) => role,
        Ok(None) => return not_found(),
        Err(error) => return database_error(error),
    };
    if role == "admin" {
        let admins = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM core_projectmembership \
             WHERE CAST(project_id AS TEXT) = ? AND role = 'admin'",
        )
        .bind(&project_id)
        .fetch_one(&mut *transaction)
        .await;
        match admins {
            Ok(count) if count <= 1 => {
                return error(
                    "LAST_PROJECT_ADMIN_PROTECTED",
                    "A project must retain at least one administrator.",
                    StatusCode::CONFLICT,
                )
            }
            Ok(_) => {}
            Err(error) => return database_error(error),
        }
    }
    if let Err(error) = sqlx::query("DELETE FROM core_projectmembership WHERE CAST(id AS TEXT) = ?")
        .bind(&membership_id)
        .execute(&mut *transaction)
        .await
    {
        return database_error(error);
    }
    if let Err(error) = transaction.commit().await {
        return database_error(error);
    }
    StatusCode::NO_CONTENT.into_response()
}

const INVITATION_TTL_SECONDS: i64 = 7 * 24 * 60 * 60;

type InvitationListRow = (String, String, String, i64, i64, Option<i64>);
const INVITATION_MAX_PER_TENANT: i64 = 100;

fn normalize_invitation_email(value: &str) -> Option<String> {
    let email = value.trim().to_ascii_lowercase();
    if email.len() < 3 || email.len() > 254 || !email.is_ascii() {
        return None;
    }
    let (local, domain) = email.split_once('@')?;
    if local.is_empty()
        || domain.is_empty()
        || !domain.contains('.')
        || domain.starts_with('.')
        || domain.ends_with('.')
        || domain.contains("..")
        || email.chars().any(char::is_whitespace)
        || email.chars().any(char::is_control)
    {
        return None;
    }
    Some(email)
}

fn new_invitation_token() -> String {
    format!(
        "inv_{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

fn invitation_timestamp(value: i64) -> String {
    chrono::DateTime::<Utc>::from_timestamp(value, 0)
        .map(|stamp| stamp.to_rfc3339_opts(SecondsFormat::Secs, true))
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_string())
}

fn invitation_status(accepted_at: Option<i64>, expires_at: i64, now: i64) -> &'static str {
    if accepted_at.is_some() {
        "accepted"
    } else if expires_at <= now {
        "expired"
    } else {
        "pending"
    }
}

/// Tenant administrators can create a one-time link bound to an email address.
/// The raw token is returned exactly once; only its SHA-256 hash is stored.
pub async fn create_tenant_invitation(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    body: Bytes,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return service_unavailable();
    };
    let role = match tenant_role(pool, &tenant_id, user.id).await {
        Ok(Some(role)) => role,
        Ok(None) => return not_found(),
        Err(error) => return database_error_message(error),
    };
    if role != "owner" && role != "admin" {
        return error(
            "TENANT_ADMIN_REQUIRED",
            "Tenant administrator permission required.",
            StatusCode::FORBIDDEN,
        );
    }
    let payload = match parse_body(&body) {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    let email = match payload
        .get("email")
        .and_then(Value::as_str)
        .and_then(normalize_invitation_email)
    {
        Some(email) => email,
        None => {
            return error(
                "INVITATION_INPUT_INVALID",
                "A valid email address and role are required.",
                StatusCode::BAD_REQUEST,
            )
        }
    };
    let selected_role = payload
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("member")
        .to_string();
    if !TENANT_ROLES.contains(&selected_role.as_str()) {
        return error(
            "INVITATION_INPUT_INVALID",
            "A valid email address and role are required.",
            StatusCode::BAD_REQUEST,
        );
    }
    if selected_role == "owner" && role != "owner" {
        return error(
            "OWNER_ROLE_REQUIRED",
            "Only an owner can grant the owner role.",
            StatusCode::FORBIDDEN,
        );
    }
    let existing_member: i64 = match sqlx::query_scalar(
        "SELECT COUNT(*) FROM core_tenantmembership membership \
         JOIN platform_users users ON users.id = membership.user_id \
         WHERE CAST(membership.tenant_id AS TEXT) = ? AND LOWER(users.email) = ?",
    )
    .bind(&tenant_id)
    .bind(&email)
    .fetch_one(pool)
    .await
    {
        Ok(count) => count,
        Err(error) => return database_error(error),
    };
    if existing_member > 0 {
        return error(
            "MEMBERSHIP_EXISTS",
            "That email address already belongs to a tenant member.",
            StatusCode::CONFLICT,
        );
    }
    let pending_count: i64 = match sqlx::query_scalar(
        "SELECT COUNT(*) FROM platform_tenant_invitation \
         WHERE CAST(tenant_id AS TEXT) = ? AND email = ? AND accepted_at IS NULL",
    )
    .bind(&tenant_id)
    .bind(&email)
    .fetch_one(pool)
    .await
    {
        Ok(count) => count,
        Err(error) => return database_error(error),
    };
    if pending_count >= INVITATION_MAX_PER_TENANT {
        return error(
            "INVITATION_LIMIT_REACHED",
            "Too many pending invitations for this tenant.",
            StatusCode::CONFLICT,
        );
    }
    let existing_pending: i64 = match sqlx::query_scalar(
        "SELECT COUNT(*) FROM platform_tenant_invitation \
         WHERE CAST(tenant_id AS TEXT) = ? AND email = ? AND accepted_at IS NULL \
         AND expires_at > ?",
    )
    .bind(&tenant_id)
    .bind(&email)
    .bind(Utc::now().timestamp())
    .fetch_one(pool)
    .await
    {
        Ok(count) => count,
        Err(error) => return database_error(error),
    };
    if existing_pending > 0 {
        return error(
            "INVITATION_EXISTS",
            "A pending invitation already exists for that email address.",
            StatusCode::CONFLICT,
        );
    }
    let now = Utc::now().timestamp();
    let expires_at = now + INVITATION_TTL_SECONDS;
    let token = new_invitation_token();
    let token_hash = crate::identity::session_token_hash(&token);
    let invitation_id = uuid::Uuid::new_v4().to_string();
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(error) => return database_error(error),
    };
    if let Err(error) = sqlx::query(
        "INSERT INTO platform_tenant_invitation \
         (id, tenant_id, email, role, token_hash, created_by, created_at, expires_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&invitation_id)
    .bind(&tenant_id)
    .bind(&email)
    .bind(&selected_role)
    .bind(&token_hash)
    .bind(user.id)
    .bind(now)
    .bind(expires_at)
    .execute(&mut *transaction)
    .await
    {
        return unique_or_database_error(
            error,
            "email",
            "A pending invitation already exists for that email address.",
        );
    }
    let metadata = json!({"email": email, "role": selected_role, "expires_at": expires_at});
    if let Err(error) = audit_write(
        &mut transaction,
        &state,
        &tenant_id,
        None,
        "tenant.invitation.created",
        "tenant_invitation",
        &invitation_id,
        "success",
        user.id,
        &headers,
        metadata,
    )
    .await
    {
        return database_error_message(error);
    }
    if let Err(error) = transaction.commit().await {
        return database_error(error);
    }
    (
        StatusCode::CREATED,
        Json(json!({
            "id": invitation_id,
            "tenant_id": tenant_id,
            "email": email,
            "role": selected_role,
            "created_at": invitation_timestamp(now),
            "expires_at": invitation_timestamp(expires_at),
            "status": "pending",
            "token": token,
            "accept_url": format!("/accept-invitation?token={token}"),
        })),
    )
        .into_response()
}

pub async fn list_tenant_invitations(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return service_unavailable();
    };
    let role = match tenant_role(pool, &tenant_id, user.id).await {
        Ok(Some(role)) => role,
        Ok(None) => return not_found(),
        Err(error) => return database_error_message(error),
    };
    if role != "owner" && role != "admin" {
        return error(
            "TENANT_ADMIN_REQUIRED",
            "Tenant administrator permission required.",
            StatusCode::FORBIDDEN,
        );
    }
    let rows: Result<Vec<InvitationListRow>, _> = sqlx::query_as(
        "SELECT id, email, role, created_at, expires_at, accepted_at \
         FROM platform_tenant_invitation WHERE CAST(tenant_id AS TEXT) = ? \
         ORDER BY created_at DESC LIMIT 100",
    )
    .bind(&tenant_id)
    .fetch_all(pool)
    .await;
    let now = Utc::now().timestamp();
    match rows {
        Ok(rows) => Json(
            rows.into_iter()
                .map(|(id, email, role, created_at, expires_at, accepted_at)| {
                    json!({
                        "id": id,
                        "email": email,
                        "role": role,
                        "created_at": invitation_timestamp(created_at),
                        "expires_at": invitation_timestamp(expires_at),
                        "accepted_at": accepted_at.map(invitation_timestamp),
                        "status": invitation_status(accepted_at, expires_at, now),
                    })
                })
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Err(error) => database_error_message(error.to_string()),
    }
}

pub async fn revoke_tenant_invitation(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, invitation_id)): Path<(String, String)>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return service_unavailable();
    };
    let role = match tenant_role(pool, &tenant_id, user.id).await {
        Ok(Some(role)) => role,
        Ok(None) => return not_found(),
        Err(error) => return database_error_message(error),
    };
    if role != "owner" && role != "admin" {
        return error(
            "TENANT_ADMIN_REQUIRED",
            "Tenant administrator permission required.",
            StatusCode::FORBIDDEN,
        );
    }
    let invitation: Option<(Option<i64>,)> = match sqlx::query_as(
        "SELECT accepted_at FROM platform_tenant_invitation \
         WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?",
    )
    .bind(&invitation_id)
    .bind(&tenant_id)
    .fetch_optional(pool)
    .await
    {
        Ok(row) => row,
        Err(error) => return database_error(error),
    };
    let Some((accepted_at,)) = invitation else {
        return not_found();
    };
    if accepted_at.is_some() {
        return error(
            "INVITATION_ALREADY_ACCEPTED",
            "An accepted invitation cannot be revoked.",
            StatusCode::CONFLICT,
        );
    }
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(error) => return database_error(error),
    };
    if let Err(error) = sqlx::query(
        "DELETE FROM platform_tenant_invitation \
         WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ? AND accepted_at IS NULL",
    )
    .bind(&invitation_id)
    .bind(&tenant_id)
    .execute(&mut *transaction)
    .await
    {
        return database_error(error);
    }
    if let Err(error) = audit_write(
        &mut transaction,
        &state,
        &tenant_id,
        None,
        "tenant.invitation.revoked",
        "tenant_invitation",
        &invitation_id,
        "success",
        user.id,
        &headers,
        json!({}),
    )
    .await
    {
        return database_error_message(error);
    }
    if let Err(error) = transaction.commit().await {
        return database_error(error);
    }
    StatusCode::NO_CONTENT.into_response()
}

/// Consumes one invitation for the signed-in user. The invitation is bound to
/// the user's email address, expires, and is claimed with a conditional update
/// so two replicas cannot both accept the same token.
pub async fn accept_tenant_invitation(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return service_unavailable();
    };
    let payload = match parse_body(&body) {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    let token = match payload.get("token").and_then(Value::as_str) {
        Some(value) if !value.is_empty() && value.len() <= 200 => value,
        _ => {
            return error(
                "INVITATION_TOKEN_INVALID",
                "A valid invitation token is required.",
                StatusCode::BAD_REQUEST,
            )
        }
    };
    let token_hash = crate::identity::session_token_hash(token);
    let now = Utc::now().timestamp();
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(error) => return database_error(error),
    };
    let row: Option<(String, String, String, String, Option<i64>)> = match sqlx::query_as(
        "SELECT id, tenant_id, email, role, accepted_at \
         FROM platform_tenant_invitation WHERE token_hash = ?",
    )
    .bind(&token_hash)
    .fetch_optional(&mut *transaction)
    .await
    {
        Ok(row) => row,
        Err(error) => return database_error(error),
    };
    let Some((invitation_id, tenant_id, email, invited_role, accepted_at)) = row else {
        return error(
            "INVITATION_TOKEN_INVALID",
            "This invitation is invalid or no longer exists.",
            StatusCode::BAD_REQUEST,
        );
    };
    if accepted_at.is_some() {
        return error(
            "INVITATION_ALREADY_ACCEPTED",
            "This invitation has already been used.",
            StatusCode::CONFLICT,
        );
    }
    let expires_at: i64 =
        match sqlx::query_scalar("SELECT expires_at FROM platform_tenant_invitation WHERE id = ?")
            .bind(&invitation_id)
            .fetch_one(&mut *transaction)
            .await
        {
            Ok(value) => value,
            Err(error) => return database_error(error),
        };
    if expires_at <= now {
        return error(
            "INVITATION_EXPIRED",
            "This invitation has expired.",
            StatusCode::GONE,
        );
    }
    if user.email.trim().to_ascii_lowercase() != email {
        return error(
            "INVITATION_EMAIL_MISMATCH",
            "Sign in with the email address this invitation was sent to.",
            StatusCode::FORBIDDEN,
        );
    }
    let claimed = sqlx::query(
        "UPDATE platform_tenant_invitation SET accepted_at = ?, accepted_by = ? \
         WHERE id = ? AND accepted_at IS NULL",
    )
    .bind(now)
    .bind(user.id)
    .bind(&invitation_id)
    .execute(&mut *transaction)
    .await;
    match claimed {
        Ok(result) if result.rows_affected() == 1 => {}
        Ok(_) => {
            return error(
                "INVITATION_ALREADY_ACCEPTED",
                "This invitation has already been used.",
                StatusCode::CONFLICT,
            )
        }
        Err(error) => return database_error(error),
    }
    let existing: Option<(String,)> = match sqlx::query_as(
        "SELECT CAST(id AS TEXT) FROM core_tenantmembership \
         WHERE CAST(tenant_id AS TEXT) = ? AND user_id = ? LIMIT 1",
    )
    .bind(&tenant_id)
    .bind(user.id)
    .fetch_optional(&mut *transaction)
    .await
    {
        Ok(row) => row,
        Err(error) => return database_error(error),
    };
    let membership_id = if let Some((membership_id,)) = existing {
        membership_id
    } else {
        let membership_id = uuid::Uuid::new_v4().to_string();
        let created_at = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false);
        let insert = if is_postgres(&state) {
            "INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) \
             VALUES (?, ?, ?, ?, ?::timestamptz)"
        } else {
            "INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) \
             VALUES (?, ?, ?, ?, ?)"
        };
        if let Err(error) = sqlx::query(insert)
            .bind(&membership_id)
            .bind(&tenant_id)
            .bind(user.id)
            .bind(&invited_role)
            .bind(&created_at)
            .execute(&mut *transaction)
            .await
        {
            return unique_or_database_error(error, "username", "User is already a tenant member.");
        }
        membership_id
    };
    let metadata = json!({
        "email": email,
        "role": invited_role,
        "invitation_id": invitation_id
    });
    if let Err(error) = audit_write(
        &mut transaction,
        &state,
        &tenant_id,
        None,
        "tenant.invitation.accepted",
        "tenant_membership",
        &membership_id,
        "success",
        user.id,
        &headers,
        metadata,
    )
    .await
    {
        return database_error_message(error);
    }
    if let Err(error) = transaction.commit().await {
        return database_error(error);
    }
    Json(json!({
        "tenant_id": tenant_id,
        "membership_id": membership_id,
        "role": invited_role,
        "email": email,
    }))
    .into_response()
}

const SERVICE_IDENTITY_TTL_DAYS_MAX: i64 = 3650;
const SERVICE_IDENTITY_MAX_GRANTS: usize = 20;
const SERVICE_ROLES: [&str; 3] = ["admin", "member", "viewer"];

type ServiceIdentityRow = (
    String,
    String,
    i64,
    String,
    i64,
    Option<i64>,
    Option<i64>,
    Option<i64>,
);

fn new_service_token() -> String {
    format!(
        "svc_{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

fn valid_service_name(value: &str) -> Option<String> {
    let name = value.trim();
    if name.is_empty()
        || name.len() > 80
        || name.chars().any(char::is_control)
        || name.contains('\n')
        || name.contains('\r')
    {
        return None;
    }
    Some(name.to_string())
}

fn parse_project_grants(value: Option<&Value>) -> Result<Vec<(String, String)>, Response> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let Some(entries) = value.as_array() else {
        return Err(error(
            "SERVICE_IDENTITY_INPUT_INVALID",
            "project_grants must be an array of project_id and role objects.",
            StatusCode::BAD_REQUEST,
        ));
    };
    if entries.len() > SERVICE_IDENTITY_MAX_GRANTS {
        return Err(error(
            "SERVICE_IDENTITY_INPUT_INVALID",
            "A service identity can hold at most 20 project grants.",
            StatusCode::BAD_REQUEST,
        ));
    }
    let mut grants = Vec::with_capacity(entries.len());
    for entry in entries {
        let project_id = entry
            .get("project_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty() && value.len() <= 64);
        let role = entry
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("viewer");
        let (Some(project_id), true) = (project_id, PROJECT_ROLES.contains(&role)) else {
            return Err(error(
                "SERVICE_IDENTITY_INPUT_INVALID",
                "Each project grant needs a valid project_id and role.",
                StatusCode::BAD_REQUEST,
            ));
        };
        if grants
            .iter()
            .any(|(existing, _): &(String, String)| existing == project_id)
        {
            return Err(error(
                "SERVICE_IDENTITY_INPUT_INVALID",
                "Each project may appear only once in project_grants.",
                StatusCode::BAD_REQUEST,
            ));
        }
        grants.push((project_id.to_string(), role.to_string()));
    }
    Ok(grants)
}

async fn validate_project_grants(
    pool: &sqlx::AnyPool,
    tenant_id: &str,
    grants: &[(String, String)],
) -> Result<(), Response> {
    for (project_id, _) in grants {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM core_project \
             WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?",
        )
        .bind(project_id)
        .bind(tenant_id)
        .fetch_one(pool)
        .await
        .map_err(database_error)?;
        if count == 0 {
            return Err(error(
                "SERVICE_IDENTITY_PROJECT_NOT_FOUND",
                "A project grant references a project outside this tenant.",
                StatusCode::BAD_REQUEST,
            ));
        }
    }
    Ok(())
}

async fn service_project_grants(pool: &sqlx::AnyPool, user_id: i64) -> Result<Vec<Value>, String> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT CAST(project_id AS TEXT), role FROM core_projectmembership \
         WHERE user_id = ? ORDER BY project_id",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await
    .map_err(|error| error.to_string())?;
    Ok(rows
        .into_iter()
        .map(|(project_id, role)| json!({"project_id": project_id, "role": role}))
        .collect())
}

fn service_identity_status(
    revoked_at: Option<i64>,
    expires_at: Option<i64>,
    now: i64,
) -> &'static str {
    if revoked_at.is_some() {
        "revoked"
    } else if expires_at.map(|value| value <= now).unwrap_or(false) {
        "expired"
    } else {
        "active"
    }
}

async fn service_identity_admin_role(
    pool: &sqlx::AnyPool,
    tenant_id: &str,
    user_id: i64,
) -> Result<Option<String>, Response> {
    let actor_is_service: i64 = match sqlx::query_scalar(
        "SELECT COUNT(*) FROM platform_service_identity WHERE user_id = ?",
    )
    .bind(user_id)
    .fetch_one(pool)
    .await
    {
        Ok(count) => count,
        Err(error) => return Err(database_error(error)),
    };
    if actor_is_service > 0 {
        return Err(error(
            "SERVICE_IDENTITY_MANAGEMENT_FORBIDDEN",
            "Service identities cannot create, rotate or revoke other service identities.",
            StatusCode::FORBIDDEN,
        ));
    }
    match tenant_role(pool, tenant_id, user_id).await {
        Ok(Some(role)) if role == "owner" || role == "admin" => Ok(Some(role)),
        Ok(Some(_)) => Err(error(
            "TENANT_ADMIN_REQUIRED",
            "Tenant administrator permission required.",
            StatusCode::FORBIDDEN,
        )),
        Ok(None) => Err(not_found()),
        Err(error) => Err(database_error_message(error)),
    }
}

/// Create a non-interactive platform user with one bearer token. The user row
/// participates in the existing tenant/project membership checks, so no second
/// authorization system is introduced for automation credentials.
pub async fn create_service_identity(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    body: Bytes,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return service_unavailable();
    };
    if let Err(response) = service_identity_admin_role(pool, &tenant_id, user.id).await {
        return response;
    }
    let payload = match parse_body(&body) {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    let name = match payload
        .get("name")
        .and_then(Value::as_str)
        .and_then(valid_service_name)
    {
        Some(name) => name,
        None => {
            return error(
                "SERVICE_IDENTITY_INPUT_INVALID",
                "A service identity needs a name of 1 to 80 characters.",
                StatusCode::BAD_REQUEST,
            )
        }
    };
    let role = payload
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("member")
        .to_string();
    if !SERVICE_ROLES.contains(&role.as_str()) {
        return error(
            "SERVICE_IDENTITY_ROLE_INVALID",
            "Service identities may use admin, member or viewer, not owner.",
            StatusCode::BAD_REQUEST,
        );
    }
    let grants = match parse_project_grants(payload.get("project_grants")) {
        Ok(grants) => grants,
        Err(response) => return response,
    };
    if let Err(response) = validate_project_grants(pool, &tenant_id, &grants).await {
        return response;
    }
    let expires_in_days = match payload.get("expires_in_days") {
        None | Some(Value::Null) => None,
        Some(value) => match value.as_i64() {
            Some(days) if (1..=SERVICE_IDENTITY_TTL_DAYS_MAX).contains(&days) => Some(days),
            _ => {
                return error(
                    "SERVICE_IDENTITY_INPUT_INVALID",
                    "expires_in_days must be between 1 and 3650.",
                    StatusCode::BAD_REQUEST,
                )
            }
        },
    };
    let now = Utc::now().timestamp();
    let expires_at = expires_in_days.map(|days| now + days * 86_400);
    let identity_id = uuid::Uuid::new_v4().to_string();
    let user_uuid = uuid::Uuid::new_v4().simple().to_string();
    let username = format!("svc_{user_uuid}");
    let email = format!("svc-{user_uuid}@service.invalid");
    let token = new_service_token();
    let token_hash = crate::identity::session_token_hash(&token);
    let created_at = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false);
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(error) => return database_error(error),
    };
    let user_id: i64 = match sqlx::query_scalar(
        "INSERT INTO platform_users (username, email, is_active, is_staff, is_superuser, date_joined) \
         VALUES (?, ?, TRUE, FALSE, FALSE, CURRENT_TIMESTAMP) RETURNING id",
    )
    .bind(&username)
    .bind(&email)
    .fetch_one(&mut *transaction)
    .await
    {
        Ok(id) => id,
        Err(error) => return database_error(error),
    };
    let membership_id = uuid::Uuid::new_v4().to_string();
    let insert_membership = if is_postgres(&state) {
        "INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) \
         VALUES (?, ?, ?, ?, ?::timestamptz)"
    } else {
        "INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) \
         VALUES (?, ?, ?, ?, ?)"
    };
    if let Err(error) = sqlx::query(insert_membership)
        .bind(&membership_id)
        .bind(&tenant_id)
        .bind(user_id)
        .bind(&role)
        .bind(&created_at)
        .execute(&mut *transaction)
        .await
    {
        return unique_or_database_error(
            error,
            "username",
            "The service identity user already exists.",
        );
    }
    for (project_id, project_role) in &grants {
        if let Err(error) = sqlx::query(
            "INSERT INTO core_projectmembership (id, project_id, user_id, role, created_at) \
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(project_id)
        .bind(user_id)
        .bind(project_role)
        .bind(&created_at)
        .execute(&mut *transaction)
        .await
        {
            return database_error(error);
        }
    }
    if let Err(error) = sqlx::query(
        "INSERT INTO platform_service_identity \
         (id, tenant_id, name, user_id, role, token_hash, created_by, created_at, updated_at, expires_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&identity_id)
    .bind(&tenant_id)
    .bind(&name)
    .bind(user_id)
    .bind(&role)
    .bind(&token_hash)
    .bind(user.id)
    .bind(now)
    .bind(now)
    .bind(expires_at)
    .execute(&mut *transaction)
    .await
    {
        return database_error(error);
    }
    if let Err(error) = audit_write(
        &mut transaction,
        &state,
        &tenant_id,
        None,
        "tenant.service_identity.created",
        "service_identity",
        &identity_id,
        "success",
        user.id,
        &headers,
        json!({"name": name, "role": role, "expires_at": expires_at, "project_grants": grants.len()}),
    )
    .await
    {
        return database_error_message(error);
    }
    if let Err(error) = transaction.commit().await {
        return database_error(error);
    }
    (
        StatusCode::CREATED,
        Json(json!({
            "id": identity_id,
            "tenant_id": tenant_id,
            "name": name,
            "user_id": user_id,
            "role": role,
            "created_at": invitation_timestamp(now),
            "expires_at": expires_at.map(invitation_timestamp),
            "status": "active",
            "project_grants": grants.into_iter().map(|(project_id, role)| json!({"project_id": project_id, "role": role})).collect::<Vec<_>>(),
            "token": token,
            "token_type": "Bearer",
        })),
    )
        .into_response()
}

pub async fn list_service_identities(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return service_unavailable();
    };
    if let Err(response) = service_identity_admin_role(pool, &tenant_id, user.id).await {
        return response;
    }
    let rows: Result<Vec<ServiceIdentityRow>, _> = sqlx::query_as(
        "SELECT id, name, user_id, role, created_at, expires_at, revoked_at, last_used_at \
         FROM platform_service_identity WHERE CAST(tenant_id AS TEXT) = ? \
         ORDER BY created_at DESC LIMIT 100",
    )
    .bind(&tenant_id)
    .fetch_all(pool)
    .await;
    let now = Utc::now().timestamp();
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => return database_error(error),
    };
    let mut payload = Vec::with_capacity(rows.len());
    for (id, name, user_id, role, created_at, expires_at, revoked_at, last_used_at) in rows {
        let grants = match service_project_grants(pool, user_id).await {
            Ok(grants) => grants,
            Err(error) => return database_error_message(error),
        };
        payload.push(json!({
            "id": id,
            "name": name,
            "user_id": user_id,
            "role": role,
            "created_at": invitation_timestamp(created_at),
            "expires_at": expires_at.map(invitation_timestamp),
            "revoked_at": revoked_at.map(invitation_timestamp),
            "last_used_at": last_used_at.map(invitation_timestamp),
            "status": service_identity_status(revoked_at, expires_at, now),
            "project_grants": grants,
        }));
    }
    Json(payload).into_response()
}

pub async fn update_service_identity(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, identity_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return service_unavailable();
    };
    if let Err(response) = service_identity_admin_role(pool, &tenant_id, user.id).await {
        return response;
    }
    let payload = match parse_body(&body) {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    let target: Option<(i64, String, Option<i64>, Option<i64>)> = match sqlx::query_as(
        "SELECT user_id, role, revoked_at, expires_at FROM platform_service_identity \
         WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?",
    )
    .bind(&identity_id)
    .bind(&tenant_id)
    .fetch_optional(pool)
    .await
    {
        Ok(row) => row,
        Err(error) => return database_error(error),
    };
    let Some((user_id, current_role, revoked_at, expires_at)) = target else {
        return not_found();
    };
    if revoked_at.is_some()
        || expires_at
            .map(|value| value <= Utc::now().timestamp())
            .unwrap_or(false)
    {
        return error(
            "SERVICE_IDENTITY_INACTIVE",
            "A revoked or expired service identity cannot be changed.",
            StatusCode::CONFLICT,
        );
    }
    let role = match payload.get("role") {
        None => None,
        Some(Value::Null) => None,
        Some(value) => match value.as_str() {
            Some(role) if SERVICE_ROLES.contains(&role) => Some(role.to_string()),
            _ => {
                return error(
                    "SERVICE_IDENTITY_ROLE_INVALID",
                    "Service identities may use admin, member or viewer, not owner.",
                    StatusCode::BAD_REQUEST,
                )
            }
        },
    };
    let grants = match payload.get("project_grants") {
        None => None,
        Some(_) => match parse_project_grants(payload.get("project_grants")) {
            Ok(grants) => Some(grants),
            Err(response) => return response,
        },
    };
    if role.is_none() && grants.is_none() {
        return error(
            "SERVICE_IDENTITY_INPUT_INVALID",
            "Provide role or project_grants to update.",
            StatusCode::BAD_REQUEST,
        );
    }
    if let Some(grants) = grants.as_ref() {
        if let Err(response) = validate_project_grants(pool, &tenant_id, grants).await {
            return response;
        }
    }
    let selected_role = role.clone().unwrap_or(current_role);
    let now = Utc::now().timestamp();
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(error) => return database_error(error),
    };
    if role.is_some() {
        if let Err(error) = sqlx::query(
            "UPDATE core_tenantmembership SET role = ? \
             WHERE CAST(tenant_id AS TEXT) = ? AND user_id = ?",
        )
        .bind(&selected_role)
        .bind(&tenant_id)
        .bind(user_id)
        .execute(&mut *transaction)
        .await
        {
            return database_error(error);
        }
    }
    if let Some(grants) = grants.as_ref() {
        if let Err(error) = sqlx::query("DELETE FROM core_projectmembership WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut *transaction)
            .await
        {
            return database_error(error);
        }
        let created_at = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false);
        for (project_id, project_role) in grants {
            if let Err(error) = sqlx::query(
                "INSERT INTO core_projectmembership (id, project_id, user_id, role, created_at) \
                 VALUES (?, ?, ?, ?, ?)",
            )
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(project_id)
            .bind(user_id)
            .bind(project_role)
            .bind(&created_at)
            .execute(&mut *transaction)
            .await
            {
                return database_error(error);
            }
        }
    }
    if let Err(error) = sqlx::query(
        "UPDATE platform_service_identity SET role = ?, updated_at = ? \
         WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?",
    )
    .bind(&selected_role)
    .bind(now)
    .bind(&identity_id)
    .bind(&tenant_id)
    .execute(&mut *transaction)
    .await
    {
        return database_error(error);
    }
    if let Err(error) = audit_write(
        &mut transaction,
        &state,
        &tenant_id,
        None,
        "tenant.service_identity.updated",
        "service_identity",
        &identity_id,
        "success",
        user.id,
        &headers,
        json!({"role": selected_role, "project_grants": grants.as_ref().map(|value| value.len())}),
    )
    .await
    {
        return database_error_message(error);
    }
    if let Err(error) = transaction.commit().await {
        return database_error(error);
    }
    Json(json!({
        "id": identity_id,
        "role": selected_role,
        "project_grants": grants.map(|value| value.into_iter().map(|(project_id, role)| json!({"project_id": project_id, "role": role})).collect::<Vec<_>>()),
    }))
    .into_response()
}

pub async fn rotate_service_identity(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, identity_id)): Path<(String, String)>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return service_unavailable();
    };
    if let Err(response) = service_identity_admin_role(pool, &tenant_id, user.id).await {
        return response;
    }
    let target: Option<(Option<i64>, Option<i64>)> = match sqlx::query_as(
        "SELECT revoked_at, expires_at FROM platform_service_identity \
         WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?",
    )
    .bind(&identity_id)
    .bind(&tenant_id)
    .fetch_optional(pool)
    .await
    {
        Ok(row) => row,
        Err(error) => return database_error(error),
    };
    let Some((revoked_at, expires_at)) = target else {
        return not_found();
    };
    if revoked_at.is_some()
        || expires_at
            .map(|value| value <= Utc::now().timestamp())
            .unwrap_or(false)
    {
        return error(
            "SERVICE_IDENTITY_INACTIVE",
            "A revoked or expired service identity cannot be rotated.",
            StatusCode::CONFLICT,
        );
    }
    let token = new_service_token();
    let token_hash = crate::identity::session_token_hash(&token);
    let now = Utc::now().timestamp();
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(error) => return database_error(error),
    };
    if let Err(error) = sqlx::query(
        "UPDATE platform_service_identity SET token_hash = ?, updated_at = ?, last_used_at = NULL \
         WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?",
    )
    .bind(&token_hash)
    .bind(now)
    .bind(&identity_id)
    .bind(&tenant_id)
    .execute(&mut *transaction)
    .await
    {
        return database_error(error);
    }
    if let Err(error) = audit_write(
        &mut transaction,
        &state,
        &tenant_id,
        None,
        "tenant.service_identity.rotated",
        "service_identity",
        &identity_id,
        "success",
        user.id,
        &headers,
        json!({}),
    )
    .await
    {
        return database_error_message(error);
    }
    if let Err(error) = transaction.commit().await {
        return database_error(error);
    }
    Json(json!({"id": identity_id, "token": token, "token_type": "Bearer"})).into_response()
}

pub async fn revoke_service_identity(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, identity_id)): Path<(String, String)>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return service_unavailable();
    };
    if let Err(response) = service_identity_admin_role(pool, &tenant_id, user.id).await {
        return response;
    }
    let target: Option<(i64, Option<i64>)> = match sqlx::query_as(
        "SELECT user_id, revoked_at FROM platform_service_identity \
         WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?",
    )
    .bind(&identity_id)
    .bind(&tenant_id)
    .fetch_optional(pool)
    .await
    {
        Ok(row) => row,
        Err(error) => return database_error(error),
    };
    let Some((user_id, revoked_at)) = target else {
        return not_found();
    };
    if revoked_at.is_some() {
        return StatusCode::NO_CONTENT.into_response();
    }
    let now = Utc::now().timestamp();
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(error) => return database_error(error),
    };
    if let Err(error) = sqlx::query(
        "UPDATE platform_service_identity SET revoked_at = ?, updated_at = ? \
         WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ? AND revoked_at IS NULL",
    )
    .bind(now)
    .bind(now)
    .bind(&identity_id)
    .bind(&tenant_id)
    .execute(&mut *transaction)
    .await
    {
        return database_error(error);
    }
    if let Err(error) = sqlx::query("UPDATE platform_users SET is_active = FALSE WHERE id = ?")
        .bind(user_id)
        .execute(&mut *transaction)
        .await
    {
        return database_error(error);
    }
    if let Err(error) = sqlx::query(
        "DELETE FROM core_tenantmembership WHERE user_id = ? AND CAST(tenant_id AS TEXT) = ?",
    )
    .bind(user_id)
    .bind(&tenant_id)
    .execute(&mut *transaction)
    .await
    {
        return database_error(error);
    }
    if let Err(error) = sqlx::query("DELETE FROM core_projectmembership WHERE user_id = ?")
        .bind(user_id)
        .execute(&mut *transaction)
        .await
    {
        return database_error(error);
    }
    if let Err(error) = audit_write(
        &mut transaction,
        &state,
        &tenant_id,
        None,
        "tenant.service_identity.revoked",
        "service_identity",
        &identity_id,
        "success",
        user.id,
        &headers,
        json!({}),
    )
    .await
    {
        return database_error_message(error);
    }
    if let Err(error) = transaction.commit().await {
        return database_error(error);
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn require_user(state: &AppState, headers: &HeaderMap) -> Result<SessionUser, Response> {
    let Some(pool) = state.identity_pool.as_ref() else {
        return Err(service_unavailable());
    };
    match authenticate(pool, headers).await {
        Ok(user) => Ok(user),
        Err(AuthError::Unauthenticated(_)) => Err(error(
            "AUTHENTICATION_REQUIRED",
            "Authentication required.",
            StatusCode::UNAUTHORIZED,
        )),
        Err(AuthError::Unavailable(message)) => {
            tracing::error!(%message, "rust api could not resolve the session");
            Err(service_unavailable())
        }
    }
}

fn error(code: &str, message: &str, status: StatusCode) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message, "details": {}}})),
    )
        .into_response()
}

fn not_found() -> Response {
    error("NOT_FOUND", "Resource not found.", StatusCode::NOT_FOUND)
}

fn service_unavailable() -> Response {
    error(
        "SERVICE_UNAVAILABLE",
        "The service is temporarily unavailable.",
        StatusCode::SERVICE_UNAVAILABLE,
    )
}

fn database_error(error: sqlx::Error) -> Response {
    tracing::error!(%error, "rust api database operation failed");
    service_unavailable()
}

fn database_error_message(message: String) -> Response {
    tracing::error!(%message, "rust api database operation failed");
    service_unavailable()
}

pub(crate) fn is_postgres(state: &AppState) -> bool {
    state
        .config
        .database_url
        .as_deref()
        .map(is_postgres_url)
        .unwrap_or(false)
}

/// The engine behind a connection string, as reported by the readiness probe.
pub(crate) fn dialect_name(url: &str) -> &'static str {
    if is_postgres_url(url) {
        "postgresql"
    } else if url.starts_with("sqlite:") {
        "sqlite"
    } else {
        "unknown"
    }
}

fn is_postgres_url(url: &str) -> bool {
    url.starts_with("postgres://") || url.starts_with("postgresql://")
}

pub(crate) fn timestamp_expr(postgres: bool, alias: &str) -> String {
    timestamp_field_expr(postgres, alias, "created_at")
}

pub(crate) fn timestamp_field_expr(postgres: bool, alias: &str, field: &str) -> String {
    if postgres {
        format!("to_char({alias}.{field} AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')")
    } else {
        format!("strftime('%Y-%m-%dT%H:%M:%fZ', {alias}.{field})")
    }
}

pub(crate) fn normalize_timestamp(value: &str) -> String {
    if let Ok(timestamp) = chrono::DateTime::parse_from_rfc3339(value) {
        return format_timestamp(timestamp.with_timezone(&Utc));
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.fZ", "%Y-%m-%d %H:%M:%S%.f"] {
        if let Ok(timestamp) = NaiveDateTime::parse_from_str(value, format) {
            return format_timestamp(timestamp.and_utc());
        }
    }
    value.to_string()
}

fn format_timestamp(timestamp: chrono::DateTime<Utc>) -> String {
    if timestamp.timestamp_subsec_micros() == 0 {
        timestamp.format("%Y-%m-%dT%H:%M:%SZ").to_string()
    } else {
        timestamp.format("%Y-%m-%dT%H:%M:%S.%6fZ").to_string()
    }
}

fn parse_body(body: &Bytes) -> Result<Value, Response> {
    let value: Value = serde_json::from_slice(body).map_err(|_| {
        error(
            "INVALID_REQUEST",
            "Request could not be processed.",
            StatusCode::BAD_REQUEST,
        )
    })?;
    if !value.is_object() {
        return Err(error(
            "INVALID_REQUEST",
            "Request could not be processed.",
            StatusCode::BAD_REQUEST,
        ));
    }
    Ok(value)
}

fn validation_error(field: &str, message: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "error": {
                "code": "INVALID_REQUEST",
                "message": "Request could not be processed.",
                "details": { field: [message] },
            }
        })),
    )
        .into_response()
}

fn required_string(payload: &Value, field: &str, max: usize) -> Result<String, Response> {
    match payload.get(field).and_then(Value::as_str) {
        Some(value) if !value.trim().is_empty() && value.chars().count() <= max => {
            Ok(value.to_string())
        }
        Some(value) if value.trim().is_empty() => {
            Err(validation_error(field, "This field may not be blank."))
        }
        Some(_) => Err(validation_error(
            field,
            &format!("Ensure this field has no more than {max} characters."),
        )),
        None => Err(validation_error(field, "This field is required.")),
    }
}

fn required_slug(payload: &Value, field: &str, max: usize) -> Result<String, Response> {
    let value = required_string(payload, field, max)?;
    if value
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || character == '-' || character == '_')
    {
        Ok(value)
    } else {
        Err(validation_error(
            field,
            "Enter a valid “slug” consisting of letters, numbers, underscores or hyphens.",
        ))
    }
}

fn unique_or_database_error(failure: sqlx::Error, field: &str, message: &str) -> Response {
    let text = failure.to_string().to_lowercase();
    if text.contains("unique") || text.contains("duplicate") {
        if field == "username" {
            return error("MEMBERSHIP_EXISTS", message, StatusCode::CONFLICT);
        }
        return validation_error(field, message);
    }
    database_error(failure)
}

fn pagination(query: &PageQuery, default_size: i64) -> Pagination {
    let page = query
        .page
        .as_deref()
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(1);
    let page_size = query
        .page_size
        .as_deref()
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default_size)
        .min(100);
    Pagination { page, page_size }
}

fn page_links(
    headers: &HeaderMap,
    path: &str,
    page: &Pagination,
    count: i64,
) -> (Option<String>, Option<String>) {
    let base = absolute_base(headers);
    let pages = if count == 0 {
        0
    } else {
        (count + page.page_size - 1) / page.page_size
    };
    let next = if page.page < pages {
        Some(format!(
            "{base}{path}?page={}&page_size={}",
            page.page + 1,
            page.page_size
        ))
    } else {
        None
    };
    let previous = if page.page > 1 {
        Some(format!(
            "{base}{path}?page={}&page_size={}",
            page.page - 1,
            page.page_size
        ))
    } else {
        None
    };
    (next, previous)
}

fn absolute_base(headers: &HeaderMap) -> String {
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next())
        .unwrap_or("http");
    let host = headers
        .get("x-forwarded-host")
        .and_then(|value| value.to_str().ok())
        .or_else(|| headers.get("host").and_then(|value| value.to_str().ok()))
        .unwrap_or("localhost");
    format!("{proto}://{host}")
}

fn request_meta(headers: &HeaderMap) -> RequestMeta {
    let request_id = headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .chars()
        .take(64)
        .collect();
    let user_agent = headers
        .get("user-agent")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .chars()
        .take(256)
        .collect();
    let remote_addr = headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next())
        .map(str::trim)
        .and_then(|value| value.parse::<SocketAddr>().ok())
        .map(|address| address.ip().to_string())
        .or_else(|| {
            headers
                .get("x-real-ip")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<std::net::IpAddr>().ok())
                .map(|address| address.to_string())
        });
    RequestMeta {
        request_id,
        remote_addr,
        user_agent,
    }
}

pub(crate) async fn tenant_role(
    pool: &sqlx::AnyPool,
    tenant_id: &str,
    user_id: i64,
) -> Result<Option<String>, String> {
    sqlx::query_scalar::<_, String>(
        "SELECT role FROM core_tenantmembership \
         WHERE CAST(tenant_id AS TEXT) = ? AND user_id = ?",
    )
    .bind(tenant_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| error.to_string())
}

pub(crate) async fn tenant_admin(
    pool: &sqlx::AnyPool,
    tenant_id: &str,
    user_id: i64,
) -> Result<bool, String> {
    Ok(matches!(
        tenant_role(pool, tenant_id, user_id).await?,
        Some(role) if role == "owner" || role == "admin"
    ))
}

/// Project editor permission, scoped to the project's own tenant. A tenant
/// administrator only counts inside that tenant, and the project id must
/// actually belong to the tenant in the path.
pub(crate) async fn project_editor(
    pool: &sqlx::AnyPool,
    tenant_id: &str,
    project_id: &str,
    user_id: i64,
) -> Result<bool, String> {
    let belongs = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM core_project \
         WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?",
    )
    .bind(project_id)
    .bind(tenant_id)
    .fetch_one(pool)
    .await
    .map_err(|error| error.to_string())?;
    if belongs == 0 {
        return Ok(false);
    }
    if tenant_admin(pool, tenant_id, user_id).await? {
        return Ok(true);
    }
    let role = sqlx::query_scalar::<_, String>(
        "SELECT role FROM core_projectmembership \
         WHERE CAST(project_id AS TEXT) = ? AND user_id = ?",
    )
    .bind(project_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| error.to_string())?;
    Ok(matches!(role.as_deref(), Some("admin") | Some("editor")))
}

pub(crate) async fn project_access(
    pool: &sqlx::AnyPool,
    tenant_id: &str,
    project_id: &str,
    user_id: i64,
) -> Result<bool, String> {
    let project = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM core_project \
         WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?",
    )
    .bind(project_id)
    .bind(tenant_id)
    .fetch_one(pool)
    .await
    .map_err(|error| error.to_string())?;
    if project == 0 {
        return Ok(false);
    }
    if tenant_admin(pool, tenant_id, user_id).await? {
        return Ok(true);
    }
    let member = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM core_projectmembership \
         WHERE CAST(project_id AS TEXT) = ? AND user_id = ?",
    )
    .bind(project_id)
    .bind(user_id)
    .fetch_one(pool)
    .await
    .map_err(|error| error.to_string())?;
    Ok(member > 0)
}

async fn project_admin(
    pool: &sqlx::AnyPool,
    project_id: &str,
    user_id: i64,
) -> Result<bool, String> {
    let role = sqlx::query_scalar::<_, String>(
        "SELECT role FROM core_projectmembership \
         WHERE CAST(project_id AS TEXT) = ? AND user_id = ?",
    )
    .bind(project_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| error.to_string())?;
    Ok(role.as_deref() == Some("admin"))
}

async fn tenant_member_rows(pool: &sqlx::AnyPool, tenant_id: &str) -> Result<Vec<Value>, String> {
    let rows = sqlx::query_as::<_, (String, i64, String, String, String)>(
        "SELECT CAST(m.id AS TEXT), m.user_id, u.username, u.email, m.role \
         FROM core_tenantmembership m JOIN platform_users u ON u.id = m.user_id \
         WHERE CAST(m.tenant_id AS TEXT) = ? ORDER BY u.username",
    )
    .bind(tenant_id)
    .fetch_all(pool)
    .await
    .map_err(|error| error.to_string())?;
    Ok(rows
        .into_iter()
        .map(|(id, user_id, username, email, role)| {
            json!({"id": id, "user_id": user_id, "username": username, "email": email, "role": role})
        })
        .collect())
}

async fn project_member_rows(pool: &sqlx::AnyPool, project_id: &str) -> Result<Vec<Value>, String> {
    let rows = sqlx::query_as::<_, (String, i64, String, String, String)>(
        "SELECT CAST(m.id AS TEXT), m.user_id, u.username, u.email, m.role \
         FROM core_projectmembership m JOIN platform_users u ON u.id = m.user_id \
         WHERE CAST(m.project_id AS TEXT) = ? ORDER BY u.username",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await
    .map_err(|error| error.to_string())?;
    Ok(rows
        .into_iter()
        .map(|(id, user_id, username, email, role)| {
            json!({"id": id, "user_id": user_id, "username": username, "email": email, "role": role})
        })
        .collect())
}

#[allow(clippy::too_many_arguments)]
async fn audit_write(
    transaction: &mut sqlx::Transaction<'_, sqlx::Any>,
    state: &AppState,
    tenant_id: &str,
    project_id: Option<&str>,
    event_type: &str,
    resource_type: &str,
    resource_id: &str,
    outcome: &str,
    actor_id: i64,
    headers: &HeaderMap,
    metadata: Value,
) -> Result<(), String> {
    let meta = request_meta(headers);
    let event = AuditEvent {
        tenant_id: Some(tenant_id),
        project_id,
        event_type,
        resource_type,
        resource_id,
        outcome,
        actor_id: Some(actor_id),
        request_id: &meta.request_id,
        remote_addr: meta.remote_addr.as_deref(),
        user_agent: &meta.user_agent,
        metadata,
    };
    record_event_in_transaction(transaction, is_postgres(state), &event).await
}

#[cfg(test)]
mod dialect_tests {
    use super::dialect_name;

    #[test]
    fn names_the_engine_from_the_url() {
        assert_eq!(dialect_name("postgres://u@h/db"), "postgresql");
        assert_eq!(dialect_name("postgresql://u@h/db"), "postgresql");
        assert_eq!(dialect_name("sqlite:///tmp/preview.db"), "sqlite");
        assert_eq!(dialect_name("mysql://u@h/db"), "unknown");
    }
}
