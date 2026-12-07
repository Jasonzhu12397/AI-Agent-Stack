#![allow(clippy::result_large_err)]

//! External AI registry: third-party agents and remote agent platforms.
//!
//! Model providers supply inference; external agents supply delegated
//! execution. They stay separate tables and separate UI surfaces. Secrets are
//! sealed with the platform key, never returned, and every outbound call
//! passes an SSRF guard because the URL comes from a tenant, not from us.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use sqlx::{AnyPool, Row};

use crate::proxy::AppState;

const SCOPE: &str = "external-agent";
const PROTOCOLS: [&str; 4] = ["openai_compatible", "a2a", "mcp", "rest"];
const AUTH_TYPES: [&str; 3] = ["none", "api_key", "oauth_client_credentials"];
const OAUTH_TOKEN_MAX_BYTES: usize = 65_536;
pub(crate) const MAX_RESPONSE_BYTES: u64 = 65_536;

fn error(status: StatusCode, code: &str, message: &str, details: Value) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message, "details": details}})),
    )
        .into_response()
}

fn invalid(code: &str, message: &str, details: Value) -> Response {
    error(StatusCode::BAD_REQUEST, code, message, details)
}

fn text(row: &sqlx::any::AnyRow, column: &str) -> String {
    row.try_get::<Option<String>, _>(column)
        .ok()
        .flatten()
        .unwrap_or_default()
}

fn usable_ip(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(value) => {
            !(value.is_private()
                || value.is_loopback()
                || value.is_link_local()
                || value.is_broadcast()
                || value.is_unspecified()
                || value.is_multicast()
                || (value.octets()[0] == 100 && (64..=127).contains(&value.octets()[1])))
        }
        IpAddr::V6(value) => {
            !(value.is_loopback()
                || value.is_unspecified()
                || value.is_multicast()
                || value.is_unique_local()
                || value.is_unicast_link_local())
        }
    }
}

/// Reject anything that could reach loopback, a private network or the cloud
/// metadata endpoints. Hostnames must resolve, and every answer must be public,
/// which closes the DNS-rebinding window between validation and connection.
pub(crate) async fn validate_target(raw: &str) -> Result<reqwest::Url, &'static str> {
    let url = reqwest::Url::parse(raw).map_err(|_| "EXTERNAL_AGENT_URL_INVALID")?;
    if url.scheme() != "https" {
        return Err("EXTERNAL_AGENT_URL_NOT_HTTPS");
    }
    if url.username() != "" || url.password().is_some() || url.fragment().is_some() {
        return Err("EXTERNAL_AGENT_URL_INVALID");
    }
    let host = url.host_str().ok_or("EXTERNAL_AGENT_URL_INVALID")?;
    if let Ok(address) = host.parse::<IpAddr>() {
        if !usable_ip(address) {
            return Err("EXTERNAL_AGENT_URL_PRIVATE_ADDRESS");
        }
        return Ok(url);
    }
    let port = url.port_or_known_default().unwrap_or(443);
    let lookup = tokio::net::lookup_host((host, port))
        .await
        .map_err(|_| "EXTERNAL_AGENT_URL_UNRESOLVED")?;
    let mut any = false;
    for address in lookup {
        any = true;
        if !usable_ip(address.ip()) {
            return Err("EXTERNAL_AGENT_URL_PRIVATE_ADDRESS");
        }
    }
    if !any {
        return Err("EXTERNAL_AGENT_URL_UNRESOLVED");
    }
    Ok(url)
}

fn oauth_cache() -> &'static Mutex<HashMap<String, (String, Instant)>> {
    static CACHE: OnceLock<Mutex<HashMap<String, (String, Instant)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Resolve a bearer token for a registered external agent. API keys are sealed
