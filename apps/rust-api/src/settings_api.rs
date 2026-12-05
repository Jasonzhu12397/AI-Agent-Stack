#![allow(clippy::result_large_err)]

//! Native tenant and project settings sections.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Map, Value};
use sqlx::{AnyPool, Row};

use crate::context::{authenticate, AuthError};
use crate::proxy::AppState;
use crate::tenancy::is_postgres;

const SECTIONS: [&str; 6] = [
    "general",
    "notifications",
    "work-mode",
    "data-controls",
    "privacy",
    "plugin-egress",
];

struct Scope {
    tenant: String,
    project: Option<String>,
}

pub async fn tenant_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, section)): Path<(String, String)>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !SECTIONS.contains(&section.as_str()) {
        return not_found();
    }
    if let Err(response) = require_tenant_member(pool, &tenant_id, user.id).await {
        return response;
    }
    let scope = Scope {
        tenant: canonical(&tenant_id),
        project: None,
    };
    match read_values(pool, &scope, &section).await {
        Ok(stored) => payload("tenant", &section, stored, None).into_response(),
        Err(response) => response,
    }
}

pub async fn tenant_patch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, section)): Path<(String, String)>,
    body: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !SECTIONS.contains(&section.as_str()) {
        return not_found();
    }
    if let Err(response) = require_tenant_admin(pool, &tenant_id, user.id).await {
        return response;
    }
    let Json(body) = match body {
        Ok(body) => body,
        Err(_) => {
            return invalid(
                "Values must be an object.",
                json!({"values": ["must be an object"]}),
            )
        }
    };
    let values = body.get("values").cloned().unwrap_or(body);
    let Some(object) = values.as_object() else {
        return invalid(
            "Values must be an object.",
            json!({"values": ["must be an object"]}),
        );
    };
    let cleaned = match validate_section(&section, object) {
        Ok(cleaned) => cleaned,
        Err(response) => return response,
    };
    let existing = match read_values(
        pool,
        &Scope {
            tenant: canonical(&tenant_id),
            project: None,
        },
        &section,
    )
    .await
    {
        Ok(values) => values,
        Err(response) => return response,
    };
    let mut merged = existing.as_object().cloned().unwrap_or_default();
    for (key, value) in cleaned.as_object().into_iter().flatten() {
        merged.insert(key.clone(), value.clone());
    }
    let stored = Value::Object(merged);
    let scope = Scope {
        tenant: canonical(&tenant_id),
        project: None,
    };
    match write_values(&state, pool, &scope, &section, &stored, user.id).await {
        Ok(()) => {}
        Err(response) => return response,
    }
    audit(
        &state,
        pool,
        &scope,
        user.id,
        "settings.tenant.updated",
        "tenant_setting",
        &section,
        &cleaned,
    )
    .await;
    match read_row(pool, &scope, &section).await {
        Ok(row) => payload(
            "tenant",
            &section,
            stored,
            row.and_then(|row| row.updated_at),
        )
        .into_response(),
        Err(response) => response,
    }
}

pub async fn project_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id, section)): Path<(String, String, String)>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !SECTIONS.contains(&section.as_str()) {
        return not_found();
    }
    let scope = Scope {
        tenant: canonical(&tenant_id),
        project: Some(canonical(&project_id)),
    };
    if let Err(response) = require_project_member(pool, &scope, user.id).await {
        return response;
    }
    let tenant_values = match read_values(
        pool,
        &Scope {
            tenant: scope.tenant.clone(),
            project: None,
        },
        &section,
    )
    .await
    {
        Ok(values) => values,
        Err(response) => return response,
    };
    let project_values = match read_values(pool, &scope, &section).await {
        Ok(values) => values,
        Err(response) => return response,
    };
    let defaults = section_defaults(&section);
    let (effective, sources) = fold_project(&defaults, &tenant_values, &project_values);
    let updated_at = read_row(pool, &scope, &section)
        .await
        .ok()
        .flatten()
        .and_then(|row| row.updated_at);
    Json(json!({
        "section": section,
        "scope": "project",
        "values": project_values,
        "effective": effective,
        "defaults": defaults,
        "sources": sources,
        "updated_at": updated_at,
    }))
    .into_response()
}

