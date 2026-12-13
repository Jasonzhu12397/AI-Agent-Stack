#![allow(clippy::result_large_err)]

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::Utc;
use serde_json::{json, Value};
use sqlx::AnyPool;

use crate::audit::{record_event_in_transaction, AuditEvent};
use crate::context::{authenticate, AuthError, SessionUser};
use crate::proxy::AppState;

const MAX_RULES: usize = 200;
const EFFECTS: [&str; 2] = ["allow", "deny"];
const CAPABILITY_NAME_MAX: usize = 64;

type PolicyRuleInput = (Option<String>, Option<String>, Option<String>, String);
type PolicyRuleRow = (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyDecision {
    pub allowed: bool,
    pub reason: String,
    pub rule_id: Option<String>,
}

#[derive(Debug, Clone)]
struct PolicyRule {
    id: String,
    project_id: Option<String>,
    plugin_id: Option<String>,
    capability: Option<String>,
    effect: String,
}

fn response_error(code: &str, message: &str, status: StatusCode) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message, "details": {}}})),
    )
        .into_response()
}

fn service_unavailable() -> Response {
    response_error(
        "IDENTITY_STORE_UNAVAILABLE",
        "The identity store is unavailable.",
        StatusCode::SERVICE_UNAVAILABLE,
    )
}

fn not_found() -> Response {
    response_error(
        "TENANT_NOT_FOUND",
        "Tenant not found.",
        StatusCode::NOT_FOUND,
    )
}

async fn current_admin(
    state: &AppState,
    headers: &HeaderMap,
    tenant_id: &str,
) -> Result<SessionUser, Response> {
    let Some(pool) = state.identity_pool.as_ref() else {
        return Err(service_unavailable());
    };
    let user = match authenticate(pool, headers).await {
        Ok(user) => user,
        Err(AuthError::Unauthenticated(_)) => {
            return Err(response_error(
                "AUTHENTICATION_REQUIRED",
                "Authentication required.",
                StatusCode::UNAUTHORIZED,
            ))
        }
        Err(AuthError::Unavailable(message)) => {
            tracing::error!(%message, "capability policy could not resolve the session");
            return Err(service_unavailable());
        }
    };
    let role: Option<(String,)> = sqlx::query_as(
        "SELECT role FROM core_tenantmembership \
         WHERE CAST(tenant_id AS TEXT) = ? AND user_id = ?",
    )
    .bind(tenant_id)
    .bind(user.id)
    .fetch_optional(pool)
    .await
    .map_err(database_failure)?;
    match role {
        Some((role,)) if role == "owner" || role == "admin" => Ok(user),
        Some(_) => Err(response_error(
            "TENANT_ADMIN_REQUIRED",
            "Tenant administrator permission required.",
            StatusCode::FORBIDDEN,
        )),
        None => Err(not_found()),
    }
}

fn database_failure(error: sqlx::Error) -> Response {
    tracing::error!(%error, "capability policy storage failed");
    response_error(
        "CAPABILITY_POLICY_UNAVAILABLE",
        "The capability policy store is unavailable.",
        StatusCode::SERVICE_UNAVAILABLE,
    )
}

fn valid_scope_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "_.:-".contains(character))
}

fn valid_capability(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= CAPABILITY_NAME_MAX
        && value.chars().all(|character| character.is_ascii_graphic())
}

fn optional_string(value: Option<&Value>) -> Result<Option<String>, Response> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => {
            let text = text.trim();
            if text.is_empty() {
                Ok(None)
            } else if valid_scope_id(text) {
                Ok(Some(text.to_string()))
            } else {
                Err(response_error(
                    "CAPABILITY_POLICY_INVALID",
                    "Policy scope identifiers must use letters, digits, dot, colon, underscore or dash.",
                    StatusCode::BAD_REQUEST,
                ))
            }
        }
        Some(_) => Err(response_error(
            "CAPABILITY_POLICY_INVALID",
            "Policy scope identifiers must be strings or null.",
            StatusCode::BAD_REQUEST,
        )),
    }
}