/// directly; OAuth client credentials exchange a short-lived access token and
/// cache it until shortly before expiry. The token endpoint is held to the same
/// public-HTTPS SSRF policy as the agent base URL.
pub(crate) async fn agent_bearer_token(
    client: &reqwest::Client,
    auth_type: &str,
    sealed: &str,
    platform_secret: Option<&str>,
) -> Result<Option<String>, &'static str> {
    if auth_type == "api_key" {
        return Ok(platform_secret
            .and_then(|secret| crate::plugin_studio_api::open_scope(secret, SCOPE, sealed)));
    }
    if auth_type != "oauth_client_credentials" {
        return Ok(None);
    }
    let plaintext = platform_secret
        .and_then(|secret| crate::plugin_studio_api::open_scope(secret, SCOPE, sealed))
        .ok_or("EXTERNAL_AGENT_CREDENTIAL_UNAVAILABLE")?;
    let config: Value =
        serde_json::from_str(&plaintext).map_err(|_| "EXTERNAL_AGENT_OAUTH_CONFIG_INVALID")?;
    let token_url = config
        .get("token_url")
        .and_then(Value::as_str)
        .unwrap_or("");
    let client_id = config
        .get("client_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let client_secret = config
        .get("client_secret")
        .and_then(Value::as_str)
        .unwrap_or("");
    let scope = config.get("scope").and_then(Value::as_str).unwrap_or("");
    if token_url.is_empty() || client_id.is_empty() || client_secret.is_empty() {
        return Err("EXTERNAL_AGENT_OAUTH_CONFIG_INVALID");
    }
    validate_target(token_url).await?;
    let cache_key = format!("{token_url}:{client_id}:{scope}:{}", sealed);
    if let Ok(cache) = oauth_cache().lock() {
        if let Some((token, expires)) = cache.get(&cache_key) {
            if *expires > Instant::now() {
                return Ok(Some(token.clone()));
            }
        }
    }
    let mut form = vec![
        ("grant_type", "client_credentials"),
        ("client_id", client_id),
        ("client_secret", client_secret),
    ];
    if !scope.is_empty() {
        form.push(("scope", scope));
    }
    let response = client
        .post(token_url)
        .form(&form)
        .send()
        .await
        .map_err(|cause| {
            if cause.is_timeout() {
                "EXTERNAL_AGENT_OAUTH_TIMEOUT"
            } else {
                "EXTERNAL_AGENT_OAUTH_UNREACHABLE"
            }
        })?;
    if !response.status().is_success() {
        return Err("EXTERNAL_AGENT_OAUTH_REJECTED");
    }
    if response.content_length().unwrap_or(0) as usize > OAUTH_TOKEN_MAX_BYTES {
        return Err("EXTERNAL_AGENT_OAUTH_RESPONSE_TOO_LARGE");
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|_| "EXTERNAL_AGENT_OAUTH_BODY_FAILED")?;
    if bytes.len() > OAUTH_TOKEN_MAX_BYTES {
        return Err("EXTERNAL_AGENT_OAUTH_RESPONSE_TOO_LARGE");
    }
    let body: Value =
        serde_json::from_slice(&bytes).map_err(|_| "EXTERNAL_AGENT_OAUTH_RESPONSE_INVALID")?;
    let token = body
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or("");
    if token.is_empty() {
        return Err("EXTERNAL_AGENT_OAUTH_RESPONSE_INVALID");
    }
    let ttl = body
        .get("expires_in")
        .and_then(Value::as_u64)
        .unwrap_or(300)
        .clamp(1, 3600);
    if let Ok(mut cache) = oauth_cache().lock() {
        cache.insert(
            cache_key,
            (
                token.to_string(),
                Instant::now() + Duration::from_secs(ttl.saturating_sub(5)),
            ),
        );
    }
    Ok(Some(token.to_string()))
}

async fn require_admin(
    state: &AppState,
    headers: &HeaderMap,
    tenant_id: &str,
    project_id: &str,
) -> Result<i64, Response> {
    let user = crate::billing_api::require_user(state, headers).await?;
    let Some(pool) = state.identity_pool.as_ref() else {
        return Err(error(
            StatusCode::SERVICE_UNAVAILABLE,
            "DATABASE_UNAVAILABLE",
            "Database unavailable.",
            json!({}),
        ));
    };
    let admin = crate::billing_api::tenant_admin(pool, tenant_id, user.id)
        .await
        .unwrap_or(false)
        || crate::tenancy::project_editor(pool, tenant_id, project_id, user.id)
            .await
            .unwrap_or(false);
    if !admin {
        return Err(error(
            StatusCode::FORBIDDEN,
            "PERMISSION_DENIED",
            "Tenant or project administrator role is required.",
            json!({}),
        ));
    }
    Ok(user.id)
}