pub async fn project_patch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id, section)): Path<(String, String, String)>,
    body: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !SECTIONS.contains(&section.as_str()) {
        return not_found();
    }
    let scope = Scope {
        tenant: canonical(&tenant_id),
        project: Some(canonical(&project_id)),
    };
    if let Err(response) = require_project_admin(pool, &scope, user.id).await {
        return response;
    }
    let Json(body) = match body {
        Ok(body) => body,
        Err(_) => {
            return invalid(
                "Values must be an object.",
                json!({"values": ["must be an object"]}),
            )
        }
    };
    let values = body.get("values").cloned().unwrap_or(body);
    let Some(object) = values.as_object() else {
        return invalid(
            "Values must be an object.",
            json!({"values": ["must be an object"]}),
        );
    };
    let cleaned = match validate_section(&section, object) {
        Ok(cleaned) => cleaned,
        Err(response) => return response,
    };
    let existing = match read_values(pool, &scope, &section).await {
        Ok(values) => values,
        Err(response) => return response,
    };
    let mut merged = existing.as_object().cloned().unwrap_or_default();
    for (key, value) in cleaned.as_object().into_iter().flatten() {
        merged.insert(key.clone(), value.clone());
    }
    let stored = Value::Object(merged);
    match write_values(&state, pool, &scope, &section, &stored, user.id).await {
        Ok(()) => {}
        Err(response) => return response,
    }
    audit(
        &state,
        pool,
        &scope,
        user.id,
        "settings.project.updated",
        "project_setting",
        &section,
        &cleaned,
    )
    .await;
    let tenant_values = match read_values(
        pool,
        &Scope {
            tenant: scope.tenant.clone(),
            project: None,
        },
        &section,
    )
    .await
    {
        Ok(values) => values,
        Err(response) => return response,
    };
    let defaults = section_defaults(&section);
    let (effective, sources) = fold_project(&defaults, &tenant_values, &stored);
    let updated_at = read_row(pool, &scope, &section)
        .await
        .ok()
        .flatten()
        .and_then(|row| row.updated_at);
    Json(json!({
        "section": section,
        "scope": "project",
        "values": stored,
        "effective": effective,
        "defaults": defaults,
        "sources": sources,
        "updated_at": updated_at,
    }))
    .into_response()
}

struct SettingRow {
    values: Value,
    updated_at: Option<String>,
}

async fn read_row(
    pool: &AnyPool,
    scope: &Scope,
    section: &str,
) -> Result<Option<SettingRow>, Response> {
    let sql = if scope.project.is_some() {
        "SELECT CAST(\"values\" AS TEXT) AS values_text, CAST(updated_at AS TEXT) AS updated_text \
         FROM core_projectsetting WHERE CAST(project_id AS TEXT) = ? AND section = ? LIMIT 1"
    } else {
        "SELECT CAST(\"values\" AS TEXT) AS values_text, CAST(updated_at AS TEXT) AS updated_text \
         FROM core_tenantsetting WHERE CAST(tenant_id AS TEXT) = ? AND section = ? LIMIT 1"
    };
    let mut query = sqlx::query(sql);
    query = if let Some(project) = &scope.project {
        query.bind(project)
    } else {
        query.bind(&scope.tenant)
    };
    let row = query
        .bind(section)
        .fetch_optional(pool)
        .await
        .map_err(|error| database_error(error.to_string()))?;
    Ok(row.map(|row| SettingRow {
        values: row
            .try_get::<String, _>("values_text")
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_else(|| json!({})),
        updated_at: row.try_get::<String, _>("updated_text").ok(),
    }))
}

async fn read_values(pool: &AnyPool, scope: &Scope, section: &str) -> Result<Value, Response> {
    Ok(read_row(pool, scope, section)
        .await?
        .map(|row| row.values)
        .unwrap_or_else(|| json!({})))
}