fn parse_rule(value: &Value) -> Result<PolicyRuleInput, Response> {
    let object = value.as_object().ok_or_else(|| {
        response_error(
            "CAPABILITY_POLICY_INVALID",
            "Each policy rule must be an object.",
            StatusCode::BAD_REQUEST,
        )
    })?;
    let project_id = optional_string(object.get("project_id"))?;
    let plugin_id = optional_string(object.get("plugin_id"))?;
    let capability = match object.get("capability") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => {
            let text = text.trim();
            if text.is_empty() {
                None
            } else if valid_capability(text) {
                Some(text.to_string())
            } else {
                return Err(response_error(
                    "CAPABILITY_POLICY_INVALID",
                    "A capability name must be non-empty printable ASCII with at most 64 characters.",
                    StatusCode::BAD_REQUEST,
                ));
            }
        }
        Some(_) => {
            return Err(response_error(
                "CAPABILITY_POLICY_INVALID",
                "Capability names must be strings or null.",
                StatusCode::BAD_REQUEST,
            ))
        }
    };
    let effect = object
        .get("effect")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    if !EFFECTS.contains(&effect.as_str()) {
        return Err(response_error(
            "CAPABILITY_POLICY_INVALID",
            "Each policy rule needs an effect of allow or deny.",
            StatusCode::BAD_REQUEST,
        ));
    }
    Ok((project_id, plugin_id, capability, effect))
}

async fn validate_scope_targets(
    pool: &AnyPool,
    tenant_id: &str,
    rules: &[PolicyRuleInput],
) -> Result<(), Response> {
    for (project_id, plugin_id, _, _) in rules {
        if let Some(project_id) = project_id {
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM core_project \
                 WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?",
            )
            .bind(project_id)
            .bind(tenant_id)
            .fetch_one(pool)
            .await
            .map_err(database_failure)?;
            if count == 0 {
                return Err(response_error(
                    "CAPABILITY_POLICY_PROJECT_NOT_FOUND",
                    "A policy rule references a project outside this tenant.",
                    StatusCode::BAD_REQUEST,
                ));
            }
        }
        if let Some(plugin_id) = plugin_id {
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM core_agentplugindefinition WHERE CAST(id AS TEXT) = ?",
            )
            .bind(plugin_id)
            .fetch_one(pool)
            .await
            .map_err(database_failure)?;
            if count == 0 {
                return Err(response_error(
                    "CAPABILITY_POLICY_PLUGIN_NOT_FOUND",
                    "A policy rule references an unknown plugin definition.",
                    StatusCode::BAD_REQUEST,
                ));
            }
        }
    }
    Ok(())
}

fn duplicate_key(
    project_id: Option<&str>,
    plugin_id: Option<&str>,
    capability: Option<&str>,
    effect: &str,
) -> String {
    format!(
        "{}|{}|{}|{}",
        project_id.unwrap_or("*"),
        plugin_id.unwrap_or("*"),
        capability.unwrap_or("*"),
        effect
    )
}

async fn load_rules(pool: &AnyPool, tenant_id: &str) -> Result<Vec<PolicyRule>, Response> {
    let rows: Vec<PolicyRuleRow> = sqlx::query_as(
        "SELECT id, project_id, plugin_id, capability, effect \
         FROM platform_capability_policy_rule WHERE CAST(tenant_id AS TEXT) = ? ORDER BY id",
    )
    .bind(tenant_id)
    .fetch_all(pool)
    .await
    .map_err(database_failure)?;
    Ok(rows
        .into_iter()
        .map(
            |(id, project_id, plugin_id, capability, effect)| PolicyRule {
                id,
                project_id,
                plugin_id,
                capability,
                effect,
            },
        )
        .collect())
}

async fn default_effect(pool: &AnyPool, tenant_id: &str) -> Result<String, Response> {
    let row: Option<(String,)> = sqlx::query_as(
        "SELECT default_effect FROM platform_capability_policy WHERE CAST(tenant_id AS TEXT) = ?",
    )
    .bind(tenant_id)
    .fetch_optional(pool)
    .await
    .map_err(database_failure)?;
    Ok(row
        .map(|(effect,)| effect)
        .unwrap_or_else(|| "allow".to_string()))
}