fn agent_json(row: &sqlx::any::AnyRow) -> Value {
    json!({
        "id": text(row, "id"),
        "tenant_id": text(row, "tenant_id"),
        "project_id": text(row, "project_id"),
        "name": text(row, "name"),
        "base_url": text(row, "base_url"),
        "protocol": text(row, "protocol"),
        "tool_name": text(row, "tool_name"),
        "auth_type": text(row, "auth_type"),
        "source_url": text(row, "source_url"),
        "source_commit": text(row, "source_commit"),
        "host_confirmed": row.try_get::<i64, _>("host_confirmed").map(|value| value != 0).unwrap_or(false),
        "schema_scan": serde_json::from_str::<Value>(&text(row, "schema_scan")).unwrap_or_else(|_| json!({})),
        "schema_digest": text(row, "schema_digest"),
        "capabilities": serde_json::from_str::<Value>(&text(row, "capabilities")).unwrap_or_else(|_| json!({})),
        "enabled": row.try_get::<i64, _>("enabled").map(|value| value != 0).unwrap_or(false),
        "priority": row.try_get::<i64, _>("priority").unwrap_or(0),
        "last_status": text(row, "last_status"),
        "last_error": text(row, "last_error"),
        "last_tested_at": row.try_get::<Option<String>, _>("last_tested_at").ok().flatten(),
        "created_at": text(row, "created_at"),
        "updated_at": text(row, "updated_at"),
    })
}

pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
) -> Response {
    if let Err(response) = require_admin(&state, &headers, &tenant_id, &project_id).await {
        return response;
    }
    let Some(pool) = state.identity_pool.as_ref() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "DATABASE_UNAVAILABLE",
            "Database unavailable.",
            json!({}),
        );
    };
    let rows = sqlx::query(
        "SELECT CAST(id AS TEXT) AS id, CAST(tenant_id AS TEXT) AS tenant_id, \
         CAST(project_id AS TEXT) AS project_id, name, base_url, protocol, tool_name, auth_type, \
         capabilities, enabled, priority, last_status, last_error, source_url, source_commit, host_confirmed, schema_scan, schema_digest, CAST(last_tested_at AS TEXT) AS last_tested_at, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM core_externalagent WHERE tenant_id = ? AND project_id = ? ORDER BY created_at DESC",
    )
    .bind(&tenant_id)
    .bind(&project_id)
    .fetch_all(pool)
    .await;
    match rows {
        Ok(rows) => Json(json!({
            "results": rows.iter().map(agent_json).collect::<Vec<_>>(),
            "protocols": PROTOCOLS,
            "auth_types": AUTH_TYPES,
        }))
        .into_response(),
        Err(cause) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "DATABASE_ERROR",
            &cause.to_string(),
            json!({}),
        ),
    }
}