async fn write_values(
    state: &AppState,
    pool: &AnyPool,
    scope: &Scope,
    section: &str,
    values: &Value,
    user_id: i64,
) -> Result<(), Response> {
    let now = if is_postgres(state) {
        "NOW()"
    } else {
        "datetime('now')"
    };
    let id = uuid::Uuid::new_v4().simple().to_string();
    let text = values.to_string();
    let sql = if scope.project.is_some() {
        format!(
            "INSERT INTO core_projectsetting (id, \"values\", updated_at, tenant_id, project_id, section, updated_by_id) \
             VALUES (?, ?, {now}, ?, ?, ?, ?) \
             ON CONFLICT (project_id, section) DO UPDATE SET \"values\" = excluded.\"values\", \
             updated_by_id = excluded.updated_by_id, updated_at = {now}"
        )
    } else {
        format!(
            "INSERT INTO core_tenantsetting (id, \"values\", updated_at, tenant_id, section, updated_by_id) \
             VALUES (?, ?, {now}, ?, ?, ?) \
             ON CONFLICT (tenant_id, section) DO UPDATE SET \"values\" = excluded.\"values\", \
             updated_by_id = excluded.updated_by_id, updated_at = {now}"
        )
    };
    let query = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&id)
        .bind(&text)
        .bind(&scope.tenant);
    let query = if let Some(project) = &scope.project {
        query.bind(project)
    } else {
        query
    };
    if let Err(error) = query.bind(section).bind(user_id).execute(pool).await {
        return Err(database_error(error.to_string()));
    }
    Ok(())
}

fn payload(scope: &str, section: &str, stored: Value, updated_at: Option<String>) -> Response {
    let defaults = section_defaults(section);
    let (effective, sources) = fold(&defaults, &stored);
    Json(json!({
        "section": section,
        "scope": scope,
        "values": stored,
        "effective": effective,
        "defaults": defaults,
        "sources": sources,
        "updated_at": updated_at,
    }))
    .into_response()
}

fn section_defaults(section: &str) -> Value {
    match section {
        "general" => {
            json!({"default_landing_page": "dashboard", "items_per_page": 20, "compact_mode": false})
        }
        "notifications" => {
            json!({"email_digest": "off", "mention_alerts": true, "system_alerts": true, "quiet_hours_enabled": false})
        }
        "work-mode" => {
            json!({
                "default_execution_mode": "review",
                "require_confirmation": true,
                "auto_continue": false,
                "max_concurrency": 4,
                "workspace_default_branch": "main",
                "execution_timeout_seconds": 300
            })
        }
        "data-controls" => {
            json!({"retention_days": 365, "allow_cloud_sync": false, "export_enabled": true})
        }
        "plugin-egress" => {
            json!({"allowed_hosts": Vec::<String>::new()})
        }
        "privacy" => {
            json!({"profile_visible": false, "analytics_opt_out": false, "telemetry_enabled": true})
        }
        _ => json!({}),
    }
}

fn fold(defaults: &Value, stored: &Value) -> (Value, Value) {
    let mut effective = defaults.as_object().cloned().unwrap_or_default();
    let mut sources = effective
        .keys()
        .map(|key| (key.clone(), json!("default")))
        .collect::<Map<String, Value>>();
    if let Some(stored) = stored.as_object() {
        for (key, value) in stored {
            effective.insert(key.clone(), value.clone());
            sources.insert(key.clone(), json!("tenant"));
        }
    }
    (Value::Object(effective), Value::Object(sources))
}

fn fold_project(defaults: &Value, tenant: &Value, project: &Value) -> (Value, Value) {
    let mut effective = defaults.as_object().cloned().unwrap_or_default();
    let mut sources = effective
        .keys()
        .map(|key| (key.clone(), json!("default")))
        .collect::<Map<String, Value>>();
    for (layer, source) in [(tenant, "tenant"), (project, "project")] {
        if let Some(values) = layer.as_object() {
            for (key, value) in values {
                effective.insert(key.clone(), value.clone());
                sources.insert(key.clone(), json!(source));
            }
        }
    }
    (Value::Object(effective), Value::Object(sources))
}