fn rule_matches(rule: &PolicyRule, project_id: &str, plugin_id: &str, capability: &str) -> bool {
    rule.project_id
        .as_deref()
        .map(|value| value == project_id)
        .unwrap_or(true)
        && rule
            .plugin_id
            .as_deref()
            .map(|value| value == plugin_id)
            .unwrap_or(true)
        && rule
            .capability
            .as_deref()
            .map(|value| value == capability)
            .unwrap_or(true)
}

/// Evaluate policy before installation grants and approvals. Deny rules always
/// win. With a deny default, a matching allow rule is required; with an allow
/// default, only a matching deny rule blocks the call.
pub async fn evaluate(
    pool: &AnyPool,
    tenant_id: &str,
    project_id: &str,
    plugin_id: &str,
    capability: &str,
) -> Result<PolicyDecision, String> {
    let default: Option<(String,)> = sqlx::query_as(
        "SELECT default_effect FROM platform_capability_policy WHERE CAST(tenant_id AS TEXT) = ?",
    )
    .bind(tenant_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| error.to_string())?;
    let default = default
        .map(|(effect,)| effect)
        .unwrap_or_else(|| "allow".to_string());
    let rows: Vec<PolicyRuleRow> = sqlx::query_as(
        "SELECT id, project_id, plugin_id, capability, effect \
         FROM platform_capability_policy_rule WHERE CAST(tenant_id AS TEXT) = ?",
    )
    .bind(tenant_id)
    .fetch_all(pool)
    .await
    .map_err(|error| error.to_string())?;
    let mut allow_rule: Option<String> = None;
    let mut deny_rule: Option<String> = None;
    for (id, project, plugin, capability_name, effect) in rows {
        let rule = PolicyRule {
            id,
            project_id: project,
            plugin_id: plugin,
            capability: capability_name,
            effect,
        };
        if !rule_matches(&rule, project_id, plugin_id, capability) {
            continue;
        }
        if rule.effect == "deny" {
            deny_rule = Some(rule.id);
            break;
        }
        if allow_rule.is_none() {
            allow_rule = Some(rule.id);
        }
    }
    if let Some(rule_id) = deny_rule {
        return Ok(PolicyDecision {
            allowed: false,
            reason: "explicit_deny".to_string(),
            rule_id: Some(rule_id),
        });
    }
    if default == "deny" && allow_rule.is_none() {
        return Ok(PolicyDecision {
            allowed: false,
            reason: "default_deny".to_string(),
            rule_id: None,
        });
    }
    Ok(PolicyDecision {
        allowed: true,
        reason: if allow_rule.is_some() {
            "explicit_allow"
        } else {
            "default_allow"
        }
        .to_string(),
        rule_id: allow_rule,
    })
}

pub async fn get_capability_policy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
) -> Response {
    if let Err(response) = current_admin(&state, &headers, &tenant_id).await {
        return response;
    }
    let Some(pool) = state.identity_pool.as_ref() else {
        return service_unavailable();
    };
    let default_effect = match default_effect(pool, &tenant_id).await {
        Ok(effect) => effect,
        Err(response) => return response,
    };
    let rules = match load_rules(pool, &tenant_id).await {
        Ok(rules) => rules,
        Err(response) => return response,
    };
    Json(json!({
        "default_effect": default_effect,
        "rules": rules
            .into_iter()
            .map(|rule| json!({
                "id": rule.id,
                "project_id": rule.project_id,
                "plugin_id": rule.plugin_id,
                "capability": rule.capability,
                "effect": rule.effect,
            }))
            .collect::<Vec<_>>(),
    }))
    .into_response()
}