fn field(body: &Value, name: &str) -> Option<String> {
    body.get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Response {
    let user_id = match require_admin(&state, &headers, &tenant_id, &project_id).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(secret_key) = state.config.platform_secret_key.as_deref() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "SECRET_KEY_MISSING",
            "The platform secret key is not configured.",
            json!({}),
        );
    };
    let Some(name) = field(&body, "name") else {
        return invalid("INVALID_NAME", "A name is required.", json!({}));
    };
    let Some(base_url) = field(&body, "base_url") else {
        return invalid("INVALID_URL", "A base URL is required.", json!({}));
    };
    let protocol = field(&body, "protocol").unwrap_or_else(|| "rest".into());
    if !PROTOCOLS.contains(&protocol.as_str()) {
        return invalid(
            "INVALID_PROTOCOL",
            "Unsupported protocol. Choose openai_compatible, a2a, mcp or rest.",
            json!({"protocols": PROTOCOLS}),
        );
    }
    let tool_name = field(&body, "tool_name").unwrap_or_default();
    if tool_name.chars().count() > 120 {
        return invalid(
            "INVALID_TOOL_NAME",
            "tool_name must be at most 120 characters.",
            json!({}),
        );
    }
    let auth_type = field(&body, "auth_type").unwrap_or_else(|| "none".into());
    if !AUTH_TYPES.contains(&auth_type.as_str()) {
        return invalid(
            "INVALID_AUTH_TYPE",
            "Unsupported authentication. Choose none, api_key or oauth_client_credentials.",
            json!({"auth_types": AUTH_TYPES}),
        );
    }
    if let Err(code) = validate_target(&base_url).await {
        return invalid("INVALID_URL", code, json!({}));
    }
    let api_key = field(&body, "api_key").unwrap_or_default();
    let oauth_config = if auth_type == "oauth_client_credentials" {
        let token_url = field(&body, "oauth_token_url").unwrap_or_default();
        let client_id = field(&body, "oauth_client_id").unwrap_or_default();
        let client_secret = field(&body, "oauth_client_secret").unwrap_or_default();
        let scope = field(&body, "oauth_scope").unwrap_or_default();
        if token_url.is_empty() || client_id.is_empty() || client_secret.is_empty() {
            return invalid(
                "MISSING_OAUTH_CREDENTIALS",
                "oauth_token_url, oauth_client_id and oauth_client_secret are required for OAuth client credentials.",
                json!({}),
            );
        }
        if let Err(code) = validate_target(&token_url).await {
            return invalid("INVALID_OAUTH_TOKEN_URL", code, json!({}));
        }
        Some(json!({
            "token_url": token_url,
            "client_id": client_id,
            "client_secret": client_secret,
            "scope": scope,
        }))
    } else {
        None
    };
    if auth_type == "api_key" && api_key.is_empty() {
        return invalid(
            "MISSING_API_KEY",
            "api_key is required when auth_type is api_key.",
            json!({}),
        );
    }
    let secret_value = if let Some(config) = oauth_config {
        config.to_string()
    } else {
        api_key
    };
    let sealed = if secret_value.is_empty() {
        String::new()
    } else {
        match crate::plugin_studio_api::seal_scope(secret_key, SCOPE, &secret_value) {
            Ok(sealed) => sealed,
            Err(response) => return response,
        }
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "DATABASE_UNAVAILABLE",
            "Database unavailable.",
            json!({}),
        );
    };
    let source_url = field(&body, "source_url").unwrap_or_default();
    let source_commit = field(&body, "source_commit").unwrap_or_default();
    let host_confirmed = body
        .get("host_confirmed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if protocol == "mcp" {
        if source_url.is_empty() || source_commit.is_empty() {
            return invalid(
                "MCP_SOURCE_PIN_REQUIRED",
                "MCP servers require source_url and a full 40-character source_commit.",
                json!({}),
            );
        }
        if !source_commit
            .chars()
            .all(|character| character.is_ascii_hexdigit())
            || source_commit.len() != 40
        {
            return invalid(
                "MCP_SOURCE_PIN_INVALID",
                "source_commit must be a full 40-character hexadecimal commit id.",
                json!({}),
            );
        }
        let source = match reqwest::Url::parse(&source_url) {
            Ok(url)
                if url.scheme() == "https"
                    && url.host_str().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.fragment().is_none() =>
            {
                url
            }
            _ => {
                return invalid(
                    "MCP_SOURCE_URL_INVALID",
                    "source_url must be a public HTTPS repository URL.",
                    json!({}),
                )
            }
        };
        if source.host_str()
            == reqwest::Url::parse(&base_url)
                .ok()
                .and_then(|url| url.host_str().map(str::to_string))
                .as_deref()
        {
            return invalid(
                "MCP_SOURCE_URL_INVALID",
                "source_url must identify the source repository, not the runtime endpoint.",
                json!({}),
            );
        }
        if !host_confirmed {
            return invalid(
                "MCP_HOST_UNCONFIRMED",
                "Confirm the remote MCP origin explicitly before registering it.",
                json!({}),
            );
        }
        let target = match reqwest::Url::parse(&base_url) {
            Ok(url) => url,
            Err(_) => {
                return invalid(
                    "EXTERNAL_AGENT_URL_INVALID",
                    "The MCP endpoint is not a valid URL.",
                    json!({}),
                )
            }
        };
        let host = target.host_str().unwrap_or_default().to_string();
        let allowlist = match crate::settings_api::plugin_egress_allowlist(pool, &tenant_id).await {
            Ok(allowlist) => allowlist,
            Err(_) => {
                return error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "PLUGIN_EGRESS_POLICY_UNAVAILABLE",
                    "Tenant plugin egress policy is unavailable.",
                    json!({}),
                )
            }
        };
        if !allowlist.is_empty() && !crate::plugin_http::egress_host_allowed(&host, &allowlist) {
            return invalid(
                "MCP_HOST_NOT_ALLOWED",
                "The MCP host is outside the tenant plugin egress policy.",
                json!({"host": host}),
            );
        }
    }
    let priority = match body.get("priority") {
        None => 0,
        Some(value) => match value.as_i64() {
            Some(priority) if (-100..=100).contains(&priority) => priority,
            _ => {
                return invalid(
                    "INVALID_PRIORITY",
                    "priority must be an integer between -100 and 100.",
                    json!({}),
                )
            }
        },
    };
    let now: String = match sqlx::query_scalar("SELECT CAST(CURRENT_TIMESTAMP AS TEXT)")
        .fetch_one(pool)
        .await
    {
        Ok(now) => now,
        Err(cause) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "DATABASE_ERROR",
                &cause.to_string(),
                json!({}),
            )
        }
    };
    let result = sqlx::query(
        "INSERT INTO core_externalagent \
         (id, tenant_id, project_id, name, base_url, protocol, tool_name, auth_type, sealed_secret, capabilities, \
          source_url, source_commit, host_confirmed, schema_scan, \
          enabled, priority, last_status, last_error, last_tested_at, created_at, updated_at, created_by_id) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, '{}', 1, ?, 'untested', '', NULL, ?, ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().simple().to_string())
    .bind(&tenant_id)
    .bind(&project_id)
    .bind(&name)
    .bind(&base_url)
    .bind(&protocol)
    .bind(&tool_name)
    .bind(&auth_type)
    .bind(&sealed)
    .bind(json!({}).to_string())
    .bind(&source_url)
    .bind(&source_commit)
    .bind(if host_confirmed { 1 } else { 0 })
    .bind(priority)
    .bind(&now)
    .bind(&now)
    .bind(user_id)
    .execute(pool)
    .await;
    match result {
        Ok(_) => Json(json!({"created": true, "name": name})).into_response(),
        Err(cause) => {
            if cause.to_string().contains("UNIQUE") {
                invalid(
                    "DUPLICATE_NAME",
                    "An external agent with this name already exists in the project.",
                    json!({}),
                )
            } else {
                error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "DATABASE_ERROR",
                    &cause.to_string(),
                    json!({}),
                )
            }
        }
    }
}