/// Project work-mode settings, folded from defaults, tenant and project rows.
/// These bound real execution, not just the settings table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkModeLimits {
    pub execution_timeout_seconds: u64,
    pub run_parallelism: u32,
    pub auto_continue: bool,
    pub confirm_destructive: bool,
}

impl Default for WorkModeLimits {
    fn default() -> Self {
        Self {
            execution_timeout_seconds: 300,
            run_parallelism: 4,
            auto_continue: false,
            confirm_destructive: true,
        }
    }
}

pub fn merge_work_mode(defaults: &Value, tenant: &Value, project: &Value) -> WorkModeLimits {
    let (effective, _) = fold_project(defaults, tenant, project);
    let fallback = WorkModeLimits::default();
    let timeout = effective
        .get("execution_timeout_seconds")
        .and_then(Value::as_u64)
        .unwrap_or(fallback.execution_timeout_seconds)
        .clamp(30, 3600);
    let parallelism = effective
        .get("max_concurrency")
        .and_then(Value::as_u64)
        .unwrap_or(fallback.run_parallelism as u64)
        .clamp(1, 32) as u32;
    WorkModeLimits {
        execution_timeout_seconds: timeout,
        run_parallelism: parallelism,
        auto_continue: effective
            .get("auto_continue")
            .and_then(Value::as_bool)
            .unwrap_or(fallback.auto_continue),
        confirm_destructive: effective
            .get("require_confirmation")
            .and_then(Value::as_bool)
            .unwrap_or(fallback.confirm_destructive),
    }
}

pub async fn work_mode_limits(
    pool: &AnyPool,
    tenant_id: &str,
    project_id: &str,
) -> Result<WorkModeLimits, String> {
    let tenant_scope = Scope {
        tenant: tenant_id.to_string(),
        project: None,
    };
    let project_scope = Scope {
        tenant: tenant_id.to_string(),
        project: Some(project_id.to_string()),
    };
    let tenant = read_values(pool, &tenant_scope, "work-mode")
        .await
        .unwrap_or_else(|_| json!({}));
    let project = read_values(pool, &project_scope, "work-mode")
        .await
        .unwrap_or_else(|_| json!({}));
    Ok(merge_work_mode(
        &section_defaults("work-mode"),
        &tenant,
        &project,
    ))
}

fn validate_section(section: &str, object: &Map<String, Value>) -> Result<Value, Response> {
    let mut cleaned = Map::new();
    let mut unknown = Map::new();
    let mut invalid = Map::new();
    for (key, value) in object {
        let problem = match (section, key.as_str()) {
            ("general", "default_landing_page") => {
                choice(value, &["dashboard", "agents", "workflows", "fleet"])
            }
            ("general", "items_per_page") => integer(value, 5, 200),
            ("general", "compact_mode") => boolean(value),
            ("notifications", "email_digest") => choice(value, &["off", "daily", "weekly"]),
            ("notifications", "mention_alerts")
            | ("notifications", "system_alerts")
            | ("notifications", "quiet_hours_enabled") => boolean(value),
            ("work-mode", "default_execution_mode") => choice(value, &["review", "auto"]),
            ("work-mode", "require_confirmation") | ("work-mode", "auto_continue") => {
                boolean(value)
            }
            ("work-mode", "execution_timeout_seconds") => integer(value, 30, 3600),
            ("work-mode", "max_concurrency") => integer(value, 1, 32),
            ("work-mode", "workspace_default_branch") => branch_name(value),
            ("data-controls", "retention_days") => integer(value, 1, 3650),
            ("data-controls", "allow_cloud_sync") | ("data-controls", "export_enabled") => {
                boolean(value)
            }
            ("plugin-egress", "allowed_hosts") => host_allowlist(value),
            ("privacy", "profile_visible")
            | ("privacy", "analytics_opt_out")
            | ("privacy", "telemetry_enabled") => boolean(value),
            _ => {
                unknown.insert(key.clone(), json!(["unknown key"]));
                continue;
            }
        };
        match problem {
            Some(problem) => {
                invalid.insert(key.clone(), json!([problem]));
            }
            None => {
                cleaned.insert(key.clone(), value.clone());
            }
        }
    }
    if !unknown.is_empty() {
        return Err(invalid_response(
            "SETTINGS_UNKNOWN_KEY",
            "One or more keys are not recognized.",
            Value::Object(unknown),
        ));
    }
    if section == "work-mode"
        && cleaned
            .get("default_execution_mode")
            .and_then(Value::as_str)
            == Some("auto")
        && cleaned.get("require_confirmation").and_then(Value::as_bool) == Some(false)
    {
        invalid.insert(
            "require_confirmation".to_string(),
            json!(["automatic execution without confirmation is not allowed"]),
        );
    }
    if !invalid.is_empty() {
        return Err(invalid_response(
            "SETTINGS_INVALID_VALUE",
            "One or more values are invalid.",
            Value::Object(invalid),
        ));
    }
    Ok(Value::Object(cleaned))
}

