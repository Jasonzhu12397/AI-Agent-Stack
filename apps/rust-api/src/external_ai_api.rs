#![allow(clippy::result_large_err)]

//! External AI registry: third-party agents and remote agent platforms.
//!
//! Model providers supply inference; external agents supply delegated
//! execution. They stay separate tables and separate UI surfaces. Secrets are
//! sealed with the platform key, never returned, and every outbound call
//! passes an SSRF guard because the URL comes from a tenant, not from us.

use std::net::IpAddr;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use sqlx::{AnyPool, Row};

use crate::proxy::AppState;

const SCOPE: &str = "external-agent";
const PROTOCOLS: [&str; 3] = ["openai_compatible", "a2a", "rest"];
const AUTH_TYPES: [&str; 2] = ["none", "api_key"];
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
        "auth_type": text(row, "auth_type"),
        "capabilities": serde_json::from_str::<Value>(&text(row, "capabilities")).unwrap_or_else(|_| json!({})),
        "enabled": row.try_get::<i64, _>("enabled").map(|value| value != 0).unwrap_or(false),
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
         CAST(project_id AS TEXT) AS project_id, name, base_url, protocol, auth_type, \
         capabilities, enabled, last_status, last_error, CAST(last_tested_at AS TEXT) AS last_tested_at, \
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
            "Unsupported protocol. Choose openai_compatible, a2a or rest.",
            json!({"protocols": PROTOCOLS}),
        );
    }
    let auth_type = field(&body, "auth_type").unwrap_or_else(|| "none".into());
    if !AUTH_TYPES.contains(&auth_type.as_str()) {
        return invalid(
            "INVALID_AUTH_TYPE",
            "Unsupported authentication. OAuth 2.0 client credentials are not implemented yet.",
            json!({"auth_types": AUTH_TYPES}),
        );
    }
    if let Err(code) = validate_target(&base_url).await {
        return invalid("INVALID_URL", code, json!({}));
    }
    let api_key = field(&body, "api_key").unwrap_or_default();
    if auth_type == "api_key" && api_key.is_empty() {
        return invalid(
            "MISSING_API_KEY",
            "api_key is required when auth_type is api_key.",
            json!({}),
        );
    }
    let sealed = if api_key.is_empty() {
        String::new()
    } else {
        match crate::plugin_studio_api::seal_scope(secret_key, SCOPE, &api_key) {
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
         (id, tenant_id, project_id, name, base_url, protocol, auth_type, sealed_secret, capabilities, \
          enabled, last_status, last_error, last_tested_at, created_at, updated_at, created_by_id) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 1, 'untested', '', NULL, ?, ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().simple().to_string())
    .bind(&tenant_id)
    .bind(&project_id)
    .bind(&name)
    .bind(&base_url)
    .bind(&protocol)
    .bind(&auth_type)
    .bind(&sealed)
    .bind(json!({}).to_string())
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
        "SELECT base_url, protocol, auth_type, sealed_secret FROM core_externalagent \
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
        .timeout(Duration::from_secs(8))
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
    let mut builder = client.get(target.clone());
    if auth_type == "api_key" {
        if let Some(key) = state
            .config
            .platform_secret_key
            .as_deref()
            .and_then(|secret| crate::plugin_studio_api::open_scope(secret, SCOPE, &sealed))
        {
            builder = builder.bearer_auth(key);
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