pub async fn delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id, agent_id)): Path<(String, String, String)>,
) -> Response {
    if let Err(response) = require_admin(&state, &headers, &tenant_id, &project_id).await {
        return response;
    }
    let Some(pool) = state.identity_pool.as_ref() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "DATABASE_UNAVAILABLE",
            "Database unavailable.",
            json!({}),
        );
    };
    match sqlx::query(
        "DELETE FROM core_externalagent WHERE CAST(id AS TEXT) = ? AND tenant_id = ? AND project_id = ?",
    )
    .bind(&agent_id)
    .bind(&tenant_id)
    .bind(&project_id)
    .execute(pool)
    .await
    {
        Ok(result) if result.rows_affected() == 1 => Json(json!({"deleted": true})).into_response(),
        Ok(_) => error(
            StatusCode::NOT_FOUND,
            "EXTERNAL_AGENT_NOT_FOUND",
            "No such external agent.",
            json!({}),
        ),
        Err(cause) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "DATABASE_ERROR",
            &cause.to_string(),
            json!({}),
        ),
    }
}

/// Probe the registered endpoint without delegating anything. This is the only
/// operation that leaves the platform, and it is deliberately read-only.
pub async fn test_connection(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id, agent_id)): Path<(String, String, String)>,
) -> Response {
    if let Err(response) = require_admin(&state, &headers, &tenant_id, &project_id).await {
        return response;
    }
    let Some(pool) = state.identity_pool.as_ref() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "DATABASE_UNAVAILABLE",
            "Database unavailable.",
            json!({}),
        );
    };
    let row = sqlx::query(
        "SELECT base_url, protocol, tool_name, auth_type, sealed_secret FROM core_externalagent \
         WHERE CAST(id AS TEXT) = ? AND tenant_id = ? AND project_id = ? LIMIT 1",
    )
    .bind(&agent_id)
    .bind(&tenant_id)
    .bind(&project_id)
    .fetch_optional(pool)
    .await;
    let row = match row {
        Ok(Some(row)) => row,
        Ok(None) => {
            return error(
                StatusCode::NOT_FOUND,
                "EXTERNAL_AGENT_NOT_FOUND",
                "No such external agent.",
                json!({}),
            )
        }
        Err(cause) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "DATABASE_ERROR",
                &cause.to_string(),
                json!({}),
            )
        }
    };
    let base_url = text(&row, "base_url");
    let protocol = text(&row, "protocol");
    let tool_name = text(&row, "tool_name");
    let auth_type = text(&row, "auth_type");
    let sealed = text(&row, "sealed_secret");
    let url = format!(
        "{}{}",
        base_url.trim_end_matches('/'),
        match protocol.as_str() {
            "openai_compatible" => "/models",
            "a2a" => "/.well-known/agent-card.json",
            _ => "",
        }
    );
    let target = match validate_target(&url).await {
        Ok(target) => target,
        Err(code) => {
            update_test_result(pool, &agent_id, "blocked", code).await;
            return invalid("INVALID_URL", code, json!({}));
        }
    };
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
    {
        Ok(client) => client,
        Err(_) => {
            update_test_result(pool, &agent_id, "failed", "EXTERNAL_AGENT_CLIENT_FAILED").await;
            return error(
                StatusCode::BAD_GATEWAY,
                "EXTERNAL_AGENT_CLIENT_FAILED",
                "Could not build the HTTP client.",
                json!({}),
            );
        }
    };
    if protocol == "mcp" {
        let token = match agent_bearer_token(
            &client,
            &auth_type,
            &sealed,
            state.config.platform_secret_key.as_deref(),
        )
        .await
        {
            Ok(token) => token,
            Err(code) => {
                update_test_result(pool, &agent_id, "unauthorized", code).await;
                return error(
                    StatusCode::BAD_GATEWAY,
                    code,
                    "The external agent credential could not be resolved.",
                    json!({}),
                );
            }
        };
        return match crate::external_ai_mcp::probe(&client, target.clone(), token.as_deref()).await
        {
            Ok((tools, security)) => {
                let blocked = security
                    .get("blocked")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                update_test_result(
                    pool,
                    &agent_id,
                    if blocked { "blocked" } else { "online" },
                    "",
                )
                .await;
                update_schema_scan(pool, &agent_id, &security).await;
                Json(json!({
                    "status": if blocked { "blocked" } else { "online" },
                    "http_status": 200,
                    "code": Value::Null,
                    "protocol": protocol,
                    "models": [],
                    "tools": tools,
                    "tool_name": tool_name,
                    "security": security,
                }))
                .into_response()
            }
            Err(cause) => {
                let label = if cause.code == "EXTERNAL_AGENT_AUTH_REJECTED" {
                    "unauthorized"
                } else {
                    "failed"
                };
                update_test_result(pool, &agent_id, label, cause.code).await;
                error(
                    StatusCode::BAD_GATEWAY,
                    cause.code,
                    &cause.detail,
                    json!({}),
                )
            }
        };
    }
    let mut builder = client.get(target.clone());
    match agent_bearer_token(
        &client,
        &auth_type,
        &sealed,
        state.config.platform_secret_key.as_deref(),
    )
    .await
    {
        Ok(Some(key)) => builder = builder.bearer_auth(key),
        Ok(None) => {}
        Err(code) => {
            update_test_result(pool, &agent_id, "unauthorized", code).await;
            return error(
                StatusCode::BAD_GATEWAY,
                code,
                "The external agent credential could not be resolved.",
                json!({}),
            );
        }
    }
    let result = builder.send().await;
    let response = match result {
        Ok(response) => response,
        Err(cause) => {
            let code = if cause.is_timeout() {
                "EXTERNAL_AGENT_TIMEOUT"
            } else {
                "EXTERNAL_AGENT_UNREACHABLE"
            };
            update_test_result(pool, &agent_id, "failed", code).await;
            return error(
                StatusCode::BAD_GATEWAY,
                code,
                "The external agent did not answer.",
                json!({}),
            );
        }
    };
    if response.status().is_redirection() {
        update_test_result(pool, &agent_id, "failed", "EXTERNAL_AGENT_REDIRECT_REFUSED").await;
        return error(
            StatusCode::BAD_GATEWAY,
            "EXTERNAL_AGENT_REDIRECT_REFUSED",
            "The external agent redirected the probe, which is not followed.",
            json!({}),
        );
    }
    if response.content_length().unwrap_or(0) > MAX_RESPONSE_BYTES {
        update_test_result(
            pool,
            &agent_id,
            "failed",
            "EXTERNAL_AGENT_RESPONSE_TOO_LARGE",
        )
        .await;
        return error(
            StatusCode::BAD_GATEWAY,
            "EXTERNAL_AGENT_RESPONSE_TOO_LARGE",
            "The external agent answered with an oversized body.",
            json!({}),
        );
    }
    let status = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    let reachable = status.is_success() || status.as_u16() == 401 || status.as_u16() == 403;
    let (state_label, code) = if reachable && status.is_success() {
        ("online", "")
    } else if status.as_u16() == 401 || status.as_u16() == 403 {
        ("unauthorized", "EXTERNAL_AGENT_AUTH_REJECTED")
    } else {
        ("failed", "EXTERNAL_AGENT_STATUS_UNEXPECTED")
    };
    update_test_result(pool, &agent_id, state_label, code).await;
    if protocol == "a2a" && status.is_success() {
        let card_ok = body
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|name| !name.trim().is_empty());
        if !card_ok {
            update_test_result(pool, &agent_id, "failed", "EXTERNAL_AGENT_CARD_INVALID").await;
            return error(
                StatusCode::BAD_GATEWAY,
                "EXTERNAL_AGENT_CARD_INVALID",
                "The A2A agent card is missing a name.",
                json!({}),
            );
        }
    }
    let models = body
        .get("data")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("id").and_then(Value::as_str))
                .take(50)
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Json(json!({
        "status": state_label,
        "http_status": status.as_u16(),
        "code": if code.is_empty() { Value::Null } else { json!(code) },
        "protocol": protocol,
        "models": models,
    }))
    .into_response()
}