pub async fn put_capability_policy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    body: Bytes,
) -> Response {
    let user = match current_admin(&state, &headers, &tenant_id).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return service_unavailable();
    };
    let actor_is_service: i64 = match sqlx::query_scalar(
        "SELECT COUNT(*) FROM platform_service_identity WHERE user_id = ?",
    )
    .bind(user.id)
    .fetch_one(pool)
    .await
    {
        Ok(count) => count,
        Err(error) => return database_failure(error),
    };
    if actor_is_service > 0 {
        return response_error(
            "CAPABILITY_POLICY_MANAGEMENT_FORBIDDEN",
            "Service identities cannot change the capability policy that constrains them.",
            StatusCode::FORBIDDEN,
        );
    }
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(payload) => payload,
        Err(_) => {
            return response_error(
                "CAPABILITY_POLICY_INVALID",
                "Request body must be valid JSON.",
                StatusCode::BAD_REQUEST,
            )
        }
    };
    let default = payload
        .get("default_effect")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    if !EFFECTS.contains(&default.as_str()) {
        return response_error(
            "CAPABILITY_POLICY_INVALID",
            "default_effect must be allow or deny.",
            StatusCode::BAD_REQUEST,
        );
    }
    let entries = match payload.get("rules").and_then(Value::as_array) {
        Some(entries) => entries,
        None => {
            return response_error(
                "CAPABILITY_POLICY_INVALID",
                "rules must be an array.",
                StatusCode::BAD_REQUEST,
            )
        }
    };
    if entries.len() > MAX_RULES {
        return response_error(
            "CAPABILITY_POLICY_INVALID",
            "A tenant can define at most 200 capability policy rules.",
            StatusCode::BAD_REQUEST,
        );
    }
    let mut rules = Vec::with_capacity(entries.len());
    let mut seen = std::collections::HashSet::new();
    for entry in entries {
        let rule = match parse_rule(entry) {
            Ok(rule) => rule,
            Err(response) => return response,
        };
        let key = duplicate_key(
            rule.0.as_deref(),
            rule.1.as_deref(),
            rule.2.as_deref(),
            &rule.3,
        );
        if !seen.insert(key) {
            return response_error(
                "CAPABILITY_POLICY_INVALID",
                "Duplicate policy rules are not allowed.",
                StatusCode::BAD_REQUEST,
            );
        }
        rules.push(rule);
    }
    if let Err(response) = validate_scope_targets(pool, &tenant_id, &rules).await {
        return response;
    }
    let now = Utc::now().timestamp();
    let postgres = state
        .config
        .database_url
        .as_deref()
        .is_some_and(|url| url.starts_with("postgres"));
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(error) => return database_failure(error),
    };
    if let Err(error) = sqlx::query(
        "INSERT INTO platform_capability_policy (tenant_id, default_effect, updated_by, updated_at) \
         VALUES (?, ?, ?, ?) \
         ON CONFLICT(tenant_id) DO UPDATE SET default_effect = excluded.default_effect, \
         updated_by = excluded.updated_by, updated_at = excluded.updated_at",
    )
    .bind(&tenant_id)
    .bind(&default)
    .bind(user.id)
    .bind(now)
    .execute(&mut *transaction)
    .await
    {
        return database_failure(error);
    }
    if let Err(error) =
        sqlx::query("DELETE FROM platform_capability_policy_rule WHERE CAST(tenant_id AS TEXT) = ?")
            .bind(&tenant_id)
            .execute(&mut *transaction)
            .await
    {
        return database_failure(error);
    }
    for (project_id, plugin_id, capability, effect) in &rules {
        if let Err(error) = sqlx::query(
            "INSERT INTO platform_capability_policy_rule \
             (id, tenant_id, project_id, plugin_id, capability, effect, created_by, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(&tenant_id)
        .bind(project_id)
        .bind(plugin_id)
        .bind(capability)
        .bind(effect)
        .bind(user.id)
        .bind(now)
        .execute(&mut *transaction)
        .await
        {
            return database_failure(error);
        }
    }
    let request_id = headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let event = AuditEvent {
        tenant_id: Some(&tenant_id),
        project_id: None,
        event_type: "tenant.capability_policy.updated",
        resource_type: "capability_policy",
        resource_id: &tenant_id,
        outcome: "success",
        actor_id: Some(user.id),
        request_id,
        remote_addr: None,
        user_agent: headers
            .get("user-agent")
            .and_then(|value| value.to_str().ok())
            .unwrap_or(""),
        metadata: json!({"default_effect": default, "rules": rules.len()}),
    };
    if let Err(error) = record_event_in_transaction(&mut transaction, postgres, &event).await {
        tracing::error!(%error, "capability policy audit failed");
        return database_failure(sqlx::Error::Protocol(error));
    }
    if let Err(error) = transaction.commit().await {
        return database_failure(error);
    }
    Json(json!({
        "default_effect": default,
        "rules": rules
            .into_iter()
            .map(|(project_id, plugin_id, capability, effect)| json!({
                "project_id": project_id,
                "plugin_id": plugin_id,
                "capability": capability,
                "effect": effect,
            }))
            .collect::<Vec<_>>(),
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn pool() -> (AnyPool, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "capability-policy-{}.sqlite3",
            uuid::Uuid::new_v4()
        ));
        std::fs::File::create(&path).unwrap();
        sqlx::any::install_default_drivers();
        let pool = sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("../migrations/0040_capability_policies.sql"))
            .execute(&pool)
            .await
            .unwrap();
        (pool, path)
    }

    async fn set_default(pool: &AnyPool, tenant: &str, effect: &str) {
        sqlx::query(
            "INSERT INTO platform_capability_policy (tenant_id, default_effect, updated_by, updated_at) \
             VALUES (?, ?, 1, 1)",
        )
        .bind(tenant)
        .bind(effect)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn add_rule(
        pool: &AnyPool,
        tenant: &str,
        project: Option<&str>,
        plugin: Option<&str>,
        capability: Option<&str>,
        effect: &str,
    ) {
        sqlx::query(
            "INSERT INTO platform_capability_policy_rule \
             (id, tenant_id, project_id, plugin_id, capability, effect, created_by, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, 1, 1)",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(tenant)
        .bind(project)
        .bind(plugin)
        .bind(capability)
        .bind(effect)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn absent_policy_allows_calls() {
        let (pool, path) = pool().await;
        let decision = evaluate(&pool, "t", "p", "plugin", "github.create_issue")
            .await
            .unwrap();
        assert!(decision.allowed);
        assert_eq!(decision.reason, "default_allow");
        drop(pool);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn deny_default_requires_matching_allow_rule() {
        let (pool, path) = pool().await;
        set_default(&pool, "t", "deny").await;
        let denied = evaluate(&pool, "t", "p", "plugin", "github.create_issue")
            .await
            .unwrap();
        assert!(!denied.allowed);
        assert_eq!(denied.reason, "default_deny");
        add_rule(
            &pool,
            "t",
            Some("p"),
            Some("plugin"),
            Some("github.create_issue"),
            "allow",
        )
        .await;
        let allowed = evaluate(&pool, "t", "p", "plugin", "github.create_issue")
            .await
            .unwrap();
        assert!(allowed.allowed);
        assert_eq!(allowed.reason, "explicit_allow");
        drop(pool);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn deny_rule_wins_even_when_default_allows() {
        let (pool, path) = pool().await;
        add_rule(&pool, "t", None, None, Some("github.delete_repo"), "deny").await;
        add_rule(
            &pool,
            "t",
            Some("p"),
            None,
            Some("github.delete_repo"),
            "allow",
        )
        .await;
        let decision = evaluate(&pool, "t", "p", "plugin", "github.delete_repo")
            .await
            .unwrap();
        assert!(!decision.allowed);
        assert_eq!(decision.reason, "explicit_deny");
        assert!(decision.rule_id.is_some());
        let other = evaluate(&pool, "t", "p", "plugin", "github.create_issue")
            .await
            .unwrap();
        assert!(other.allowed);
        drop(pool);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn rules_do_not_cross_projects_or_capabilities() {
        let (pool, path) = pool().await;
        add_rule(
            &pool,
            "t",
            Some("p1"),
            Some("plugin"),
            Some("github.delete_repo"),
            "deny",
        )
        .await;
        let other_project = evaluate(&pool, "t", "p2", "plugin", "github.delete_repo")
            .await
            .unwrap();
        assert!(other_project.allowed);
        let other_capability = evaluate(&pool, "t", "p1", "plugin", "github.create_issue")
            .await
            .unwrap();
        assert!(other_capability.allowed);
        let blocked = evaluate(&pool, "t", "p1", "plugin", "github.delete_repo")
            .await
            .unwrap();
        assert!(!blocked.allowed);
        drop(pool);
        let _ = std::fs::remove_file(path);
    }
}