fn host_allowlist(value: &Value) -> Option<String> {
    let Some(entries) = value.as_array() else {
        return Some("must be an array of host names".to_string());
    };
    if entries.len() > 50 {
        return Some("must contain at most 50 host names".to_string());
    }
    for entry in entries {
        let Some(host) = entry.as_str() else {
            return Some("host names must be strings".to_string());
        };
        if !valid_egress_host(host) {
            return Some(
                "host names must be lowercase ASCII, optionally prefixed with '*.'".to_string(),
            );
        }
    }
    None
}

fn valid_egress_host(host: &str) -> bool {
    let host = host.strip_prefix("*.").unwrap_or(host);
    if host.is_empty() || host.len() > 253 || host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    let labels: Vec<&str> = host.split('.').collect();
    labels.iter().all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label.chars().all(|character| {
                character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-'
            })
            && !label.starts_with('-')
            && !label.ends_with('-')
    })
}

/// Tenant plugin egress policy. An empty list means only the origin pinned at
/// installation is allowed; a non-empty list must also contain the origin host.
pub async fn plugin_egress_allowlist(
    pool: &AnyPool,
    tenant_id: &str,
) -> Result<Vec<String>, String> {
    let scope = Scope {
        tenant: tenant_id.to_string(),
        project: None,
    };
    let values = read_values(pool, &scope, "plugin-egress")
        .await
        .map_err(|_| "plugin egress policy is unavailable".to_string())?;
    Ok(values
        .get("allowed_hosts")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(Value::as_str)
                .filter(|host| valid_egress_host(host))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default())
}

fn branch_name(value: &Value) -> Option<String> {
    let Some(text) = value.as_str() else {
        return Some("must be a non-empty string".to_string());
    };
    let valid = !text.is_empty()
        && text.len() <= 120
        && text.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-' | '/')
        });
    if valid {
        None
    } else {
        Some("must contain letters, digits, dot, dash, slash or underscore only".to_string())
    }
}

fn choice(value: &Value, choices: &[&str]) -> Option<String> {
    match value.as_str() {
        Some(text) if choices.contains(&text) => None,
        Some(_) => Some(format!("must be one of: {}", choices.join(", "))),
        None => Some("must be a non-empty string".to_string()),
    }
}

fn integer(value: &Value, min: i64, max: i64) -> Option<String> {
    match value.as_i64() {
        Some(number) if number >= min && number <= max => None,
        Some(_) => Some(format!("must be between {min} and {max}")),
        None => Some("must be an integer".to_string()),
    }
}

fn boolean(value: &Value) -> Option<String> {
    if value.is_boolean() {
        None
    } else {
        Some("must be a boolean".to_string())
    }
}