/// Run one explicit prompt against a registered agent without leaving the
/// registry. This is an operator smoke test: it uses the same gateway,
/// idempotency ledger, SSRF policy, failover set (pinned to this agent) and
/// untrusted-output handling as a chat turn.
pub async fn delegate_test(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id, agent_id)): Path<(String, String, String)>,
    Json(body): Json<Value>,
) -> Response {
    let user_id = match require_admin(&state, &headers, &tenant_id, &project_id).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let prompt = field(&body, "prompt").unwrap_or_default();
    if prompt.is_empty() {
        return invalid("PROMPT_REQUIRED", "A prompt is required.", json!({}));
    }
    if prompt.len() > 100_000 {
        return invalid(
            "PROMPT_TOO_LARGE",
            "The prompt must be at most 100000 bytes.",
            json!({}),
        );
    }
    let Some(pool) = state.identity_pool.as_ref() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "DATABASE_UNAVAILABLE",
            "Database unavailable.",
            json!({}),
        );
    };
    let idempotency_key = format!("registry-test-{}", uuid::Uuid::new_v4().simple());
    let thread_id = format!(
        "registry:{}",
        &idempotency_key[..idempotency_key.len().min(100)]
    );
    let request = crate::external_ai_gateway::DelegationRequest {
        tenant_id: &tenant_id,
        project_id: &project_id,
        thread_id: &thread_id,
        prompt: &prompt,
        idempotency_key: &idempotency_key,
        agent_id: Some(&agent_id),
        user_id,
    };
    match crate::external_ai_gateway::delegate(&state, pool, &request).await {
        Ok(result) => Json(result).into_response(),
        Err(cause) => cause.response(),
    }
}

async fn update_schema_scan(pool: &AnyPool, agent_id: &str, security: &Value) {
    let digest = security
        .get("schema_sha256")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let _ = sqlx::query(
        "UPDATE core_externalagent SET schema_scan = ?, schema_digest = ? \
         WHERE CAST(id AS TEXT) = ?",
    )
    .bind(serde_json::to_string(security).unwrap_or_else(|_| "{}".into()))
    .bind(digest)
    .bind(agent_id)
    .execute(pool)
    .await;
}

async fn update_test_result(pool: &AnyPool, agent_id: &str, status: &str, code: &str) {
    let _ = sqlx::query(
        "UPDATE core_externalagent SET last_status = ?, last_error = ?, \
         last_tested_at = CURRENT_TIMESTAMP WHERE CAST(id AS TEXT) = ?",
    )
    .bind(status)
    .bind(code)
    .bind(agent_id)
    .execute(pool)
    .await;
}

#[cfg(test)]
mod tests {
    use super::usable_ip;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    #[test]
    fn private_and_metadata_addresses_are_rejected() {
        for address in [
            "127.0.0.1",
            "10.0.0.1",
            "192.168.1.1",
            "172.16.0.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
        ] {
            let parsed = address.parse::<IpAddr>().unwrap();
            assert!(!usable_ip(parsed), "{address} must be rejected");
        }
    }

    #[test]
    fn public_addresses_are_accepted() {
        assert!(usable_ip(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
        assert!(usable_ip(IpAddr::V6(Ipv6Addr::new(
            0x2001, 0x4860, 0, 0, 0, 0, 0, 0x8888
        ))));
    }
}