#[allow(clippy::too_many_arguments)]
async fn audit(
    state: &AppState,
    pool: &AnyPool,
    scope: &Scope,
    actor: i64,
    event_type: &'static str,
    resource_type: &'static str,
    section: &str,
    cleaned: &Value,
) {
    if let Some(database_url) = state.config.database_url.as_deref() {
        let changed: Vec<String> = cleaned
            .as_object()
            .map(|values| values.keys().cloned().collect())
            .unwrap_or_default();
        let event = crate::audit::AuditEvent {
            tenant_id: Some(&scope.tenant),
            project_id: scope.project.as_deref(),
            event_type,
            resource_type,
            resource_id: section,
            outcome: "success",
            actor_id: Some(actor),
            request_id: "",
            remote_addr: None,
            user_agent: "",
            metadata: json!({"section": section, "changed_keys": changed}),
        };
        let _ = crate::audit::record_event(pool, database_url, event).await;
    }
}

async fn require_tenant_member(
    pool: &AnyPool,
    tenant_id: &str,
    user_id: i64,
) -> Result<(), Response> {
    role(pool, tenant_id, user_id).await.map(|_| ())
}

async fn require_tenant_admin(
    pool: &AnyPool,
    tenant_id: &str,
    user_id: i64,
) -> Result<(), Response> {
    match role(pool, tenant_id, user_id).await? {
        role if role == "owner" || role == "admin" => Ok(()),
        _ => Err(forbidden("Tenant administrator permission required.")),
    }
}

async fn role(pool: &AnyPool, tenant_id: &str, user_id: i64) -> Result<String, Response> {
    sqlx::query_scalar::<_, String>(
        "SELECT role FROM core_tenantmembership WHERE CAST(tenant_id AS TEXT) = ? AND user_id = ? LIMIT 1",
    )
    .bind(canonical(tenant_id))
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| database_error(error.to_string()))?
    .ok_or_else(not_found)
}

async fn project_in_tenant(pool: &AnyPool, scope: &Scope, user_id: i64) -> Result<(), Response> {
    let project_id = scope.project.as_deref().unwrap_or_default();
    let belongs = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM core_project \
         WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?",
    )
    .bind(project_id)
    .bind(&scope.tenant)
    .fetch_one(pool)
    .await
    .map_err(|error| database_error(error.to_string()))?;
    if belongs == 0 {
        return Err(not_found());
    }
    if !crate::billing_api::tenant_member(pool, &scope.tenant, user_id)
        .await
        .unwrap_or(false)
    {
        return Err(not_found());
    }
    Ok(())
}

async fn require_project_member(
    pool: &AnyPool,
    scope: &Scope,
    user_id: i64,
) -> Result<(), Response> {
    project_in_tenant(pool, scope, user_id).await?;
    let tenant_role = role(pool, &scope.tenant, user_id).await?;
    if tenant_role == "owner" || tenant_role == "admin" {
        return Ok(());
    }
    let exists = sqlx::query_scalar::<_, String>(
        "SELECT role FROM core_projectmembership WHERE CAST(project_id AS TEXT) = ? AND user_id = ? LIMIT 1",
    )
    .bind(scope.project.as_deref().unwrap_or_default())
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| database_error(error.to_string()))?;
    if exists.is_some() {
        Ok(())
    } else {
        Err(not_found())
    }
}

async fn require_project_admin(
    pool: &AnyPool,
    scope: &Scope,
    user_id: i64,
) -> Result<(), Response> {
    project_in_tenant(pool, scope, user_id).await?;
    if let Ok(tenant_role) = role(pool, &scope.tenant, user_id).await {
        if tenant_role == "owner" || tenant_role == "admin" {
            return Ok(());
        }
    }
    let project_role = sqlx::query_scalar::<_, String>(
        "SELECT role FROM core_projectmembership WHERE CAST(project_id AS TEXT) = ? AND user_id = ? LIMIT 1",
    )
    .bind(scope.project.as_deref().unwrap_or_default())
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| database_error(error.to_string()))?;
    match project_role.as_deref() {
        Some("admin") => Ok(()),
        Some(_) => Err(forbidden("Project administrator permission required.")),
        None => Err(not_found()),
    }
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
            tracing::error!(%message, "rust settings could not resolve the session");
            Err(unavailable())
        }
    }
}

fn canonical(value: &str) -> String {
    value.replace('-', "")
}

fn not_found() -> Response {
    error("NOT_FOUND", "Resource not found.", StatusCode::NOT_FOUND)
}

fn forbidden(message: &str) -> Response {
    error("FORBIDDEN", message, StatusCode::FORBIDDEN)
}

fn unavailable() -> Response {
    error(
        "SERVICE_UNAVAILABLE",
        "The settings store is unavailable.",
        StatusCode::SERVICE_UNAVAILABLE,
    )
}

fn database_error(message: String) -> Response {
    tracing::error!(%message, "rust settings database error");
    error(
        "DATABASE_ERROR",
        "The settings store rejected the request.",
        StatusCode::INTERNAL_SERVER_ERROR,
    )
}

fn invalid(message: &str, details: Value) -> Response {
    invalid_response("SETTINGS_INVALID_VALUE", message, details)
}

fn invalid_response(code: &str, message: &str, details: Value) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error": {"code": code, "message": message, "details": details}})),
    )
        .into_response()
}

fn error(code: &str, message: &str, status: StatusCode) -> Response {
    let body = Json(json!({"error": {"code": code, "message": message, "details": {}}}));
    (status, body).into_response()
}

#[cfg(test)]
mod work_mode_tests {
    use super::merge_work_mode;
    use serde_json::json;

    #[test]
    fn project_values_override_tenant_and_defaults() {
        let defaults = json!({"require_confirmation": true, "auto_continue": false, "execution_timeout_seconds": 300, "max_concurrency": 4});
        let tenant = json!({"execution_timeout_seconds": 120});
        let project = json!({"max_concurrency": 8, "auto_continue": true});
        let limits = merge_work_mode(&defaults, &tenant, &project);
        assert_eq!(limits.execution_timeout_seconds, 120);
        assert_eq!(limits.run_parallelism, 8);
        assert!(limits.auto_continue);
        assert!(limits.confirm_destructive);
    }

    #[test]
    fn out_of_range_and_wrong_types_fall_back() {
        let defaults = json!({});
        let tenant =
            json!({"execution_timeout_seconds": 5, "max_concurrency": 40, "auto_continue": "yes"});
        let limits = merge_work_mode(&defaults, &tenant, &json!({}));
        assert_eq!(limits.execution_timeout_seconds, 30);
        assert_eq!(limits.run_parallelism, 32);
        assert!(!limits.auto_continue);
        assert!(limits.confirm_destructive);
        let clamped = merge_work_mode(
            &defaults,
            &json!({"execution_timeout_seconds": 99999, "max_concurrency": 0}),
            &json!({}),
        );
        assert_eq!(clamped.execution_timeout_seconds, 3600);
        assert_eq!(clamped.run_parallelism, 1);
    }
}

#[cfg(test)]
mod egress_policy_tests {
    use super::*;

    #[test]
    fn rejects_invalid_egress_hosts() {
        assert!(valid_egress_host("api.example.com"));
        assert!(valid_egress_host("*.tools.example.com"));
        assert!(!valid_egress_host("https://api.example.com"));
        assert!(!valid_egress_host("api.example.com:8443"));
        assert!(!valid_egress_host("API.EXAMPLE.COM"));
        assert!(!valid_egress_host("*.*.example.com"));
        assert!(!valid_egress_host("api..example.com"));
    }

    #[test]
    fn rejects_oversized_or_non_string_allowlists() {
        let too_many = json!((0..51)
            .map(|index| format!("h{index}.example.com"))
            .collect::<Vec<_>>());
        assert!(host_allowlist(&too_many).is_some());
        assert!(host_allowlist(&json!(["ok.example.com", 7])).is_some());
        assert!(host_allowlist(&json!("ok.example.com")).is_some());
        assert!(host_allowlist(&json!(["ok.example.com"])).is_none());
    }
}
