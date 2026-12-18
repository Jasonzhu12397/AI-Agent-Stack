#![allow(clippy::result_large_err)]

use std::collections::HashSet;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{Duration, Utc};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::Row;

use crate::proxy::AppState;
pub(crate) use crate::tenancy::is_postgres;

pub async fn heartbeat(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let node = match authenticate_node(pool, &headers, payload.get("node_id")).await {
        Ok(node) => node,
        Err(response) => return response,
    };
    if serde_json::to_vec(&payload)
        .map(|bytes| bytes.len())
        .unwrap_or(0)
        > 16384
    {
        return error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "heartbeat payload must not exceed 16 KiB.",
        );
    }
    let capabilities = match payload.get("capabilities") {
        None => node.capabilities,
        Some(Value::Array(items)) => {
            let mut unique = HashSet::new();
            for item in items {
                let Some(text) = item.as_str() else {
                    return error(StatusCode::BAD_REQUEST, "capabilities must contain at most 64 unique identifier strings of 1-96 characters.");
                };
                if text.len() > 96 || !valid_identifier(text) || !unique.insert(text.to_string()) {
                    return error(StatusCode::BAD_REQUEST, "capabilities must contain at most 64 unique identifier strings of 1-96 characters.");
                }
            }
            if unique.len() > 64 {
                return error(StatusCode::BAD_REQUEST, "capabilities must contain at most 64 unique identifier strings of 1-96 characters.");
            }
            Value::Array(items.clone())
        }
        Some(_) => return error(
            StatusCode::BAD_REQUEST,
            "capabilities must contain at most 64 unique identifier strings of 1-96 characters.",
        ),
    };
    let bundle_digests = match payload.get("bundle_digests") {
        None => node.bundle_digests,
        Some(Value::Array(items)) => {
            if items.len() > 128 {
                return error(
                    StatusCode::BAD_REQUEST,
                    "bundle_digests must contain at most 128 lowercase SHA-256 digests.",
                );
            }
            let mut unique = HashSet::new();
            for item in items {
                let Some(text) = item.as_str() else {
                    return error(
                        StatusCode::BAD_REQUEST,
                        "bundle_digests must contain at most 128 lowercase SHA-256 digests.",
                    );
                };
                let lower = text.to_ascii_lowercase();
                if lower.len() != 64 || !lower.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return error(
                        StatusCode::BAD_REQUEST,
                        "bundle_digests must contain at most 128 lowercase SHA-256 digests.",
                    );
                }
                unique.insert(lower);
            }
            json!(unique.into_iter().collect::<Vec<_>>())
        }
        Some(_) => {
            return error(
                StatusCode::BAD_REQUEST,
                "bundle_digests must contain at most 128 lowercase SHA-256 digests.",
            )
        }
    };
    let agent_version = match payload.get("agent_version") {
        None => node.agent_version,
        Some(Value::String(value))
            if value.len() <= 40 && (value.is_empty() || valid_version(value)) =>
        {
            value.clone()
        }
        _ => return error(StatusCode::BAD_REQUEST, "agent_version is invalid."),
    };
    let cluster_name = match payload.get("cluster_name") {
        None => node.cluster_name,
        Some(Value::String(value)) if value.len() <= 120 => value.clone(),
        _ => return error(StatusCode::BAD_REQUEST, "cluster_name is invalid."),
    };
    let now = timestamp();
    let remote = client_ip(&headers);
    let sql_update = if is_postgres(&state) {
        "UPDATE core_agentnode SET agent_version = ?, capabilities = ?, node_bundle_digests = ?, \
         cluster_name = ?, status = 'online', last_seen_at = NOW(), last_seen_ip = ?, updated_at = NOW() \
         WHERE CAST(id AS TEXT) = ?"
    } else {
        "UPDATE core_agentnode SET agent_version = ?, capabilities = ?, node_bundle_digests = ?, \
         cluster_name = ?, status = 'online', last_seen_at = ?, last_seen_ip = ?, updated_at = ? \
         WHERE CAST(id AS TEXT) = ?"
    };
    let mut query = sqlx::query(sql_update)
        .bind(&agent_version)
        .bind(serde_json::to_string(&capabilities).unwrap_or_else(|_| "[]".to_string()))
        .bind(serde_json::to_string(&bundle_digests).unwrap_or_else(|_| "[]".to_string()))
        .bind(&cluster_name);
    if is_postgres(&state) {
        query = query.bind(&remote);
    } else {
        query = query.bind(&now).bind(&remote).bind(&now);
    }
    if let Err(value) = query.bind(&node.id).execute(pool).await {
        return database_error(value.to_string());
    }
    Json(json!({"node_id": node.id, "status": "online", "server_time": now})).into_response()
}

pub async fn renew_lease(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(command_id): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let node = match authenticate_node(pool, &headers, payload.get("node_id")).await {
        Ok(node) => node,
        Err(response) => return response,
    };
    let Some(lease) = lease_header(&headers) else {
        return error(
            StatusCode::BAD_REQUEST,
            "A valid X-Agent-Lease header is required.",
        );
    };
    let now = timestamp();
    let expires = sql_expression_after(&state, 90);
    let now_expr = if is_postgres(&state) {
        "NOW()".to_string()
    } else {
        format!("'{now}'")
    };
    let lease_compare = if is_postgres(&state) {
        "CAST(? AS timestamp)"
    } else {
        "?"
    };
    let update = format!(
        "UPDATE core_agentcommand SET lease_expires_at = {expires}, updated_at = {now_expr} \
         WHERE CAST(id AS TEXT) = ? AND CAST(node_id AS TEXT) = ? AND status = 'running' \
         AND lease_token = ? AND lease_expires_at >= {lease_compare}"
    );
    match sqlx::query(sqlx::AssertSqlSafe(update))
        .bind(&command_id)
        .bind(&node.id)
        .bind(&lease)
        .bind(&now)
        .execute(pool)
        .await
    {
        Ok(result) if result.rows_affected() == 1 => {}
        Ok(_) => return error(StatusCode::NOT_FOUND, "Command not found."),
        Err(value) => return database_error(value.to_string()),
    }
    Json(json!({"id": command_id, "lease_expires_at": expires_text(&state, &now)})).into_response()
}

pub async fn command_result(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(command_id): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let node = match authenticate_node(pool, &headers, payload.get("node_id")).await {
        Ok(node) => node,
        Err(response) => return response,
    };
    let Some(lease) = lease_header(&headers) else {
        return error(
            StatusCode::BAD_REQUEST,
            "A valid X-Agent-Lease header is required.",
        );
    };
    let outcome = payload.get("outcome").and_then(Value::as_str).unwrap_or("");
    if !matches!(outcome, "succeeded" | "failed") {
        return error(
            StatusCode::BAD_REQUEST,
            "outcome must be succeeded or failed.",
        );
    }
    let result = payload.get("result").cloned().unwrap_or_else(|| json!({}));
    if !result.is_object()
        || serde_json::to_vec(&result)
            .map(|bytes| bytes.len())
            .unwrap_or(0)
            > 65536
    {
        return error(
            StatusCode::BAD_REQUEST,
            "result must be a JSON object no larger than 64 KiB.",
        );
    }
    let error_value = payload.get("error").cloned();
    if error_value.as_ref().is_some_and(|value| !value.is_object()) {
        return error(StatusCode::BAD_REQUEST, "error must be a JSON object.");
    }
    let lease_time = if is_postgres(&state) {
        "to_char(lease_expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')"
    } else {
        "strftime('%Y-%m-%d %H:%M:%S', lease_expires_at)"
    };
    let select = format!(
        "SELECT CAST(id AS TEXT) AS id, command_type, status, result, error, \
         {lease_time} AS lease_text, CAST(deployment_id AS TEXT) AS deployment_id \
         FROM core_agentcommand WHERE CAST(id AS TEXT) = ? AND CAST(node_id AS TEXT) = ? LIMIT 1"
    );
    let row = match sqlx::query(sqlx::AssertSqlSafe((select).to_string()))
        .bind(&command_id)
        .bind(&node.id)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return error(StatusCode::NOT_FOUND, "Command not found."),
        Err(value) => return database_error(value.to_string()),
    };
    let status: String = row.try_get("status").unwrap_or_default();
    let stored_result: Option<String> = row.try_get("result").ok();
    let stored_error: Option<String> = row.try_get("error").ok();
    if matches!(status.as_str(), "succeeded" | "failed") {
        let same = (outcome == "succeeded"
            && status == "succeeded"
            && stored_result.as_deref() == Some(&result.to_string())
            && stored_error.is_none())
            || (outcome == "failed"
                && status == "failed"
                && stored_result.is_none()
                && stored_error.as_deref()
                    == error_value.as_ref().map(Value::to_string).as_deref());
        if same {
            return Json(json!({"id": command_id, "status": status, "deployment_id": row.try_get::<Option<String>, _>("deployment_id").ok().flatten()})).into_response();
        }
        return error(
            StatusCode::CONFLICT,
            "Command already has a different terminal result.",
        );
    }
    let expires: Option<String> = row.try_get("lease_text").ok().flatten();
    if status != "running"
        || expires
            .as_deref()
            .is_none_or(|value| value < timestamp().as_str())
    {
        return error(
            StatusCode::NOT_FOUND,
            "Command lease is invalid or expired.",
        );
    }
    let stored_lease: Option<String> =
        sqlx::query_scalar("SELECT lease_token FROM core_agentcommand WHERE CAST(id AS TEXT) = ?")
            .bind(&command_id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten();
    if stored_lease.as_deref() != Some(lease.as_str()) {
        return error(
            StatusCode::NOT_FOUND,
            "Command lease is invalid or expired.",
        );
    }
    let deployment_id_for_fence: Option<String> = row.try_get("deployment_id").ok().flatten();
    let fenced = if node.node_type == "eph_node" {
        match deployment_id_for_fence.as_deref() {
            None => false,
            Some(deployment_id) => {
                let plan_result: Option<String> = sqlx::query_scalar(
                    "SELECT CAST(plan_result AS TEXT) FROM core_clusterdeployment \
                     WHERE CAST(id AS TEXT) = ? LIMIT 1",
                )
                .bind(deployment_id)
                .fetch_optional(pool)
                .await
                .ok()
                .flatten();
                match plan_result {
                    None => true,
                    Some(text) => serde_json::from_str::<Value>(&text)
                        .ok()
                        .and_then(|plan| plan.get("dual_agent").cloned())
                        .and_then(|dual| dual.as_object().cloned())
                        .is_some_and(|dual| {
                            dual.get("target_agent_owns_cluster")
                                .and_then(Value::as_bool)
                                == Some(true)
                                || dual.get("pivot_executed").and_then(Value::as_bool) == Some(true)
                        }),
                }
            }
        }
    } else {
        false
    };
    if fenced {
        let now = timestamp();
        let error_text = json!({
            "code": "AGENT_CONTROL_OWNERSHIP_FENCED",
            "retryable": false
        });
        let _ = sqlx::query(
            "UPDATE core_agentcommand SET status = 'failed', error = ?, finished_at = ?, \
             lease_token = NULL, lease_expires_at = NULL, updated_at = ? WHERE CAST(id AS TEXT) = ?",
        )
        .bind(error_text.to_string())
        .bind(&now)
        .bind(&now)
        .bind(&command_id)
        .execute(pool)
        .await;
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": {
                    "code": "AGENT_CONTROL_OWNERSHIP_FENCED",
                    "detail": "EPH Agent no longer owns this cluster command."
                }
            })),
        )
            .into_response();
    }
    if outcome == "succeeded" {
        let command_type: String = row.try_get("command_type").unwrap_or_default();
        let stored_payload: Value = sqlx::query_scalar::<_, String>(
            "SELECT CAST(payload AS TEXT) FROM core_agentcommand WHERE CAST(id AS TEXT) = ?",
        )
        .bind(&command_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| json!({}));
        if let Some(detail) =
            crate::command_contracts::validate_result(&command_type, &stored_payload, &result)
        {
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": {"code": "COMMAND_RESULT_INVALID", "detail": detail}
                })),
            )
                .into_response();
        }
    }
    let now = timestamp();
    let status_value = if outcome == "succeeded" {
        "succeeded"
    } else {
        "failed"
    };
    let result_text = if outcome == "succeeded" {
        Some(result.to_string())
    } else {
        None
    };
    let error_text = if outcome == "failed" {
        error_value.as_ref().map(Value::to_string)
    } else {
        None
    };
    let lease_compare = if is_postgres(&state) {
        "CAST(? AS timestamp)"
    } else {
        "?"
    };
    let timestamp_value = if is_postgres(&state) {
        "CAST(? AS timestamp)"
    } else {
        "?"
    };
    let update = format!(
        "UPDATE core_agentcommand SET status = ?, result = ?, error = ?, finished_at = {timestamp_value}, \
                  lease_token = NULL, lease_expires_at = NULL, updated_at = {timestamp_value} \
                  WHERE CAST(id AS TEXT) = ? AND CAST(node_id AS TEXT) = ? AND status = 'running' \
                  AND lease_token = ? AND lease_expires_at >= {lease_compare}"
    );
    match sqlx::query(sqlx::AssertSqlSafe(update))
        .bind(status_value)
        .bind(result_text)
        .bind(error_text)
        .bind(&now)
        .bind(&now)
        .bind(&command_id)
        .bind(&node.id)
        .bind(&lease)
        .bind(&now)
        .execute(pool)
        .await
    {
        Ok(result) if result.rows_affected() == 1 => {}
        Ok(_) => {
            return error(
                StatusCode::CONFLICT,
                "Command was taken over by another Agent.",
            )
        }
        Err(value) => return database_error(value.to_string()),
    }
    let deployment_id: Option<String> = row.try_get("deployment_id").ok().flatten();
    // A real change made every older snapshot describe a past state. Queue the
    // follow-up backup, but never fail the result report if bookkeeping fails.
    if status_value == "succeeded" {
        let command_type: String = row.try_get("command_type").unwrap_or_default();
        let proof = match command_type.as_str() {
            "cluster.kubernetes.version.upgrade" => Some("upgrade_performed"),
            "cluster.kubernetes.version.rollback" => Some("rolled_back"),
            "cluster.scale" => Some("scale_performed"),
            _ => None,
        };
        if let (Some(proof), Some(deployment_id)) = (proof, deployment_id.as_deref()) {
            if result.get(proof).and_then(Value::as_bool) == Some(true) {
                let _ = crate::backup_queue::queue_change_backup(
                    pool,
                    deployment_id,
                    &command_id,
                    &now,
                )
                .await;
            }
        }
    }
    Json(json!({"id": command_id, "status": status_value, "deployment_id": deployment_id}))
        .into_response()
}

fn ip_in_rule(ip: std::net::IpAddr, rule: &str) -> bool {
    let rule = rule.trim();
    if let Some((network, prefix)) = rule.split_once('/') {
        let (Ok(network), Ok(prefix)) = (network.parse::<std::net::IpAddr>(), prefix.parse::<u8>())
        else {
            return false;
        };
        let bits = match (ip, network) {
            (std::net::IpAddr::V4(ip), std::net::IpAddr::V4(network)) => {
                if prefix > 32 {
                    return false;
                }
                prefix == 0 || (u32::from(ip) ^ u32::from(network)) >> (32 - prefix) == 0
            }
            (std::net::IpAddr::V6(ip), std::net::IpAddr::V6(network)) => {
                if prefix > 128 {
                    return false;
                }
                prefix == 0 || (u128::from(ip) ^ u128::from(network)) >> (128 - prefix) == 0
            }
            _ => false,
        };
        return bits;
    }
    rule.parse::<std::net::IpAddr>().ok() == Some(ip)
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right) {
        difference |= a ^ b;
    }
    difference == 0
}

fn verified_client_certificate(headers: &HeaderMap, expected_fingerprint: &str) -> bool {
    let Some(peer) = headers
        .get("x-agent-peer-ip")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<std::net::IpAddr>().ok())
    else {
        return false;
    };
    let trusted = if let Ok(proxy) = std::env::var("AGENT_MTLS_TRUSTED_PROXY_IP") {
        let proxy = proxy.trim();
        !proxy.is_empty()
            && proxy
                .parse::<std::net::IpAddr>()
                .map(|proxy| proxy == peer)
                .unwrap_or(false)
    } else {
        false
    } || std::env::var("AGENT_MTLS_TRUSTED_PROXY_CIDRS")
        .map(|cidrs| {
            cidrs
                .split(',')
                .map(str::trim)
                .filter(|entry| !entry.is_empty())
                .any(|entry| ip_in_rule(peer, entry))
        })
        .unwrap_or(false);
    if !trusted {
        return false;
    }
    let verified = headers
        .get("x-verified-client-cert-sha256")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    verified.len() == 64
        && verified.bytes().all(|byte| byte.is_ascii_hexdigit())
        && constant_time_eq(verified.as_bytes(), expected_fingerprint.as_bytes())
}

struct Node {
    id: String,
    node_type: String,
    capabilities: Value,
    bundle_digests: Value,
    agent_version: String,
    cluster_name: String,
    tenant_id: String,
    project_id: String,
}

async fn authenticate_node(
    pool: &sqlx::AnyPool,
    headers: &HeaderMap,
    node_id: Option<&Value>,
) -> Result<Node, Response> {
    let authorization = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let (scheme, token) = authorization.split_once(' ').unwrap_or(("", ""));
    if !scheme.eq_ignore_ascii_case("bearer") || token.is_empty() || token.len() > 512 {
        return Err(error(
            StatusCode::UNAUTHORIZED,
            "Invalid or revoked node credential.",
        ));
    }
    let Some(node_id) = node_id.and_then(Value::as_str) else {
        return Err(error(
            StatusCode::UNAUTHORIZED,
            "Invalid or revoked node credential.",
        ));
    };
    let sql = "SELECT CAST(id AS TEXT) AS id, node_type, CAST(capabilities AS TEXT) AS capabilities, CAST(node_bundle_digests AS TEXT) AS bundle_digests_text, agent_version, cluster_name, credential_hash, status, CAST(tenant_id AS TEXT) AS tenant_id, CAST(project_id AS TEXT) AS project_id, CASE WHEN client_certificate_revoked_at IS NULL THEN 0 ELSE 1 END AS certificate_revoked, client_certificate_fingerprint FROM core_agentnode WHERE CAST(id AS TEXT) = ? LIMIT 1";
    let row = match sqlx::query(sql).bind(node_id).fetch_optional(pool).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            return Err(error(
                StatusCode::UNAUTHORIZED,
                "Invalid or revoked node credential.",
            ))
        }
        Err(value) => return Err(database_error(value.to_string())),
    };
    let status: String = row.try_get("status").unwrap_or_default();
    let revoked: i64 = row.try_get("certificate_revoked").unwrap_or(0);
    let fingerprint: String = row
        .try_get::<Option<String>, _>("client_certificate_fingerprint")
        .ok()
        .flatten()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let mtls_required = std::env::var("AGENT_MTLS_REQUIRED")
        .map(|value| value.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    if mtls_required && fingerprint.is_empty() {
        return Err(error(
            StatusCode::UNAUTHORIZED,
            "Invalid or revoked node credential.",
        ));
    }
    if !fingerprint.is_empty() && !verified_client_certificate(headers, &fingerprint) {
        return Err(error(
            StatusCode::UNAUTHORIZED,
            "Invalid or revoked node credential.",
        ));
    }
    let expected: String = row.try_get("credential_hash").unwrap_or_default();
    let supplied = hex::encode(Sha256::digest(token.as_bytes()));
    if status == "revoked" || revoked != 0 || supplied != expected {
        return Err(error(
            StatusCode::UNAUTHORIZED,
            "Invalid or revoked node credential.",
        ));
    }
    Ok(Node {
        id: row.try_get("id").unwrap_or_default(),
        node_type: row.try_get("node_type").unwrap_or_default(),
        capabilities: row
            .try_get::<Option<String>, _>("capabilities")
            .ok()
            .flatten()
            .and_then(|value| serde_json::from_str(&value).ok())
            .unwrap_or_else(|| json!([])),
        bundle_digests: row
            .try_get::<Option<String>, _>("bundle_digests_text")
            .ok()
            .flatten()
            .and_then(|value| serde_json::from_str(&value).ok())
            .unwrap_or_else(|| json!([])),
        agent_version: row.try_get("agent_version").unwrap_or_default(),
        cluster_name: row.try_get("cluster_name").unwrap_or_default(),
        tenant_id: row.try_get("tenant_id").unwrap_or_default(),
        project_id: row.try_get("project_id").unwrap_or_default(),
    })
}

fn valid_identifier(value: &str) -> bool {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '/' | '-'))
}

fn valid_version(value: &str) -> bool {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '_' | '-'))
}

fn lease_header(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get("x-agent-lease")?.to_str().ok()?.trim();
    let normalized = raw.replace('-', "").to_ascii_lowercase();
    if normalized.len() != 32 || !normalized.chars().all(|value| value.is_ascii_hexdigit()) {
        return None;
    }
    Some(normalized)
}

fn timestamp() -> String {
    Utc::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

fn sql_expression_after(state: &AppState, seconds: i64) -> String {
    if is_postgres(state) {
        format!("NOW() + INTERVAL '{seconds} seconds'")
    } else {
        format!("datetime('now', '+{seconds} seconds')")
    }
}

fn expires_text(state: &AppState, now: &str) -> String {
    if is_postgres(state) {
        "NOW() + INTERVAL '90 seconds'".to_string()
    } else {
        let base =
            chrono::NaiveDateTime::parse_from_str(now, "%Y-%m-%d %H:%M:%S").unwrap_or_default();
        (base + Duration::seconds(90))
            .format("%Y-%m-%d %H:%M:%S")
            .to_string()
    }
}

fn client_ip(headers: &HeaderMap) -> String {
    headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("")
        .to_string()
}

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"detail": "The service is temporarily unavailable."})),
    )
        .into_response()
}

fn database_error(value: String) -> Response {
    tracing::error!(%value, "rust agent runtime database operation failed");
    unavailable()
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"detail": message}))).into_response()
}

const EPH_COMMANDS: &[&str] = &[
    "host.network.observe",
    "node.health",
    "host.preflight",
    "cluster.plan",
    "cluster.health",
    "cluster.network.inspect",
    "cluster.observe",
    "cluster.diagnose",
    "cluster.postflight",
    "k8s.resource.read",
    "capi.cluster.observe",
    "metal3.host.inspect",
    "cluster.manifest.validate",
    "eph.preflight",
    "eph.node_files.inspect",
    "eph.node_files.preflight",
    "eph.node_files.diagnose",
    "eph.node_files.execute",
    "eph.memory.forget",
    "eph.memory.recall",
    "eph.memory.stats",
    "eph.memory.export",
    "eph.memory.import",
    "eph.network.configure",
    "eph.source.observe",
    "eph.bootstrap.render",
    "eph.controlstack.apply",
    "eph.metal3.bmh.apply",
    "eph.metal3.bmh.observe",
    "eph.metal3.bmh.wait_ready",
    "eph.metal3.pxe.observe",
    "eph.capi.cluster.apply",
    "eph.capi.cluster.observe",
    "eph.capi.cluster.wait_ready",
    "eph.target.agent.bootstrap",
    "eph.os_image.build",
    "eph.pod_image.build",
];
const TARGET_COMMANDS: &[&str] = &[
    "host.network.observe",
    "node.health",
    "host.preflight",
    "cluster.health",
    "cluster.network.inspect",
    "cluster.observe",
    "cluster.diagnose",
    "cluster.postflight",
    "cluster.manifest.validate",
    "cluster.kubernetes.version.upgrade",
    "cluster.scale",
    "cluster.kubernetes.version.rollback",
    "cluster.kubernetes.upgrade.readiness",
    "cluster.kubernetes.recovery.report",
    "cluster.worker.repair",
    "target.network.upgrade",
    "target.network.rollback",
    "target.network.revisions",
    "cluster.kubernetes.backup.run",
    "cluster.kubernetes.backup.status",
    "k8s.resource.read",
    "target.cluster.observe",
    "target.control_stack.apply",
    "target.capi.observe",
    "target.capi.pivot.dry_run",
    "target.capi.pivot",
    "target.cluster.recycle",
    "target.cluster.pools.observe",
    "target.cluster.scale_pools",
    "target.metal3.observe",
    "target.kubevirt.observe",
    "target.kubevirt.deploy",
    "target.kubevirt.create",
    "target.kubevirt.start",
    "target.kubevirt.stop",
    "target.kubevirt.migrate",
    "target.kubevirt.delete",
    "target.kubeovn.observe",
    "target.kubeovn.deploy",
    "target.kubeovn.create_vpc",
    "target.kubeovn.delete_vpc",
    "target.kubeovn.create_subnet",
    "target.kubeovn.create_attachment",
    "target.kubeovn.delete_attachment",
    "target.workload.observe",
    "target.metal3.verify_ownership",
    "target.metal3.user_data.bind",
    "target.metal3.user_data.unbind",
    "target.metal3.user_data.verify",
    "target.worker.ntp.validate",
    "target.ntp.control_plane.render",
    "target.ntp.control_plane.verify_bootstrap",
    "target.ntp.internal.probe",
    "target.handoff.evaluate",
    "target.eph.cleanup",
    "target.worker.provision",
    "target.node_files.inspect",
    "target.node_files.preflight",
    "target.node_files.diagnose",
    "target.node_files.execute",
    "target.memory.forget",
    "target.memory.recall",
    "target.memory.stats",
    "target.memory.export",
    "target.memory.import",
    "target.network.apply",
    "target.network.fabric.plan",
    "target.network.fabric.apply",
    "target.network.fabric.status",
    "target.network.fabric.switch.apply",
    "target.network.fabric.switch.status",
    "target.os_image.build",
    "target.os.user_data.render",
    "target.pod_image.build",
    "cluster.scale",
    "cluster.worker.repair",
    "target.network.upgrade",
    "target.network.rollback",
    "target.network.revisions",
];
const LOCAL_COMMANDS: &[&str] = &[
    "local.system_info",
    "local.disk_usage",
    "local.os_image.build",
    "local.pod_image.build",
];
const MUTATING_COMMANDS: &[&str] = &[
    "eph.node_files.execute",
    "eph.memory.forget",
    "eph.memory.import",
    "target.capi.pivot",
    "target.metal3.user_data.bind",
    "target.metal3.user_data.unbind",
    "target.worker.provision",
    "target.node_files.execute",
    "target.memory.forget",
    "target.memory.import",
    "target.eph.cleanup",
    "target.kubevirt.deploy",
    "target.kubeovn.deploy",
    "cluster.scale",
    "cluster.worker.repair",
    "target.network.upgrade",
    "target.network.rollback",
    "cluster.kubernetes.version.upgrade",
    "cluster.kubernetes.version.rollback",
    "cluster.kubernetes.backup.run",
];
const APPROVAL_REQUIRED_COMMANDS: &[&str] = &[
    "cluster.kubernetes.version.upgrade",
    "cluster.kubernetes.version.rollback",
    "cluster.scale",
    "cluster.worker.repair",
    "target.network.upgrade",
    "target.network.rollback",
    "target.kubevirt.deploy",
    "target.kubeovn.deploy",
    "target.kubevirt.create",
    "target.kubevirt.start",
    "target.kubevirt.stop",
    "target.kubevirt.migrate",
    "target.kubevirt.delete",
    "target.capi.pivot",
    "target.metal3.user_data.bind",
    "target.metal3.user_data.unbind",
    "target.cluster.recycle",
    "target.cluster.scale_pools",
    "target.control_stack.apply",
    "target.kubeovn.create_vpc",
    "target.kubeovn.delete_vpc",
    "target.kubeovn.create_subnet",
    "target.kubeovn.create_attachment",
    "target.kubeovn.delete_attachment",
];

pub(crate) fn command_surface(node_type: &str) -> &'static [&'static str] {
    match node_type {
        "eph_node" => EPH_COMMANDS,
        "local_runner" => LOCAL_COMMANDS,
        _ => TARGET_COMMANDS,
    }
}

pub(crate) fn approval_required(command_type: &str) -> bool {
    APPROVAL_REQUIRED_COMMANDS.contains(&command_type) || MUTATING_COMMANDS.contains(&command_type)
}

// Legacy agents announce short capability names such as "exec" or "observe"
// while newer ones announce the full command id. Accept both spellings, and
// keep "exec" as the historical generic execution capability.
fn declares_command(declared: &[String], command_type: &str) -> bool {
    declared.iter().any(|capability| {
        capability == command_type
            || capability == "exec"
            || command_type
                .rsplit('.')
                .next()
                .is_some_and(|tail| tail == capability)
    })
}

async fn inject_one_switch_credential(
    state: &AppState,
    pool: &sqlx::AnyPool,
    tenant_id: &str,
    management: &mut serde_json::Map<String, Value>,
) -> Result<(), String> {
    let reference = management
        .get("credential_ref")
        .and_then(Value::as_str)
        .unwrap_or("");
    let Some(credential_id) = reference.strip_prefix("plugin://") else {
        return Ok(());
    };
    if credential_id.is_empty()
        || credential_id.len() > 64
        || !credential_id
            .chars()
            .all(|c| c.is_ascii_hexdigit() || c == '-')
    {
        return Err("NETWORK_FABRIC_SWITCH_MANAGEMENT_CREDENTIAL_REF_INVALID".into());
    }
    let Some(secret) = state.config.platform_secret_key.as_deref() else {
        return Err("PLATFORM_SECRET_KEY_UNAVAILABLE".into());
    };
    let sealed: String = sqlx::query_scalar(
        "SELECT sealed_value FROM core_agentplugincredential \\
         WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?",
    )
    .bind(credential_id)
    .bind(tenant_id)
    .fetch_optional(pool)
    .await
    .map_err(|_| "NETWORK_FABRIC_SWITCH_CREDENTIAL_LOOKUP_FAILED".to_string())?
    .ok_or_else(|| "NETWORK_FABRIC_SWITCH_CREDENTIAL_UNAVAILABLE".to_string())?;
    let password =
        crate::plugin_studio_api::open_scope(secret, "network-fabric-switch-credential", &sealed)
            .ok_or_else(|| "NETWORK_FABRIC_SWITCH_CREDENTIAL_INVALID".to_string())?;
    management.insert("password".to_string(), json!(password));
    Ok(())
}

async fn inject_switch_credential(
    state: &AppState,
    pool: &sqlx::AnyPool,
    tenant_id: &str,
    payload_text: &str,
) -> Result<String, String> {
    let mut payload: Value = serde_json::from_str(payload_text).unwrap_or_else(|_| json!({}));
    let Some(switch) = payload
        .get_mut("network_fabric")
        .and_then(|fabric| fabric.get_mut("spec"))
        .and_then(|spec| spec.get_mut("switch_bgp"))
        .and_then(Value::as_object_mut)
    else {
        return Ok(payload_text.to_string());
    };
    if let Some(management) = switch.get_mut("management").and_then(Value::as_object_mut) {
        inject_one_switch_credential(state, pool, tenant_id, management).await?;
    }
    if let Some(devices) = switch.get_mut("devices").and_then(Value::as_array_mut) {
        for device in devices {
            if let Some(management) = device
                .get_mut("management")
                .and_then(Value::as_object_mut)
            {
                inject_one_switch_credential(state, pool, tenant_id, management).await?;
            }
        }
    }
    Ok(serde_json::to_string(&payload).unwrap_or_else(|_| payload_text.to_string()))
}

pub async fn poll_commands(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let node = match authenticate_node(pool, &headers, payload.get("node_id")).await {
        Ok(node) => node,
        Err(response) => return response,
    };
    let node_type = match node.node_type.as_str() {
        "eph_node" => "eph_node",
        "local_runner" => "local_runner",
        _ => "target_cluster",
    };
    let allowed: &[&str] = match node_type {
        "eph_node" => EPH_COMMANDS,
        "local_runner" => LOCAL_COMMANDS,
        _ => TARGET_COMMANDS,
    };
    // An agent that declared capabilities gets only work it can actually
    // execute. An empty declaration keeps the historical role-wide surface
    // for already deployed agents; skipping leaves the command queued for a
    // capable agent instead of consuming it with a guaranteed failure.
    let declared: Vec<String> = node
        .capabilities
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let now = timestamp();
    let postgres = is_postgres(&state);
    let lease_time = if postgres {
        "to_char(lease_expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')"
    } else {
        "strftime('%Y-%m-%d %H:%M:%S', lease_expires_at)"
    };
    let approval_time = if postgres {
        "to_char(approved_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')"
    } else {
        "strftime('%Y-%m-%d %H:%M:%S', approved_at)"
    };
    let lease_compare = if postgres {
        "CAST(? AS timestamp)"
    } else {
        "?"
    };
    let select = format!(
        "SELECT CAST(id AS TEXT) AS id, command_type, CAST(payload AS TEXT) AS payload_text, \
         CAST(attempts AS INTEGER) AS attempts, CAST(max_attempts AS INTEGER) AS max_attempts, \
         status, approved_plan_hash, {approval_time} AS approved_text, {lease_time} AS lease_text, \
         CAST(deployment_id AS TEXT) AS deployment_id \
         FROM core_agentcommand WHERE CAST(node_id AS TEXT) = ? \
         AND (status = 'queued' OR (status = 'running' AND lease_expires_at < {lease_compare})) \
         ORDER BY created_at, CAST(id AS TEXT) LIMIT 20"
    );
    let rows = match sqlx::query(sqlx::AssertSqlSafe((select).to_string()))
        .bind(&node.id)
        .bind(&now)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(value) => return database_error(value.to_string()),
    };
    let mut chosen: Option<sqlx::any::AnyRow> = None;
    for row in &rows {
        let command_type: String = row.try_get("command_type").unwrap_or_default();
        if !allowed.contains(&command_type.as_str()) {
            let _ = fail_command(
                pool,
                row,
                "COMMAND_NOT_ALLOWED_FOR_AGENT_ROLE",
                &now,
                &state,
            )
            .await;
            continue;
        }
        if !declared.is_empty() && !declares_command(&declared, &command_type) {
            continue;
        }
        let status: String = row.try_get("status").unwrap_or_default();
        let attempts: i64 = row.try_get("attempts").unwrap_or(0);
        let max_attempts: i64 = row.try_get("max_attempts").unwrap_or(3);
        let expired_running = status == "running";
        if attempts >= max_attempts
            || (expired_running && MUTATING_COMMANDS.contains(&command_type.as_str()))
        {
            let _ = fail_command(pool, row, "LEASE_EXPIRED", &now, &state).await;
            continue;
        }
        if approval_required(&command_type) {
            let approved: Option<String> = row.try_get("approved_text").ok().flatten();
            let approved_hash: String = row.try_get("approved_plan_hash").unwrap_or_default();
            let cutoff_text = cutoff(15);
            if approved.is_none()
                || approved
                    .as_deref()
                    .is_some_and(|value| value < cutoff_text.as_str())
            {
                let _ = fail_command(pool, row, "APPROVAL_EXPIRED", &now, &state).await;
                continue;
            }
            let payload_text: String = row
                .try_get("payload_text")
                .unwrap_or_else(|_| "{}".to_string());
            let payload_value: Value =
                serde_json::from_str(&payload_text).unwrap_or_else(|_| json!({}));
            if approved_hash.is_empty()
                || approved_hash != payload_hash(&command_type, &payload_value)
            {
                let _ = fail_command(pool, row, "APPROVAL_HASH_MISMATCH", &now, &state).await;
                continue;
            }
        }
        chosen = Some(row.clone());
        break;
    }
    let Some(row) = chosen else {
        return Json(json!({"command": null})).into_response();
    };
    let command_id: String = row.try_get("id").unwrap_or_default();
    let command_type: String = row.try_get("command_type").unwrap_or_default();
    let payload_text: String = row
        .try_get("payload_text")
        .unwrap_or_else(|_| "{}".to_string());
    let attempts: i64 = row.try_get("attempts").unwrap_or(0);
    let deployment_id: Option<String> = row.try_get("deployment_id").ok().flatten();
    // The payload frozen at enqueue cannot know about a rollback created later,
    // so a backup recomputes its protect set from live command state here.
    let mut payload_text = if matches!(
        command_type.as_str(),
        "cluster.kubernetes.backup.run" | "cluster.kubernetes.backup.status"
    ) {
        match deployment_id.as_deref() {
            Some(deployment_id) if !deployment_id.is_empty() => {
                let payload: Value =
                    serde_json::from_str(&payload_text).unwrap_or_else(|_| json!({}));
                match crate::backup_queue::refresh_command_protect(
                    pool,
                    &command_id,
                    &payload,
                    deployment_id,
                )
                .await
                {
                    Ok(value) => serde_json::to_string(&value).unwrap_or(payload_text),
                    Err(error) => return database_error(error),
                }
            }
            _ => payload_text,
        }
    } else {
        payload_text
    };
    // A bundle URL minted at enqueue can expire while the command waits for a
    // second-administrator approval. Reissue a short-lived ticket at claim time
    // from the immutable bundle id, leaving the approved plan hash untouched.
    if command_type.contains(".node_files.") && !command_type.ends_with(".diagnose") {
        let mut delivered_payload: Value =
            serde_json::from_str(&payload_text).unwrap_or_else(|_| json!({}));
        if let Some(bundle_id) = node_files_bundle_id(&delivered_payload) {
            let exists = sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM core_nodebundle WHERE CAST(id AS TEXT) = ? \
                 AND CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ?",
            )
            .bind(&bundle_id)
            .bind(&node.tenant_id)
            .bind(&node.project_id)
            .fetch_one(pool)
            .await;
            match exists {
                Ok(count) if count > 0 => {}
                Ok(_) => {
                    let _ =
                        fail_command(pool, &row, "NODE_FILES_BUNDLE_MISSING", &now, &state).await;
                    return Json(json!({"command": null})).into_response();
                }
                Err(error) => return database_error(error.to_string()),
            }
            // Node-files are installed in the node OS image under /node_files,
            // exactly like kubeadm and kubelet. The control plane only names the
            // reviewed digest; it never hands the host a download URL.
            delivered_payload["bundle_id"] = json!(bundle_id);
            delivered_payload
                .as_object_mut()
                .map(|payload| payload.remove("bundle_url"));
            payload_text = serde_json::to_string(&delivered_payload).unwrap_or(payload_text);
        }
    }
    if command_type.starts_with("target.network.fabric.switch.") {
        match inject_switch_credential(&state, pool, &node.tenant_id, &payload_text).await {
            Ok(value) => payload_text = value,
            Err(code) => {
                let _ = fail_command(pool, &row, &code, &now, &state).await;
                return Json(json!({"command": null})).into_response();
            }
        }
    }
    let lease = uuid::Uuid::new_v4().simple().to_string();
    let expires_expr = sql_expression_after(&state, 90);
    let started_expr = if postgres {
        "COALESCE(started_at, NOW())".to_string()
    } else {
        format!("COALESCE(started_at, '{now}')")
    };
    let lease_compare = if postgres {
        "CAST(? AS timestamp)"
    } else {
        "?"
    };
    let update = format!(
        "UPDATE core_agentcommand SET status = 'running', attempts = ?, lease_token = ?, \
         lease_expires_at = {expires_expr}, started_at = {started_expr}, updated_at = {now_expr} \
         WHERE CAST(id AS TEXT) = ? AND attempts = ? \
         AND (status = 'queued' OR (status = 'running' AND lease_expires_at < {lease_compare}))",
        now_expr = if postgres {
            "NOW()".to_string()
        } else {
            format!("'{now}'")
        }
    );
    let claimed = match sqlx::query(sqlx::AssertSqlSafe((update).to_string()))
        .bind(attempts + 1)
        .bind(&lease)
        .bind(&command_id)
        .bind(attempts)
        .bind(&now)
        .execute(pool)
        .await
    {
        Ok(result) => result.rows_affected() == 1,
        Err(value) => return database_error(value.to_string()),
    };
    if !claimed {
        // Another Agent won the same queued row, renewed the lease, or the
        // command reached a terminal state between the SELECT and this UPDATE.
        return Json(json!({"command": null})).into_response();
    }
    Json(json!({"command": {
        "id": command_id,
        "command_type": command_type,
        "payload": serde_json::from_str::<Value>(&payload_text).unwrap_or_else(|_| json!({})),
        "attempt": attempts + 1,
        "lease_token": lease,
        "lease_expires_at": expires_text(&state, &now),
        "deployment_id": deployment_id,
    }}))
    .into_response()
}

async fn fail_command(
    pool: &sqlx::AnyPool,
    row: &sqlx::any::AnyRow,
    code: &str,
    now: &str,
    state: &AppState,
) -> Result<(), sqlx::Error> {
    let id: String = row.try_get("id").unwrap_or_default();
    let error = json!({"code": code, "retryable": false}).to_string();
    let now_expr = if is_postgres(state) {
        "NOW()".to_string()
    } else {
        format!("'{now}'")
    };
    let lease_compare = if is_postgres(state) {
        "CAST(? AS timestamp)"
    } else {
        "?"
    };
    let sql = format!(
        "UPDATE core_agentcommand SET status = 'failed', error = ?, finished_at = {now_expr}, \
         lease_token = NULL, lease_expires_at = NULL, updated_at = {now_expr} \
         WHERE CAST(id AS TEXT) = ? \
         AND (status = 'queued' OR (status = 'running' AND lease_expires_at < {lease_compare}))"
    );
    sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(error)
        .bind(id)
        .bind(now)
        .execute(pool)
        .await?;
    Ok(())
}

fn cutoff(minutes: i64) -> String {
    (Utc::now() - Duration::minutes(minutes))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

pub(crate) fn payload_hash(command_type: &str, payload: &Value) -> String {
    let document = json!({"command_type": command_type, "payload": payload});
    let canonical = serde_json::to_string(&document).unwrap_or_else(|_| "{}".to_string());
    hex::encode(Sha256::digest(canonical.as_bytes()))
}

pub async fn approve_command(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(command_id): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let user = match crate::billing_api::require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let row = match sqlx::query(
        "SELECT CAST(id AS TEXT) AS id, CAST(node_id AS TEXT) AS node_id, command_type, \
         CAST(payload AS TEXT) AS payload_text, status, plan_hash, CAST(attempts AS INTEGER) AS attempts, \
         CAST(result AS TEXT) AS result_text, CAST(error AS TEXT) AS error_text, \
         CAST(requested_by_id AS BIGINT) AS requested_by, CAST(tenant_id AS TEXT) AS tenant_id, \
         CAST(project_id AS TEXT) AS project_id, CAST(deployment_id AS TEXT) AS deployment_id \
         FROM core_agentcommand WHERE CAST(id AS TEXT) = ? LIMIT 1",
    )
    .bind(&command_id)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return approval_error("Agent command not found.", 404),
        Err(error) => return database_error(error.to_string()),
    };
    let tenant_id: String = row.try_get("tenant_id").unwrap_or_default();
    if !crate::billing_api::tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return approval_error("Agent command not found.", 404);
    }
    match crate::billing_api::tenant_admin(pool, &tenant_id, user.id).await {
        Ok(true) => {}
        Ok(false) => {
            return approval_error(
                "Tenant owner or admin role is required to approve provisioning.",
                403,
            )
        }
        Err(error) => return database_error(error.to_string()),
    }
    let requested_by: Option<i64> = row.try_get("requested_by").ok();
    if requested_by == Some(user.id) {
        return approval_error("A different administrator must approve this command.", 403);
    }
    let status: String = row.try_get("status").unwrap_or_default();
    if status != "waiting_approval" {
        return approval_error("Command is not waiting for approval.", 409);
    }
    let command_type: String = row.try_get("command_type").unwrap_or_default();
    let payload_text: String = row
        .try_get("payload_text")
        .unwrap_or_else(|_| "{}".to_string());
    let payload_value: Value = serde_json::from_str(&payload_text).unwrap_or_else(|_| json!({}));
    let current_hash = payload_hash(&command_type, &payload_value);
    let stored_hash: Option<String> = row.try_get("plan_hash").ok().flatten();
    let supplied = payload
        .get("plan_hash")
        .and_then(Value::as_str)
        .unwrap_or("");
    if supplied != current_hash || stored_hash.as_deref() != Some(current_hash.as_str()) {
        return approval_error(
            "Approval plan hash does not match the immutable command payload.",
            409,
        );
    }
    let now = timestamp();
    let now_expr = if is_postgres(&state) {
        "NOW()".to_string()
    } else {
        format!("'{now}'")
    };
    let sql = format!(
        "UPDATE core_agentcommand SET status = 'queued', approved_plan_hash = ?, approved_by_id = ?, \
         approved_at = {now_expr}, updated_at = {now_expr} WHERE CAST(id AS TEXT) = ? AND status = 'waiting_approval'"
    );
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&current_hash)
        .bind(user.id)
        .bind(&command_id)
        .execute(pool)
        .await
    {
        return database_error(error.to_string());
    }
    let metadata = json!({"command_type": command_type, "plan_hash": current_hash});
    let project_id: Option<String> = row
        .try_get("project_id")
        .ok()
        .flatten()
        .filter(|value: &String| !value.is_empty());
    if let Err(error) = crate::audit::record_event(
        pool,
        state.config.database_url.as_deref().unwrap_or(""),
        crate::audit::AuditEvent {
            tenant_id: Some(tenant_id.as_str()),
            project_id: project_id.as_deref(),
            event_type: "agent.command.approved",
            resource_type: "agent_command",
            resource_id: command_id.as_str(),
            outcome: "success",
            actor_id: Some(user.id),
            request_id: "",
            remote_addr: None,
            user_agent: "",
            metadata,
        },
    )
    .await
    {
        return database_error(error.to_string());
    }
    if let Some(requester) = requested_by {
        if let Err(error) = crate::inbox_api::record(
            pool,
            crate::inbox_api::Notice {
                tenant_id: &tenant_id,
                project_id: project_id.as_deref(),
                user_id: requester,
                kind: "agent.command.approved",
                title: "Command approved",
                body: &command_type,
                link: "/management?tab=governance",
            },
        )
        .await
        {
            tracing::warn!(%error, requester, "command approval result notification failed");
        }
    }
    let attempts: i64 = row.try_get("attempts").unwrap_or(0);
    Json(json!({
        "id": command_id,
        "node_id": row.try_get::<String, _>("node_id").unwrap_or_default(),
        "deployment_id": row.try_get::<Option<String>, _>("deployment_id").ok().flatten(),
        "command_type": command_type,
        "payload": payload_value,
        "status": "queued",
        "plan_hash": current_hash,
        "approved_at": now,
        "attempts": attempts,
        "result": serde_json::from_str::<Value>(&row.try_get::<Option<String>, _>("result_text").ok().flatten().unwrap_or_default()).ok(),
        "error": serde_json::from_str::<Value>(&row.try_get::<Option<String>, _>("error_text").ok().flatten().unwrap_or_default()).ok(),
        "created_at": null,
        "started_at": null,
        "finished_at": null,
    }))
    .into_response()
}

fn approval_error(message: &str, status: u16) -> Response {
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST),
        Json(json!({"detail": message})),
    )
        .into_response()
}

pub async fn list_node_commands(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
) -> Response {
    let user = match crate::billing_api::require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let node = match sqlx::query(
        "SELECT CAST(tenant_id AS TEXT) AS tenant_id, CAST(project_id AS TEXT) AS project_id \
         FROM core_agentnode WHERE CAST(id AS TEXT) = ? LIMIT 1",
    )
    .bind(&node_id)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return approval_error("Agent node not found.", 404),
        Err(error) => return database_error(error.to_string()),
    };
    let tenant_id: String = node.try_get("tenant_id").unwrap_or_default();
    let project_id: String = node.try_get("project_id").unwrap_or_default();
    if !crate::billing_api::tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return approval_error("Agent node not found.", 404);
    }
    let project_editor = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM core_projectmembership WHERE CAST(project_id AS TEXT) = ? \
         AND user_id = ? AND role IN ('admin', 'editor')",
    )
    .bind(&project_id)
    .bind(user.id)
    .fetch_one(pool)
    .await
    .unwrap_or(0)
        > 0;
    let tenant_admin = crate::billing_api::tenant_admin(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false);
    if !project_editor && !tenant_admin {
        return approval_error("Project membership required.", 403);
    }
    let ts = |column: &str| {
        if is_postgres(&state) {
            format!("to_char({column} AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS') AS {column}")
        } else {
            format!("strftime('%Y-%m-%d %H:%M:%S', {column}) AS {column}")
        }
    };
    let columns = [
        ts("created_at"),
        ts("started_at"),
        ts("finished_at"),
        ts("approved_at"),
    ]
    .join(", ");
    let select = format!(
        "SELECT CAST(id AS TEXT) AS id, CAST(node_id AS TEXT) AS node_id, \
         CAST(deployment_id AS TEXT) AS deployment_id, command_type, CAST(payload AS TEXT) AS payload_text, \
         status, plan_hash, CAST(attempts AS INTEGER) AS attempts, CAST(result AS TEXT) AS result_text, \
         CAST(error AS TEXT) AS error_text, {columns} \
         FROM core_agentcommand WHERE CAST(node_id AS TEXT) = ? ORDER BY created_at DESC LIMIT 100"
    );
    let rows = match sqlx::query(sqlx::AssertSqlSafe((select).to_string()))
        .bind(&node_id)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(error) => return database_error(error.to_string()),
    };
    let results: Vec<Value> = rows.iter().map(command_json).collect();
    Json(json!({"count": results.len(), "results": results})).into_response()
}

pub async fn cancel_command(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(command_id): Path<String>,
) -> Response {
    let user = match crate::billing_api::require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let row = match sqlx::query(
        "SELECT CAST(node_id AS TEXT) AS node_id, CAST(tenant_id AS TEXT) AS tenant_id, \
         CAST(project_id AS TEXT) AS project_id, command_type, status \
         FROM core_agentcommand WHERE CAST(id AS TEXT) = ? LIMIT 1",
    )
    .bind(&command_id)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return error(StatusCode::NOT_FOUND, "Command not found."),
        Err(error) => return database_error(error.to_string()),
    };
    let tenant_id: String = row.try_get("tenant_id").unwrap_or_default();
    let project_id: String = row.try_get("project_id").unwrap_or_default();
    let command_type: String = row.try_get("command_type").unwrap_or_default();
    let status: String = row.try_get("status").unwrap_or_default();
    if !crate::billing_api::tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return error(StatusCode::NOT_FOUND, "Command not found.");
    }
    let project_editor = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM core_projectmembership WHERE CAST(project_id AS TEXT) = ? \
         AND user_id = ? AND role IN ('admin', 'editor')",
    )
    .bind(&project_id)
    .bind(user.id)
    .fetch_one(pool)
    .await
    .unwrap_or(0)
        > 0;
    let tenant_admin = crate::billing_api::tenant_admin(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false);
    if !project_editor && !tenant_admin {
        return error(StatusCode::FORBIDDEN, "Project editor permission required.");
    }
    if !matches!(status.as_str(), "queued" | "waiting_approval") {
        return if status == "running" {
            error(
                StatusCode::CONFLICT,
                "Running commands cannot be cancelled; revoke the node to stop it.",
            )
        } else {
            error(StatusCode::CONFLICT, "Command is already finished.")
        };
    }
    let now = timestamp();
    let result = sqlx::query(
        "UPDATE core_agentcommand SET status = 'cancelled', finished_at = ?, \
         error = ?, updated_at = ? WHERE CAST(id AS TEXT) = ? AND status IN ('queued', 'waiting_approval')",
    )
    .bind(&now)
    .bind(json!({"code": "COMMAND_CANCELLED", "message": "Cancelled by an operator."}).to_string())
    .bind(&now)
    .bind(&command_id)
    .execute(pool)
    .await;
    match result {
        Ok(outcome) if outcome.rows_affected() == 0 => error(
            StatusCode::CONFLICT,
            "Command changed state before cancellation.",
        ),
        Ok(_) => {
            let metadata = json!({"command_type": command_type, "previous_status": status});
            let _ = crate::audit::record_event(
                pool,
                state.config.database_url.as_deref().unwrap_or(""),
                crate::audit::AuditEvent {
                    tenant_id: Some(tenant_id.as_str()),
                    project_id: Some(project_id.as_str()),
                    event_type: "agent.command.cancelled",
                    resource_type: "agent_command",
                    resource_id: command_id.as_str(),
                    outcome: "success",
                    actor_id: Some(user.id),
                    request_id: "",
                    remote_addr: None,
                    user_agent: "",
                    metadata,
                },
            )
            .await;
            Json(json!({"id": command_id, "status": "cancelled", "finished_at": now}))
                .into_response()
        }
        Err(error) => database_error(error.to_string()),
    }
}

fn command_json(row: &sqlx::any::AnyRow) -> Value {
    json!({
        "id": row.try_get::<String, _>("id").unwrap_or_default(),
        "node_id": row.try_get::<String, _>("node_id").unwrap_or_default(),
        "deployment_id": row.try_get::<Option<String>, _>("deployment_id").ok().flatten(),
        "command_type": row.try_get::<String, _>("command_type").unwrap_or_default(),
        "payload": row
            .try_get::<String, _>("payload_text")
            .ok()
            .and_then(|value| serde_json::from_str::<Value>(&value).ok())
            .unwrap_or_else(|| json!({})),
        "status": row.try_get::<String, _>("status").unwrap_or_default(),
        "plan_hash": row.try_get::<Option<String>, _>("plan_hash").ok().flatten(),
        "requested_by_id": row.try_get::<Option<i64>, _>("requested_by").ok().flatten(),
        "approved_at": timestamp_value(row, "approved_at"),
        "attempts": row.try_get::<i64, _>("attempts").unwrap_or(0),
        "result": parse_optional_json(row, "result_text"),
        "error": parse_optional_json(row, "error_text"),
        "created_at": timestamp_value(row, "created_at"),
        "started_at": timestamp_value(row, "started_at"),
        "finished_at": timestamp_value(row, "finished_at"),
    })
}

fn parse_optional_json(row: &sqlx::any::AnyRow, column: &str) -> Value {
    let text: Option<String> = row.try_get(column).ok().flatten();
    text.and_then(|value| serde_json::from_str::<Value>(&value).ok())
        .unwrap_or(Value::Null)
}

fn timestamp_value(row: &sqlx::any::AnyRow, column: &str) -> Value {
    let text: Option<String> = row.try_get(column).ok().flatten();
    text.map(|value| json!(value)).unwrap_or(Value::Null)
}

const FORBIDDEN_PAYLOAD_KEYS: &[&str] = &[
    "shell",
    "command",
    "script",
    "raw_manifest",
    "manifest",
    "kubeconfig",
    "password",
    "secret",
    "token",
    "private_key",
];

const TARGET_ONLY_COMMANDS: &[&str] = &[
    "cluster.kubernetes.version.upgrade",
    "cluster.scale",
    "cluster.kubernetes.version.rollback",
    "cluster.worker.repair",
    "target.network.upgrade",
    "target.network.rollback",
    "target.network.revisions",
];

fn payload_has_forbidden_key(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(key, child)| {
            FORBIDDEN_PAYLOAD_KEYS.contains(&key.to_lowercase().as_str())
                || payload_has_forbidden_key(child)
        }),
        Value::Array(items) => items.iter().any(payload_has_forbidden_key),
        _ => false,
    }
}

fn validate_command_payload(payload: &Value) -> Option<&'static str> {
    if !payload.is_object() {
        return Some("payload must be a JSON object.");
    }
    if serde_json::to_vec(payload)
        .map(|bytes| bytes.len())
        .unwrap_or(usize::MAX)
        > 65536
    {
        return Some("payload must not exceed 64 KiB.");
    }
    if payload_has_forbidden_key(payload) {
        return Some("Payload contains a forbidden executable or credential field.");
    }
    None
}

pub async fn create_node_command(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let user = match crate::billing_api::require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !payload.is_object() {
        return error(
            StatusCode::BAD_REQUEST,
            "Request body must be a JSON object.",
        );
    }
    let node = match sqlx::query(
        "SELECT CAST(tenant_id AS TEXT) AS tenant_id, CAST(project_id AS TEXT) AS project_id, \
         node_type, cluster_name, status, CAST(node_bundle_digests AS TEXT) AS bundle_digests_text \
         FROM core_agentnode WHERE CAST(id AS TEXT) = ? LIMIT 1",
    )
    .bind(&node_id)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return error(StatusCode::NOT_FOUND, "Agent node not found."),
        Err(error) => return database_error(error.to_string()),
    };
    let tenant_id: String = node.try_get("tenant_id").unwrap_or_default();
    let project_id: String = node.try_get("project_id").unwrap_or_default();
    let node_type: String = node.try_get("node_type").unwrap_or_default();
    let cluster_name: String = node.try_get("cluster_name").unwrap_or_default();
    let status: String = node.try_get("status").unwrap_or_default();
    let installed_digests: Vec<String> = node
        .try_get::<Option<String>, _>("bundle_digests_text")
        .ok()
        .flatten()
        .and_then(|value| serde_json::from_str::<Vec<String>>(&value).ok())
        .unwrap_or_default();
    if !crate::billing_api::tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return error(StatusCode::NOT_FOUND, "Agent node not found.");
    }
    if status == "revoked" {
        return error(StatusCode::CONFLICT, "Agent node has been revoked.");
    }
    let project_editor = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM core_projectmembership WHERE CAST(project_id AS TEXT) = ? \
         AND user_id = ? AND role IN ('admin', 'editor')",
    )
    .bind(&project_id)
    .bind(user.id)
    .fetch_one(pool)
    .await
    .unwrap_or(0)
        > 0;
    let tenant_admin = crate::billing_api::tenant_admin(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false);
    if !project_editor && !tenant_admin {
        return error(StatusCode::FORBIDDEN, "Project editor permission required.");
    }
    let command_type = payload
        .get("command_type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let allowed: &[&str] = if node_type == "eph_node" {
        EPH_COMMANDS
    } else if node_type == "local_runner" {
        LOCAL_COMMANDS
    } else {
        TARGET_COMMANDS
    };
    if !allowed.contains(&command_type.as_str()) {
        return error(
            StatusCode::BAD_REQUEST,
            "Command is not allowed for this agent type.",
        );
    }
    if TARGET_ONLY_COMMANDS.contains(&command_type.as_str()) && node_type != "target_cluster" {
        return error(
            StatusCode::BAD_REQUEST,
            "This command requires a Target Cluster Agent.",
        );
    }
    let mut command_payload = payload.get("payload").cloned().unwrap_or_else(|| json!({}));
    if let Some(message) = validate_command_payload(&command_payload) {
        return error(StatusCode::BAD_REQUEST, message);
    }
    if command_type.contains(".node_files.") {
        if let Some(digest) = command_payload
            .get("bundle_sha256")
            .and_then(Value::as_str)
            .map(|value| value.to_ascii_lowercase())
        {
            if !installed_digests.is_empty() && !installed_digests.contains(&digest) {
                return error(
                    StatusCode::CONFLICT,
                    "NODE_BUNDLE_NOT_INSTALLED_ON_HOST: the node image does not contain this bundle digest.",
                );
            }
        }
    }
    let deployment = if node_type == "target_cluster" && !cluster_name.is_empty() {
        sqlx::query(
            "SELECT CAST(id AS TEXT) AS id, CAST(spec AS TEXT) AS spec FROM core_clusterdeployment \
             WHERE CAST(project_id AS TEXT) = ? AND cluster_name = ? AND status = 'succeeded' \
             ORDER BY updated_at DESC LIMIT 1",
        )
        .bind(&project_id)
        .bind(&cluster_name)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
    } else {
        None
    };
    // The upgrade snapshot must be written under the directory retention prunes.
    if command_type == "cluster.kubernetes.version.upgrade"
        && command_payload
            .get("snapshot_directory")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .is_empty()
    {
        if let Some(directory) = deployment
            .as_ref()
            .and_then(|row| row.try_get::<String, _>("spec").ok())
            .and_then(|spec| serde_json::from_str::<Value>(&spec).ok())
            .and_then(|spec| {
                spec.get("kubernetes")
                    .and_then(|kubernetes| kubernetes.get("directory"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .map(str::to_string)
            })
            .filter(|directory| !directory.is_empty())
        {
            command_payload["snapshot_directory"] = json!(directory);
        }
    }
    let command_payload =
        match crate::command_contracts::validate(&command_type, &command_payload, &cluster_name) {
            Ok(value) => value,
            Err(contract) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": {
                            "code": contract.code,
                            "detail": contract.detail,
                        }
                    })),
                )
                    .into_response()
            }
        };
    let idempotency_key = headers
        .get("Idempotency-Key")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    if idempotency_key.is_empty() || idempotency_key.len() > 128 {
        return error(
            StatusCode::BAD_REQUEST,
            "A valid Idempotency-Key header is required.",
        );
    }
    let plan_hash = payload_hash(&command_type, &command_payload);
    let initial_status = if approval_required(&command_type) {
        "waiting_approval"
    } else {
        "queued"
    };
    let deployment_id: Option<String> = deployment
        .as_ref()
        .and_then(|row| row.try_get::<String, _>("id").ok());
    let existing = sqlx::query(
        "SELECT CAST(id AS TEXT) AS id, CAST(node_id AS TEXT) AS node_id, command_type, \
         CAST(payload AS TEXT) AS payload_text FROM core_agentcommand \
         WHERE CAST(tenant_id AS TEXT) = ? AND idempotency_key = ? LIMIT 1",
    )
    .bind(&tenant_id)
    .bind(&idempotency_key)
    .fetch_optional(pool)
    .await;
    let existing = match existing {
        Ok(row) => row,
        Err(error) => return database_error(error.to_string()),
    };
    let had_existing = existing.is_some();
    let command_id = if let Some(row) = existing {
        let stored_node: String = row.try_get("node_id").unwrap_or_default();
        let stored_type: String = row.try_get("command_type").unwrap_or_default();
        let stored_payload: Value = row
            .try_get::<String, _>("payload_text")
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_else(|| json!({}));
        if stored_node != node_id
            || stored_type != command_type
            || stored_payload != command_payload
        {
            return error(
                StatusCode::CONFLICT,
                "Idempotency-Key was used for a different command.",
            );
        }
        row.try_get::<String, _>("id").unwrap_or_default()
    } else {
        let command_id = uuid::Uuid::new_v4().simple().to_string();
        let insert = "INSERT INTO core_agentcommand (id, command_type, payload, status, idempotency_key, \
                      plan_hash, approved_plan_hash, attempts, max_attempts, created_at, updated_at, node_id, \
                      tenant_id, project_id, requested_by_id, deployment_id) \
                      VALUES (?, ?, ?, ?, ?, ?, '', 0, 3, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, ?, ?, ?, ?, ?)";
        if let Err(error) = sqlx::query(insert)
            .bind(&command_id)
            .bind(&command_type)
            .bind(serde_json::to_string(&command_payload).unwrap_or_else(|_| "{}".into()))
            .bind(initial_status)
            .bind(&idempotency_key)
            .bind(&plan_hash)
            .bind(&node_id)
            .bind(&tenant_id)
            .bind(&project_id)
            .bind(user.id)
            .bind(&deployment_id)
            .execute(pool)
            .await
        {
            return database_error(error.to_string());
        }
        if let Err(error) = crate::audit::record_event(
            pool,
            state.config.database_url.as_deref().unwrap_or(""),
            crate::audit::AuditEvent {
                tenant_id: Some(tenant_id.as_str()),
                project_id: Some(project_id.as_str()),
                event_type: if initial_status == "waiting_approval" {
                    "agent.command.approval_requested"
                } else {
                    "agent.command.queued"
                },
                resource_type: "agent_command",
                resource_id: command_id.as_str(),
                outcome: "success",
                actor_id: Some(user.id),
                request_id: "",
                remote_addr: None,
                user_agent: "",
                metadata: json!({
                    "command_type": command_type,
                    "status": initial_status,
                    "plan_hash": plan_hash,
                }),
            },
        )
        .await
        {
            return database_error(error);
        }
        if initial_status == "waiting_approval" {
            notify_command_approvers(pool, &tenant_id, &project_id, &command_type, user.id).await;
        }
        command_id
    };
    let created = !had_existing;
    let ts = |column: &str| {
        if is_postgres(&state) {
            format!("to_char({column} AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS') AS {column}")
        } else {
            format!("strftime('%Y-%m-%d %H:%M:%S', {column}) AS {column}")
        }
    };
    let columns = [
        ts("created_at"),
        ts("started_at"),
        ts("finished_at"),
        ts("approved_at"),
    ]
    .join(", ");
    let select = format!(
        "SELECT CAST(id AS TEXT) AS id, CAST(node_id AS TEXT) AS node_id, \
         CAST(deployment_id AS TEXT) AS deployment_id, command_type, CAST(payload AS TEXT) AS payload_text, \
         status, plan_hash, CAST(attempts AS INTEGER) AS attempts, CAST(result AS TEXT) AS result_text, \
         CAST(error AS TEXT) AS error_text, {columns} FROM core_agentcommand WHERE CAST(id AS TEXT) = ? \
         LIMIT 1"
    );
    let row = match sqlx::query(sqlx::AssertSqlSafe((select).to_string()))
        .bind(&command_id)
        .fetch_one(pool)
        .await
    {
        Ok(row) => row,
        Err(error) => return database_error(error.to_string()),
    };
    (
        if created {
            StatusCode::ACCEPTED
        } else {
            StatusCode::OK
        },
        Json(command_json(&row)),
    )
        .into_response()
}

pub async fn list_agent_nodes(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
) -> Response {
    let user = match crate::billing_api::require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if let Err(response) = tenant_project_scope(pool, &tenant_id, &project_id, user.id).await {
        return response;
    }
    let cutoff = (Utc::now() - Duration::seconds(60))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let update = format!(
        "UPDATE core_agentnode SET status = 'offline' WHERE CAST(tenant_id AS TEXT) = ? \
         AND CAST(project_id AS TEXT) = ? AND status = 'online' AND last_seen_at < '{cutoff}'"
    );
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe((update).to_string()))
        .bind(&tenant_id)
        .bind(&project_id)
        .execute(pool)
        .await
    {
        return database_error(error.to_string());
    }
    match load_nodes(&state, pool, &tenant_id, &project_id).await {
        Ok(results) => Json(json!({"count": results.len(), "results": results})).into_response(),
        Err(response) => response,
    }
}

pub async fn create_agent_node(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
    Json(payload): Json<Value>,
) -> Response {
    let user = match crate::billing_api::require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let admin = match crate::billing_api::tenant_admin(pool, &tenant_id, user.id).await {
        Ok(value) => value,
        Err(error) => return database_error(error.to_string()),
    };
    if let Err(response) = tenant_project_scope(pool, &tenant_id, &project_id, user.id).await {
        return response;
    }
    if !admin {
        return approval_error(
            "Tenant owner or admin role is required to enroll node agents.",
            403,
        );
    }
    let name = payload
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if name.is_empty() || name.chars().count() > 120 {
        return approval_error("name is required and must be at most 120 characters.", 400);
    }
    let node_type = payload
        .get("node_type")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !matches!(node_type, "eph_node" | "target_cluster" | "local_runner") {
        return approval_error(
            "node_type must be eph_node, target_cluster or local_runner.",
            400,
        );
    }
    let cluster_name = payload
        .get("cluster_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let capabilities = match payload.get("capabilities") {
        None => Vec::<String>::new(),
        Some(Value::Array(items)) if items.iter().all(Value::is_string) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Some(_) => return approval_error("capabilities must be a list of strings.", 400),
    };
    let labels = match payload.get("labels") {
        None => json!({}),
        Some(value @ Value::Object(_)) => value.clone(),
        Some(_) => return approval_error("labels must be a JSON object.", 400),
    };
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let credential_hash = hex::encode(Sha256::digest(token.as_bytes()));
    let node_id = uuid::Uuid::new_v4().simple().to_string();
    let now = timestamp();
    let now_expr = if is_postgres(&state) {
        "NOW()".to_string()
    } else {
        format!("'{now}'")
    };
    let sql = format!(
        "INSERT INTO core_agentnode (id, name, node_type, cluster_name, agent_version, capabilities, \
         labels, credential_hash, client_certificate_fingerprint, status, created_at, updated_at, \
         created_by_id, tenant_id, project_id) \
         VALUES (?, ?, ?, ?, '', ?, ?, ?, '', 'offline', {now_expr}, {now_expr}, ?, ?, ?)"
    );
    let result = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&node_id)
        .bind(&name)
        .bind(node_type)
        .bind(&cluster_name)
        .bind(json!(capabilities).to_string())
        .bind(labels.to_string())
        .bind(&credential_hash)
        .bind(user.id)
        .bind(&tenant_id)
        .bind(&project_id)
        .execute(pool)
        .await;
    if let Err(error) = result {
        let message = error.to_string();
        if message.contains("UNIQUE") || message.contains("unique") {
            return approval_error("A node with this name already exists in the project.", 409);
        }
        return database_error(message);
    }
    let metadata = json!({"node_type": node_type, "node_name": name});
    let _ = crate::audit::record_event(
        pool,
        state.config.database_url.as_deref().unwrap_or(""),
        crate::audit::AuditEvent {
            tenant_id: Some(tenant_id.as_str()),
            project_id: Some(project_id.as_str()),
            event_type: "agent.node.enrolled",
            resource_type: "agent_node",
            resource_id: node_id.as_str(),
            outcome: "success",
            actor_id: Some(user.id),
            request_id: "",
            remote_addr: None,
            user_agent: "",
            metadata,
        },
    )
    .await;
    let mut data = match load_nodes(&state, pool, &tenant_id, &project_id).await {
        Ok(results) => results
            .into_iter()
            .find(|value| value["id"] == node_id)
            .unwrap_or_else(|| json!({"id": node_id})),
        Err(_) => json!({"id": node_id}),
    };
    data["enrollment_token"] = json!(token);
    data["token_warning"] =
        json!("Store this token securely; it is shown only once. Use TLS for agent communication.");
    (StatusCode::CREATED, Json(data)).into_response()
}

pub(crate) async fn tenant_project_scope(
    pool: &sqlx::AnyPool,
    tenant_id: &str,
    project_id: &str,
    user_id: i64,
) -> Result<(), Response> {
    if !crate::billing_api::tenant_member(pool, tenant_id, user_id)
        .await
        .unwrap_or(false)
    {
        return Err(approval_error("Not found.", 404));
    }
    let project_in_tenant = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM core_project WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?",
    )
    .bind(project_id)
    .bind(tenant_id)
    .fetch_one(pool)
    .await
    .map_err(|error| database_error(error.to_string()))?;
    if project_in_tenant == 0 {
        return Err(approval_error("Not found.", 404));
    }
    let admin = crate::billing_api::tenant_admin(pool, tenant_id, user_id)
        .await
        .unwrap_or(false);
    if !admin {
        let member = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM core_projectmembership WHERE CAST(project_id AS TEXT) = ? AND user_id = ?",
        )
        .bind(project_id)
        .bind(user_id)
        .fetch_one(pool)
        .await
        .map_err(|error| database_error(error.to_string()))?;
        if member == 0 {
            return Err(approval_error("Not found.", 404));
        }
    }
    Ok(())
}

async fn load_nodes(
    state: &AppState,
    pool: &sqlx::AnyPool,
    tenant_id: &str,
    project_id: &str,
) -> Result<Vec<Value>, Response> {
    let ts = |column: &str| {
        if is_postgres(state) {
            format!("to_char({column} AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS') AS {column}")
        } else {
            format!("strftime('%Y-%m-%d %H:%M:%S', {column}) AS {column}")
        }
    };
    let columns = [
        ts("last_seen_at"),
        ts("created_at"),
        ts("client_certificate_bound_at"),
        ts("client_certificate_revoked_at"),
    ]
    .join(", ");
    let select = format!(
        "SELECT CAST(id AS TEXT) AS id, CAST(tenant_id AS TEXT) AS tenant_id, \
         CAST(project_id AS TEXT) AS project_id, name, node_type, cluster_name, agent_version, \
         CAST(capabilities AS TEXT) AS capabilities_text, CAST(node_bundle_digests AS TEXT) AS bundle_digests_text, \
         CAST(labels AS TEXT) AS labels_text, status, \
         client_certificate_fingerprint, last_seen_ip, {columns} \
         FROM core_agentnode WHERE CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ? \
         ORDER BY created_at DESC"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe((select).to_string()))
        .bind(tenant_id)
        .bind(project_id)
        .fetch_all(pool)
        .await
        .map_err(|error| database_error(error.to_string()))?;
    Ok(rows.iter().map(node_json).collect())
}

pub async fn list_project_os_images(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
) -> Response {
    let user = match crate::billing_api::require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if let Err(response) = tenant_project_scope(pool, &tenant_id, &project_id, user.id).await {
        return response;
    }
    let ts = if is_postgres(&state) {
        "to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS') AS created_at"
    } else {
        "strftime('%Y-%m-%d %H:%M:%S', created_at) AS created_at"
    };
    let sql = format!(
        "SELECT CAST(id AS TEXT) AS id, CAST(node_id AS TEXT) AS node_id, command_type,          CAST(payload AS TEXT) AS payload_text, CAST(result AS TEXT) AS result_text, {ts}          FROM core_agentcommand WHERE CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ?          AND command_type IN ('target.os_image.build', 'eph.os_image.build') AND status = 'succeeded'          ORDER BY created_at DESC, CAST(id AS TEXT) DESC LIMIT 200"
    );
    let rows = match sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(&tenant_id)
        .bind(&project_id)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(error) => return database_error(error.to_string()),
    };
    let mut results = Vec::new();
    for row in rows {
        let payload: Value = row
            .try_get::<Option<String>, _>("payload_text")
            .ok()
            .flatten()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(Value::Null);
        let result: Value = row
            .try_get::<Option<String>, _>("result_text")
            .ok()
            .flatten()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(Value::Null);
        let profile = payload
            .get("profile")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if profile != "target-node" {
            continue;
        }
        let image_url = payload
            .get("image_url")
            .and_then(Value::as_str)
            .or_else(|| result.get("image_url").and_then(Value::as_str))
            .unwrap_or("")
            .trim()
            .to_string();
        if image_url.is_empty() {
            continue;
        }
        let valid_url = url::Url::parse(&image_url).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
        });
        if !valid_url {
            continue;
        }
        let artifact = result.get("artifact").cloned().unwrap_or(Value::Null);
        results.push(json!({
            "command_id": row.try_get::<String, _>("id").unwrap_or_default(),
            "node_id": row.try_get::<String, _>("node_id").unwrap_or_default(),
            "command_type": row.try_get::<String, _>("command_type").unwrap_or_default(),
            "profile": profile,
            "image_url": image_url,
            "artifact": artifact,
            "manifest_path": result.get("manifest_path").cloned().unwrap_or(Value::Null),
            "created_at": row.try_get::<String, _>("created_at").unwrap_or_default(),
        }));
    }
    Json(json!({"count": results.len(), "results": results})).into_response()
}

pub async fn list_project_commands(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let user = match crate::billing_api::require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if let Err(response) = tenant_project_scope(pool, &tenant_id, &project_id, user.id).await {
        return response;
    }
    let limit = params
        .get("limit")
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(100);
    let offset = params
        .get("offset")
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    if !(1..=200).contains(&limit) || offset < 0 {
        return approval_error("limit must be 1-200 and offset must be non-negative.", 400);
    }
    let status = params.get("status").cloned().unwrap_or_default();
    if !status.is_empty()
        && !matches!(
            status.as_str(),
            "queued" | "waiting_approval" | "running" | "succeeded" | "failed" | "cancelled"
        )
    {
        return approval_error("Unknown command status.", 400);
    }
    let node_id = params.get("node_id").cloned().unwrap_or_default();
    let command_type = params.get("command_type").cloned().unwrap_or_default();
    let ts = |column: &str| {
        if is_postgres(&state) {
            format!("to_char({column} AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS') AS {column}")
        } else {
            format!("strftime('%Y-%m-%d %H:%M:%S', {column}) AS {column}")
        }
    };
    let columns = [
        ts("created_at"),
        ts("started_at"),
        ts("finished_at"),
        ts("approved_at"),
    ]
    .join(", ");
    let base = format!(
        "SELECT CAST(id AS TEXT) AS id, CAST(node_id AS TEXT) AS node_id, \
         CAST(deployment_id AS TEXT) AS deployment_id, command_type, CAST(payload AS TEXT) AS payload_text, \
         status, plan_hash, CAST(requested_by_id AS BIGINT) AS requested_by, \
         CAST(attempts AS INTEGER) AS attempts, CAST(result AS TEXT) AS result_text, \
         CAST(error AS TEXT) AS error_text, {columns} \
         FROM core_agentcommand WHERE CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ?"
    );
    let mut filters = String::new();
    if !status.is_empty() {
        filters.push_str(" AND status = ?");
    }
    if !node_id.is_empty() {
        filters.push_str(" AND CAST(node_id AS TEXT) = ?");
    }
    if !command_type.is_empty() {
        filters.push_str(" AND command_type = ?");
    }
    let count_sql = format!(
        "SELECT COUNT(*) FROM core_agentcommand WHERE CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ?{filters}"
    );
    let mut count_query =
        sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe((count_sql).to_string()))
            .bind(&tenant_id)
            .bind(&project_id);
    if !status.is_empty() {
        count_query = count_query.bind(&status);
    }
    if !node_id.is_empty() {
        count_query = count_query.bind(&node_id);
    }
    if !command_type.is_empty() {
        count_query = count_query.bind(&command_type);
    }
    let total = match count_query.fetch_one(pool).await {
        Ok(value) => value,
        Err(value) => return database_error(value.to_string()),
    };
    let list_sql =
        format!("{base}{filters} ORDER BY created_at DESC, CAST(id AS TEXT) DESC LIMIT ? OFFSET ?");
    let mut list_query = sqlx::query(sqlx::AssertSqlSafe((list_sql).to_string()))
        .bind(&tenant_id)
        .bind(&project_id);
    if !status.is_empty() {
        list_query = list_query.bind(&status);
    }
    if !node_id.is_empty() {
        list_query = list_query.bind(&node_id);
    }
    if !command_type.is_empty() {
        list_query = list_query.bind(&command_type);
    }
    let rows = match list_query.bind(limit).bind(offset).fetch_all(pool).await {
        Ok(rows) => rows,
        Err(value) => return database_error(value.to_string()),
    };
    Json(json!({
        "count": total,
        "limit": limit,
        "offset": offset,
        "results": rows.iter().map(command_json).collect::<Vec<_>>(),
    }))
    .into_response()
}

async fn notify_command_approvers(
    pool: &sqlx::AnyPool,
    tenant_id: &str,
    project_id: &str,
    command_type: &str,
    requested_by: i64,
) {
    let approvers = sqlx::query_scalar::<_, i64>(
        "SELECT CAST(user_id AS BIGINT) FROM core_tenantmembership \
         WHERE CAST(tenant_id AS TEXT) = ? AND role IN ('owner', 'admin') \
         AND CAST(user_id AS BIGINT) <> ?",
    )
    .bind(tenant_id)
    .bind(requested_by)
    .fetch_all(pool)
    .await;
    let approvers = match approvers {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "could not resolve command approvers");
            return;
        }
    };
    for user_id in approvers {
        if let Err(error) = crate::inbox_api::record(
            pool,
            crate::inbox_api::Notice {
                tenant_id,
                project_id: Some(project_id),
                user_id,
                kind: "agent.command.approval_requested",
                title: "Command awaiting approval",
                body: command_type,
                link: "/management?tab=governance",
            },
        )
        .await
        {
            tracing::warn!(%error, user_id, "command approval notification failed");
        }
    }
}

fn node_files_bundle_id(payload: &Value) -> Option<String> {
    if let Some(value) = payload.get("bundle_id").and_then(Value::as_str) {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn node_json(row: &sqlx::any::AnyRow) -> Value {
    let fingerprint: Option<String> = row.try_get("client_certificate_fingerprint").ok().flatten();
    let revoked: Option<String> = row.try_get("client_certificate_revoked_at").ok().flatten();
    let certificate_status = if revoked.is_some() {
        "revoked"
    } else if fingerprint.is_some() {
        "active"
    } else {
        "unbound"
    };
    json!({
        "id": row.try_get::<String, _>("id").unwrap_or_default(),
        "tenant_id": row.try_get::<String, _>("tenant_id").unwrap_or_default(),
        "project_id": row.try_get::<String, _>("project_id").unwrap_or_default(),
        "name": row.try_get::<String, _>("name").unwrap_or_default(),
        "node_type": row.try_get::<String, _>("node_type").unwrap_or_default(),
        "cluster_name": row.try_get::<String, _>("cluster_name").unwrap_or_default(),
        "agent_version": row.try_get::<String, _>("agent_version").unwrap_or_default(),
        "capabilities": parse_optional_json(row, "capabilities_text"),
        "bundle_digests": parse_optional_json(row, "bundle_digests_text"),
        "labels": parse_optional_json(row, "labels_text"),
        "status": row.try_get::<String, _>("status").unwrap_or_default(),
        "client_certificate": {
            "fingerprint_sha256": fingerprint,
            "bound_at": timestamp_value(row, "client_certificate_bound_at"),
            "revoked_at": timestamp_value(row, "client_certificate_revoked_at"),
            "status": certificate_status,
        },
        "last_seen_at": timestamp_value(row, "last_seen_at"),
        "last_seen_ip": row.try_get::<Option<String>, _>("last_seen_ip").ok().flatten(),
        "created_at": timestamp_value(row, "created_at"),
    })
}

fn node_select(state: &AppState) -> String {
    let ts = |column: &str| {
        if is_postgres(state) {
            format!("to_char({column} AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS') AS {column}")
        } else {
            format!("strftime('%Y-%m-%d %H:%M:%S', {column}) AS {column}")
        }
    };
    let columns = [
        ts("last_seen_at"),
        ts("created_at"),
        ts("client_certificate_bound_at"),
        ts("client_certificate_revoked_at"),
    ]
    .join(", ");
    format!(
        "SELECT CAST(id AS TEXT) AS id, CAST(tenant_id AS TEXT) AS tenant_id, \
         CAST(project_id AS TEXT) AS project_id, name, node_type, cluster_name, agent_version, \
         CAST(capabilities AS TEXT) AS capabilities_text, CAST(node_bundle_digests AS TEXT) AS bundle_digests_text, \
         CAST(labels AS TEXT) AS labels_text, status, \
         client_certificate_fingerprint, last_seen_ip, {columns} FROM core_agentnode \
         WHERE CAST(id AS TEXT) = ? LIMIT 1"
    )
}

async fn node_admin_scope(
    pool: &sqlx::AnyPool,
    state: &AppState,
    headers: &HeaderMap,
    node_id: &str,
) -> Result<(crate::context::SessionUser, String, String, String), Response> {
    let user = crate::billing_api::require_user(state, headers).await?;
    let row = sqlx::query(
        "SELECT CAST(tenant_id AS TEXT) AS tenant_id, CAST(project_id AS TEXT) AS project_id, status \
         FROM core_agentnode WHERE CAST(id AS TEXT) = ? LIMIT 1",
    )
    .bind(node_id)
    .fetch_optional(pool)
    .await
    .map_err(|value| database_error(value.to_string()))?
    .ok_or_else(|| approval_error("Not found.", 404))?;
    let tenant_id: String = row.try_get("tenant_id").unwrap_or_default();
    let project_id: String = row.try_get("project_id").unwrap_or_default();
    let status: String = row.try_get("status").unwrap_or_default();
    if !crate::billing_api::tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return Err(approval_error("Not found.", 404));
    }
    match crate::billing_api::tenant_admin(pool, &tenant_id, user.id).await {
        Ok(true) => {}
        Ok(false) => {
            return Err(approval_error(
                "Tenant owner or admin role is required.",
                403,
            ))
        }
        Err(value) => return Err(database_error(value)),
    }
    Ok((user, tenant_id, project_id, status))
}

pub async fn revoke_agent_node(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
) -> Response {
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let (user, tenant_id, project_id, status) =
        match node_admin_scope(pool, &state, &headers, &node_id).await {
            Ok(value) => value,
            Err(response) => return response,
        };
    if status == "revoked" {
        return approval_error("Agent node has been revoked.", 409);
    }
    let now = timestamp();
    let now_expr = if is_postgres(&state) {
        "NOW()".to_string()
    } else {
        format!("'{now}'")
    };
    let pending = match sqlx::query(
        "SELECT CAST(id AS TEXT) AS id, status, command_type FROM core_agentcommand \
         WHERE CAST(node_id AS TEXT) = ? AND status IN ('queued', 'waiting_approval', 'running')",
    )
    .bind(&node_id)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(value) => return database_error(value.to_string()),
    };
    for row in &pending {
        let id: String = row.try_get("id").unwrap_or_default();
        let command_status: String = row.try_get("status").unwrap_or_default();
        let command_type: String = row.try_get("command_type").unwrap_or_default();
        let unknown =
            command_status == "running" && MUTATING_COMMANDS.contains(&command_type.as_str());
        let (status_value, error_value) = if unknown {
            (
                "failed",
                Some(
                    json!({"code": "MUTATING_COMMAND_OUTCOME_UNKNOWN_MANUAL_RECONCILIATION_REQUIRED", "retryable": false})
                        .to_string(),
                ),
            )
        } else {
            ("cancelled", None)
        };
        let sql = format!(
            "UPDATE core_agentcommand SET status = ?, error = ?, finished_at = {now_expr}, \
             lease_token = NULL, lease_expires_at = NULL, updated_at = {now_expr} \
             WHERE CAST(id AS TEXT) = ?"
        );
        if let Err(value) = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
            .bind(status_value)
            .bind(error_value)
            .bind(id)
            .execute(pool)
            .await
        {
            return database_error(value.to_string());
        }
    }
    let sql = format!(
        "UPDATE core_agentnode SET status = 'revoked', revoked_at = {now_expr}, updated_at = {now_expr} \
         WHERE CAST(id AS TEXT) = ?"
    );
    if let Err(value) = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&node_id)
        .execute(pool)
        .await
    {
        return database_error(value.to_string());
    }
    let _ = crate::audit::record_event(
        pool,
        state.config.database_url.as_deref().unwrap_or(""),
        crate::audit::AuditEvent {
            tenant_id: Some(tenant_id.as_str()),
            project_id: Some(project_id.as_str()),
            event_type: "agent.node.revoked",
            resource_type: "agent_node",
            resource_id: node_id.as_str(),
            outcome: "success",
            actor_id: Some(user.id),
            request_id: "",
            remote_addr: None,
            user_agent: "",
            metadata: json!({"node_type": "unknown", "node_name": ""}),
        },
    )
    .await;
    match sqlx::query(sqlx::AssertSqlSafe((node_select(&state)).to_string()))
        .bind(&node_id)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => Json(node_json(&row)).into_response(),
        Ok(None) => approval_error("Not found.", 404),
        Err(value) => database_error(value.to_string()),
    }
}

pub async fn rotate_agent_credential(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
) -> Response {
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let (user, tenant_id, project_id, status) =
        match node_admin_scope(pool, &state, &headers, &node_id).await {
            Ok(value) => value,
            Err(response) => return response,
        };
    if status == "revoked" {
        return approval_error("A revoked agent node cannot rotate credentials.", 409);
    }
    let running = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM core_agentcommand WHERE CAST(node_id AS TEXT) = ? AND status = 'running'",
    )
    .bind(&node_id)
    .fetch_one(pool)
    .await
    .unwrap_or(0);
    if running > 0 {
        return approval_error(
            "Credential rotation is blocked while commands are running. Wait for them to finish or reconcile their execution state.",
            409,
        );
    }
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let hash = hex::encode(Sha256::digest(token.as_bytes()));
    let now = timestamp();
    let now_expr = if is_postgres(&state) {
        "NOW()".to_string()
    } else {
        format!("'{now}'")
    };
    let sql = format!(
        "UPDATE core_agentnode SET credential_hash = ?, status = 'offline', last_seen_at = NULL, \
         last_seen_ip = NULL, updated_at = {now_expr} WHERE CAST(id AS TEXT) = ?"
    );
    if let Err(value) = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&hash)
        .bind(&node_id)
        .execute(pool)
        .await
    {
        return database_error(value.to_string());
    }
    let _ = crate::audit::record_event(
        pool,
        state.config.database_url.as_deref().unwrap_or(""),
        crate::audit::AuditEvent {
            tenant_id: Some(tenant_id.as_str()),
            project_id: Some(project_id.as_str()),
            event_type: "agent.node.credential_rotated",
            resource_type: "agent_node",
            resource_id: node_id.as_str(),
            outcome: "success",
            actor_id: Some(user.id),
            request_id: "",
            remote_addr: None,
            user_agent: "",
            metadata: json!({"node_type": "unknown", "node_name": ""}),
        },
    )
    .await;
    let mut data = match sqlx::query(sqlx::AssertSqlSafe((node_select(&state)).to_string()))
        .bind(&node_id)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => node_json(&row),
        Ok(None) => return approval_error("Not found.", 404),
        Err(value) => return database_error(value.to_string()),
    };
    data["enrollment_token"] = json!(token);
    data["token_warning"] = json!(
        "The previous credential is invalid. Store this new token securely; it is shown only once. The agent remains offline until restarted with it."
    );
    Json(data).into_response()
}

pub async fn bound_client_certificate(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
    method: axum::http::Method,
    payload: Option<Json<Value>>,
) -> Response {
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let (user, tenant_id, project_id, status) =
        match node_admin_scope(pool, &state, &headers, &node_id).await {
            Ok(value) => value,
            Err(response) => return response,
        };
    let now = timestamp();
    let now_expr = if is_postgres(&state) {
        "NOW()".to_string()
    } else {
        format!("'{now}'")
    };
    if method == axum::http::Method::PUT {
        let Some(Json(body)) = payload else {
            return approval_error(
                "Only fingerprint_sha256 is accepted; certificate and key material are forbidden.",
                400,
            );
        };
        if body
            .as_object()
            .is_none_or(|value| value.len() != 1 || !value.contains_key("fingerprint_sha256"))
        {
            return approval_error(
                "Only fingerprint_sha256 is accepted; certificate and key material are forbidden.",
                400,
            );
        }
        let fingerprint = body
            .get("fingerprint_sha256")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        if !(fingerprint.len() == 64 && fingerprint.chars().all(|c| c.is_ascii_hexdigit())) {
            return approval_error(
                "fingerprint_sha256 must be exactly 64 hexadecimal characters.",
                400,
            );
        }
        if status == "revoked" {
            return approval_error("A revoked node cannot bind a client certificate.", 409);
        }
        let sql = format!(
            "UPDATE core_agentnode SET client_certificate_fingerprint = ?, \
             client_certificate_bound_at = {now_expr}, client_certificate_revoked_at = NULL, \
             updated_at = {now_expr} WHERE CAST(id AS TEXT) = ?"
        );
        if let Err(value) = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
            .bind(&fingerprint)
            .bind(&node_id)
            .execute(pool)
            .await
        {
            let text = value.to_string();
            if text.contains("UNIQUE") || text.contains("unique") {
                return approval_error(
                    "This client certificate is already bound to another agent node.",
                    409,
                );
            }
            return database_error(text);
        }
        let _ = crate::audit::record_event(
            pool,
            state.config.database_url.as_deref().unwrap_or(""),
            crate::audit::AuditEvent {
                tenant_id: Some(tenant_id.as_str()),
                project_id: Some(project_id.as_str()),
                event_type: "agent.node.client_certificate_bound",
                resource_type: "agent_node",
                resource_id: node_id.as_str(),
                outcome: "success",
                actor_id: Some(user.id),
                request_id: "",
                remote_addr: None,
                user_agent: "",
                metadata: json!({"fingerprint_sha256": fingerprint}),
            },
        )
        .await;
    } else {
        if payload.is_some() {
            return approval_error("A request body is not accepted.", 400);
        }
        let fingerprint: Option<String> = sqlx::query_scalar(
            "SELECT client_certificate_fingerprint FROM core_agentnode WHERE CAST(id AS TEXT) = ? LIMIT 1",
        )
        .bind(&node_id)
        .fetch_one(pool)
        .await
        .unwrap_or(None);
        if fingerprint.as_deref().unwrap_or("").is_empty() {
            return approval_error("No client certificate is bound.", 409);
        }
        let sql = format!(
            "UPDATE core_agentnode SET client_certificate_fingerprint = '', \
             client_certificate_revoked_at = {now_expr}, status = 'offline', last_seen_at = NULL, \
             last_seen_ip = NULL, updated_at = {now_expr} WHERE CAST(id AS TEXT) = ?"
        );
        if let Err(value) = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
            .bind(&node_id)
            .execute(pool)
            .await
        {
            return database_error(value.to_string());
        }
        let _ = crate::audit::record_event(
            pool,
            state.config.database_url.as_deref().unwrap_or(""),
            crate::audit::AuditEvent {
                tenant_id: Some(tenant_id.as_str()),
                project_id: Some(project_id.as_str()),
                event_type: "agent.node.client_certificate_revoked",
                resource_type: "agent_node",
                resource_id: node_id.as_str(),
                outcome: "success",
                actor_id: Some(user.id),
                request_id: "",
                remote_addr: None,
                user_agent: "",
                metadata: json!({"fingerprint_sha256": fingerprint}),
            },
        )
        .await;
    }
    match sqlx::query(sqlx::AssertSqlSafe((node_select(&state)).to_string()))
        .bind(&node_id)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => Json(node_json(&row)).into_response(),
        Ok(None) => approval_error("Not found.", 404),
        Err(value) => database_error(value.to_string()),
    }
}

pub async fn collect_fleet_network(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
    Json(payload): Json<Value>,
) -> Response {
    let user = match crate::billing_api::require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !crate::billing_api::tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return approval_error("Not found.", 404);
    }
    if !crate::tenancy::project_editor(pool, &tenant_id, &project_id, user.id)
        .await
        .unwrap_or(false)
    {
        return approval_error("Project editor permission required.", 403);
    }
    let idempotency = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_string();
    if idempotency.is_empty() || idempotency.chars().count() > 96 {
        return approval_error("A valid Idempotency-Key header is required.", 400);
    }
    let requested: Option<Vec<String>> = match payload.get("node_ids") {
        None => None,
        Some(Value::Array(items)) if items.len() <= 500 && items.iter().all(Value::is_string) => {
            Some(
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
            )
        }
        Some(_) => return approval_error("node_ids must be a list of at most 500 ids.", 400),
    };
    let nodes = match sqlx::query(
        "SELECT CAST(id AS TEXT) AS id FROM core_agentnode WHERE CAST(tenant_id AS TEXT) = ? \
         AND CAST(project_id AS TEXT) = ? AND status = 'online' \
         AND node_type IN ('eph_node', 'target_cluster') ORDER BY name, CAST(id AS TEXT)",
    )
    .bind(&tenant_id)
    .bind(&project_id)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(value) => return database_error(value.to_string()),
    };
    let plan_hash = payload_hash("host.network.observe", &json!({}));
    let now = timestamp();
    let now_expr = if is_postgres(&state) {
        "NOW()".to_string()
    } else {
        format!("'{now}'")
    };
    let mut queued = Vec::<Value>::new();
    let mut skipped = Vec::<Value>::new();
    for row in &nodes {
        let node_id: String = row.try_get("id").unwrap_or_default();
        if requested
            .as_ref()
            .is_some_and(|ids| !ids.iter().any(|value| value == &node_id))
        {
            continue;
        }
        let key = format!("{idempotency}:{node_id}");
        let existing: Option<String> = sqlx::query_scalar(
            "SELECT CAST(id AS TEXT) FROM core_agentcommand WHERE CAST(tenant_id AS TEXT) = ? \
             AND idempotency_key = ? LIMIT 1",
        )
        .bind(&tenant_id)
        .bind(&key)
        .fetch_optional(pool)
        .await
        .unwrap_or(None);
        if let Some(id) = existing {
            skipped.push(json!({"node_id": node_id, "reason": "already_queued", "command_id": id}));
            continue;
        }
        let command_id = uuid::Uuid::new_v4().simple().to_string();
        let sql = format!(
            "INSERT INTO core_agentcommand (id, command_type, payload, status, idempotency_key, \
             plan_hash, approved_plan_hash, attempts, max_attempts, created_at, updated_at, node_id, tenant_id, project_id, \
             requested_by_id) VALUES (?, 'host.network.observe', '{{}}', 'queued', ?, ?, '', 0, 3, \
             {now_expr}, {now_expr}, ?, ?, ?, ?)"
        );
        match sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
            .bind(&command_id)
            .bind(&key)
            .bind(&plan_hash)
            .bind(&node_id)
            .bind(&tenant_id)
            .bind(&project_id)
            .bind(user.id)
            .execute(pool)
            .await
        {
            Ok(_) => queued.push(json!({"node_id": node_id, "command_id": command_id})),
            Err(value) => return database_error(value.to_string()),
        }
    }
    if !queued.is_empty() {
        let _ = crate::audit::record_event(
            pool,
            state.config.database_url.as_deref().unwrap_or(""),
            crate::audit::AuditEvent {
                tenant_id: Some(tenant_id.as_str()),
                project_id: Some(project_id.as_str()),
                event_type: "fleet.network.collect_queued",
                resource_type: "project",
                resource_id: project_id.as_str(),
                outcome: "success",
                actor_id: Some(user.id),
                request_id: "",
                remote_addr: None,
                user_agent: "",
                metadata: json!({"queued": queued.len(), "skipped": skipped.len()}),
            },
        )
        .await;
    }
    (
        StatusCode::ACCEPTED,
        Json(json!({
            "queued_count": queued.len(),
            "skipped_count": skipped.len(),
            "queued": queued,
            "skipped": skipped,
        })),
    )
        .into_response()
}

/// `GET /api/v1/tenants/{tenant}/projects/{project}/fleet/machines/`
pub async fn fleet_machines(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let user = match crate::billing_api::require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !matches!(
        crate::tenancy::project_access(pool, &tenant_id, &project_id, user.id).await,
        Ok(true)
    ) {
        return error(StatusCode::NOT_FOUND, "Project not found.");
    }
    // Discovery results land on command records; applying them before the
    // read is what makes a fleet refresh show the PCI inventory.
    if let Err(error) =
        crate::fleet_api::sync_fleet_inspections(pool, &tenant_id, &project_id).await
    {
        tracing::warn!(%error, "fleet inspection sync failed");
    }
    let limit: i64 = match params
        .get("limit")
        .map(|value| value.parse())
        .unwrap_or(Ok(50))
    {
        Ok(value) if (1..=200).contains(&value) => value,
        _ => {
            return error(
                StatusCode::BAD_REQUEST,
                "limit must be 1–200 and offset must be non-negative.",
            )
        }
    };
    let offset: i64 = match params
        .get("offset")
        .map(|value| value.parse())
        .unwrap_or(Ok(0))
    {
        Ok(value) if value >= 0 => value,
        _ => {
            return error(
                StatusCode::BAD_REQUEST,
                "limit must be 1–200 and offset must be non-negative.",
            )
        }
    };
    let node_type = params.get("node_type").cloned().unwrap_or_default();
    if !node_type.is_empty()
        && !["eph_node", "target_node", "target_cluster"].contains(&node_type.as_str())
    {
        return error(StatusCode::BAD_REQUEST, "Unknown node_type.");
    }
    let status = params.get("status").cloned().unwrap_or_default();
    if !status.is_empty() && !["online", "offline", "revoked", "stale"].contains(&status.as_str()) {
        return error(StatusCode::BAD_REQUEST, "Unknown machine status.");
    }
    let search = params.get("search").cloned().unwrap_or_default();
    let postgres = is_postgres(&state);
    let stale = if postgres {
        "node.last_seen_at IS NULL OR node.last_seen_at < now() - interval '60 seconds'".to_string()
    } else {
        "node.last_seen_at IS NULL OR node.last_seen_at < datetime('now', '-60 seconds')"
            .to_string()
    };
    let observed =
        format!("CASE WHEN node.status = 'online' AND ({stale}) THEN 'stale' ELSE node.status END");
    let mut conditions = vec![
        "CAST(node.tenant_id AS TEXT) = ?".to_string(),
        "CAST(node.project_id AS TEXT) = ?".to_string(),
    ];
    if !node_type.is_empty() {
        conditions.push("node.node_type = ?".to_string());
    }
    if !status.is_empty() {
        if status == "stale" {
            conditions.push(format!("node.status = 'online' AND ({stale})"));
        } else {
            conditions.push("node.status = ?".to_string());
        }
    }
    if !search.is_empty() {
        conditions.push("(LOWER(node.name) LIKE '%' || LOWER(?) || '%' OR LOWER(node.cluster_name) LIKE '%' || LOWER(?) || '%' OR LOWER(node.agent_version) LIKE '%' || LOWER(?) || '%')".to_string());
    }
    let where_clause = conditions.join(" AND ");
    let count_sql =
        format!("SELECT COUNT(*) AS total FROM core_agentnode node WHERE {where_clause}");
    let machine_json = if postgres {
        "CAST(machine.hardware_inventory AS TEXT)"
    } else {
        "machine.hardware_inventory"
    };
    let sql = format!(
        "SELECT CAST(node.id AS TEXT) AS id, CAST(node.tenant_id AS TEXT) AS tenant_id, \
         CAST(node.project_id AS TEXT) AS project_id, node.name, node.node_type, node.cluster_name, \
         node.agent_version, node.labels, CAST(node.status AS TEXT) AS status, {observed} AS observed_status, \
         strftime('%Y-%m-%d %H:%M:%S', node.last_seen_at) AS last_seen, node.last_seen_ip, \
         CAST(machine.id AS TEXT) AS machine_id, machine.system_uuid, machine.identity_status, \
         machine.identity_fingerprint, machine.identity_conflicts, machine.inventory_source, \
         machine.inventory_revision, machine.lifecycle_state, machine.bmc_endpoint, \
         machine.bmc_credential_ref, machine.bmc_trust_bundle_ref, CAST(machine.bmc_tls_verify AS INTEGER) AS bmc_tls_verify, \
         machine.bmc_identity_evidence, machine.bmh_name, {machine_json} AS hardware_inventory \
         FROM core_agentnode node LEFT JOIN core_agentmachine machine \
         ON CAST(machine.agent_node_id AS TEXT) = CAST(node.id AS TEXT) \
         WHERE {where_clause} ORDER BY node.name, CAST(node.id AS TEXT) LIMIT ? OFFSET ?"
    );
    let mut count_query = sqlx::query(sqlx::AssertSqlSafe((count_sql).to_string()))
        .bind(&tenant_id)
        .bind(&project_id);
    let mut list_query = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&tenant_id)
        .bind(&project_id);
    for value in [&node_type, &search] {
        if value == &node_type && node_type.is_empty() {
            continue;
        }
        if value == &search && search.is_empty() {
            continue;
        }
        if value == &search {
            count_query = count_query.bind(value).bind(value).bind(value);
            list_query = list_query.bind(value).bind(value).bind(value);
        } else {
            count_query = count_query.bind(value);
            list_query = list_query.bind(value);
        }
    }
    if !status.is_empty() && status != "stale" {
        count_query = count_query.bind(&status);
        list_query = list_query.bind(&status);
    }
    let total = match count_query.fetch_one(pool).await {
        Ok(row) => row.try_get::<i64, _>("total").unwrap_or(0),
        Err(error) => return database_error(error.to_string()),
    };
    let rows = match list_query.bind(limit).bind(offset).fetch_all(pool).await {
        Ok(rows) => rows,
        Err(error) => return database_error(error.to_string()),
    };
    let results: Vec<Value> = rows.iter().map(|row| {
        let labels: Value = row.try_get::<String, _>("labels").ok()
            .and_then(|value| serde_json::from_str(&value).ok()).unwrap_or_else(|| json!({}));
        let hardware: Value = row.try_get::<Option<String>, _>("hardware_inventory").ok().flatten()
            .and_then(|value| serde_json::from_str(&value).ok())
            .unwrap_or_else(|| labels.get("hardware_inventory").cloned().unwrap_or_else(|| json!({})));
        let conflicts: Value = row.try_get::<Option<String>, _>("identity_conflicts").ok().flatten()
            .and_then(|value| serde_json::from_str(&value).ok()).unwrap_or_else(|| json!([]));
        let lifecycle = row.try_get::<Option<String>, _>("lifecycle_state").ok().flatten();
        let machine_id = row.try_get::<Option<String>, _>("machine_id").ok().flatten();
        let bmc_endpoint = row.try_get::<Option<String>, _>("bmc_endpoint").ok().flatten().unwrap_or_default();
        let bmc_ref = row.try_get::<Option<String>, _>("bmc_credential_ref").ok().flatten().unwrap_or_default();
        let bmc_trust_ref = row
            .try_get::<Option<String>, _>("bmc_trust_bundle_ref")
            .ok()
            .flatten()
            .unwrap_or_default();
        let bmc_tls_verify = row
            .try_get::<Option<i64>, _>("bmc_tls_verify")
            .ok()
            .flatten()
            .map(|value| value != 0)
            .unwrap_or(true);
        json!({
            "id": row.try_get::<String, _>("id").unwrap_or_default(),
            "tenant_id": row.try_get::<String, _>("tenant_id").unwrap_or_default(),
            "project_id": row.try_get::<String, _>("project_id").unwrap_or_default(),
            "name": row.try_get::<String, _>("name").unwrap_or_default(),
            "node_type": row.try_get::<String, _>("node_type").unwrap_or_default(),
            "cluster_name": row.try_get::<String, _>("cluster_name").unwrap_or_default(),
            "agent_version": row.try_get::<String, _>("agent_version").unwrap_or_default(),
            "labels": labels,
            "status": row.try_get::<String, _>("status").unwrap_or_default(),
            "observed_status": row.try_get::<String, _>("observed_status").unwrap_or_default(),
            "last_seen_at": row.try_get::<Option<String>, _>("last_seen").ok().flatten(),
            "last_seen_ip": row.try_get::<Option<String>, _>("last_seen_ip").ok().flatten(),
            "identity": {
                "agent_node_id": row.try_get::<String, _>("id").unwrap_or_default(),
                "machine_id": machine_id,
                "name": row.try_get::<String, _>("name").unwrap_or_default(),
                "cluster_name": row.try_get::<String, _>("cluster_name").unwrap_or_default(),
                "system_uuid": row.try_get::<Option<String>, _>("system_uuid").ok().flatten().unwrap_or_default(),
                "identity_status": row.try_get::<Option<String>, _>("identity_status").ok().flatten().unwrap_or_else(|| "unverified".to_string()),
                "identity_fingerprint": row.try_get::<Option<String>, _>("identity_fingerprint").ok().flatten(),
                "identity_conflicts": conflicts,
            },
            "hardware_inventory": hardware,
            "inventory_source": row.try_get::<Option<String>, _>("inventory_source").ok().flatten().unwrap_or_else(|| "legacy_agent_label".to_string()),
            "observed_at": row.try_get::<Option<String>, _>("last_seen").ok().flatten(),
            "machine_id": machine_id,
            "lifecycle_state": lifecycle,
            "lifecycle_targets": lifecycle.map(|value| lifecycle_targets(&value)).unwrap_or_default(),
            "bmc_configured": !bmc_endpoint.is_empty() && !bmc_ref.is_empty(),
            "bmc_host": bmc_endpoint,
            "bmc_credential_ref": bmc_ref,
            "bmc_trust_bundle_ref": bmc_trust_ref,
            "bmc_tls_verify": bmc_tls_verify,
            "bmh_name": row.try_get::<Option<String>, _>("bmh_name").ok().flatten().unwrap_or_default(),
            "inventory_revision": row.try_get::<i64, _>("inventory_revision").unwrap_or(0),
        })
    }).collect();
    Json(json!({
        "count": total,
        "limit": limit,
        "offset": offset,
        "results": results,
        "capabilities": {
            "hardware_inventory": "agent_reported_when_available",
            "stable_hardware_identity": "not_yet_attested",
        },
    }))
    .into_response()
}

fn lifecycle_targets(state: &str) -> Vec<Value> {
    let targets: &[&str] = match state {
        "discovered" => &["identity_review"],
        "identity_review" => &["commissioned", "discovered"],
        "commissioned" => &["retired"],
        "retired" => &["discovered"],
        _ => &[],
    };
    targets.iter().map(|value| json!(value)).collect()
}

fn legacy_error(status: StatusCode, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"code": "INVALID_REQUEST", "message": message, "details": {}}})),
    )
        .into_response()
}

fn identity_material(system_identity: &Value) -> Value {
    let mut material = serde_json::Map::new();
    for (key, limit) in [
        ("product_uuid", 128),
        ("product_serial", 128),
        ("board_serial", 128),
        ("chassis_serial", 128),
    ] {
        if let Some(value) = system_identity.get(key).and_then(Value::as_str) {
            let value = value.trim();
            if !value.is_empty() {
                material.insert(
                    key.to_string(),
                    json!(value.chars().take(limit).collect::<String>()),
                );
            }
        }
    }
    Value::Object(material)
}

/// `POST /api/v1/agent-runtime/inventory/`
pub async fn report_inventory(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let payload: Value = match serde_json::from_slice::<Value>(&body) {
        Ok(payload) if payload.is_object() => payload,
        Ok(_) => {
            return legacy_error(
                StatusCode::BAD_REQUEST,
                "Request body must be a JSON object.",
            )
        }
        Err(_) => {
            return legacy_error(
                StatusCode::BAD_REQUEST,
                "Request body must be a JSON object.",
            )
        }
    };
    let node = match authenticate_node(pool, &headers, payload.get("node_id")).await {
        Ok(node) => node,
        Err(_) => {
            return legacy_error(
                StatusCode::UNAUTHORIZED,
                "Invalid or revoked node credential.",
            )
        }
    };
    let inventory = match payload.get("hardware_inventory") {
        Some(Value::Object(map)) => Value::Object(map.clone()),
        _ => {
            return legacy_error(
                StatusCode::BAD_REQUEST,
                "hardware_inventory must be a JSON object.",
            )
        }
    };
    if serde_json::to_vec(&inventory)
        .map(|text| text.len())
        .unwrap_or(0)
        > 262144
    {
        return legacy_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "hardware_inventory must not exceed 256 KiB.",
        );
    }
    if inventory.get("status").and_then(Value::as_str) != Some("observed") {
        return legacy_error(
            StatusCode::BAD_REQUEST,
            "Only observed hardware inventory can be ingested.",
        );
    }
    let system_identity = inventory
        .get("system_identity")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if !system_identity.is_object() {
        return legacy_error(
            StatusCode::BAD_REQUEST,
            "system_identity must be a JSON object.",
        );
    }
    for key in [
        "sys_vendor",
        "product_name",
        "product_uuid",
        "product_serial",
        "board_serial",
        "chassis_serial",
    ] {
        match system_identity.get(key) {
            None | Some(Value::Null) => {}
            Some(Value::String(value)) if value.len() <= 256 => {}
            _ => return legacy_error(StatusCode::BAD_REQUEST, "Invalid system identity field."),
        }
    }
    let material = identity_material(&system_identity);
    let fingerprint = if material
        .as_object()
        .map(|map| map.is_empty())
        .unwrap_or(true)
    {
        String::new()
    } else {
        let canonical = serde_json::to_string(&material).unwrap_or_default();
        hex::encode(Sha256::digest(canonical.as_bytes()))
    };
    let observed_at = timestamp();
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(error) => return database_error(error.to_string()),
    };
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM core_agentnode WHERE CAST(id AS TEXT) = ? LIMIT 1")
            .bind(&node.id)
            .fetch_optional(&mut *transaction)
            .await
            .unwrap_or(None);
    if status.as_deref() == Some("revoked") {
        return legacy_error(
            StatusCode::UNAUTHORIZED,
            "Invalid or revoked node credential.",
        );
    }
    let machine_id: Option<String> = sqlx::query_scalar(
        "SELECT CAST(id AS TEXT) FROM core_agentmachine WHERE CAST(agent_node_id AS TEXT) = ? LIMIT 1",
    )
    .bind(&node.id)
    .fetch_optional(&mut *transaction)
    .await
    .unwrap_or(None);
    let machine_id = match machine_id {
        Some(id) => id,
        None => {
            let id = uuid::Uuid::new_v4().to_string();
            if let Err(error) = sqlx::query(
                "INSERT INTO core_agentmachine (id, tenant_id, project_id, agent_node_id, vendor, product_name, system_uuid, identity_material, identity_fingerprint, identity_status, identity_conflicts, hardware_inventory, inventory_source, inventory_revision, observed_at, bmc_credential_ref, bmc_endpoint, bmc_trust_bundle_ref, bmc_tls_verify, bmc_identity_evidence, bmh_name, capi_machine_name, kubernetes_node_name, lifecycle_state, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, '', '', '', '{}', '', 'unverified', '[]', '{}', 'agent_report', 0, NULL, '', '', '', 1, '{}', '', '', '', 'discovered', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
            )
            .bind(&id)
            .bind(&node.tenant_id)
            .bind(&node.project_id)
            .bind(&node.id)
            .execute(&mut *transaction)
            .await
            {
                return database_error(error.to_string());
            }
            id
        }
    };
    let row = sqlx::query(
        "SELECT CAST(agent_node_id AS TEXT) AS agent_node_id, identity_status, identity_material, identity_fingerprint, identity_conflicts FROM core_agentmachine WHERE CAST(id AS TEXT) = ? LIMIT 1",
    )
    .bind(&machine_id)
    .fetch_one(&mut *transaction)
    .await;
    let row = match row {
        Ok(row) => row,
        Err(error) => return database_error(error.to_string()),
    };
    let identity_status: String = row.try_get("identity_status").unwrap_or_default();
    let stored_fingerprint: String = row.try_get("identity_fingerprint").unwrap_or_default();
    let mut conflicts: Vec<Value> = row
        .try_get::<Option<String>, _>("identity_conflicts")
        .ok()
        .flatten()
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_default();
    let others = sqlx::query(
        "SELECT CAST(id AS TEXT) AS id, CAST(agent_node_id AS TEXT) AS agent_node_id, identity_material FROM core_agentmachine \
         WHERE CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ? AND CAST(agent_node_id AS TEXT) <> ?",
    )
    .bind(&node.tenant_id)
    .bind(&node.project_id)
    .bind(&node.id)
    .fetch_all(&mut *transaction)
    .await
    .unwrap_or_default();
    let material_map = material.as_object().cloned().unwrap_or_default();
    for other in others {
        let other_material: Value = other
            .try_get::<Option<String>, _>("identity_material")
            .ok()
            .flatten()
            .and_then(|value| serde_json::from_str(&value).ok())
            .unwrap_or_else(|| json!({}));
        let mut matching = Vec::new();
        for (key, value) in &material_map {
            if other_material.get(key) == Some(value)
                && value.as_str().map(|text| !text.is_empty()).unwrap_or(false)
            {
                matching.push(key.clone());
            }
        }
        matching.sort();
        if matching.is_empty() {
            continue;
        }
        let other_id: String = other.try_get("id").unwrap_or_default();
        let other_node: String = other.try_get("agent_node_id").unwrap_or_default();
        conflicts.push(json!({"machine_id": other_id, "agent_node_id": other_node, "matching_fields": matching}));
        let candidate_conflicts = sqlx::query_scalar::<_, Option<String>>(
            "SELECT identity_conflicts FROM core_agentmachine WHERE CAST(id AS TEXT) = ? LIMIT 1",
        )
        .bind(&other_id)
        .fetch_optional(&mut *transaction)
        .await
        .unwrap_or(None)
        .unwrap_or(None);
        let mut candidate_conflicts: Vec<Value> = candidate_conflicts
            .and_then(|value| serde_json::from_str(&value).ok())
            .unwrap_or_default();
        let reverse_payload = json!({"machine_id": machine_id, "agent_node_id": node.id, "matching_fields": matching});
        if !candidate_conflicts.contains(&reverse_payload) {
            candidate_conflicts.push(reverse_payload);
        }
        let _ = sqlx::query(
            "UPDATE core_agentmachine SET identity_conflicts = ?, identity_status = 'conflict', updated_at = CURRENT_TIMESTAMP WHERE CAST(id AS TEXT) = ?",
        )
        .bind(serde_json::to_string(&candidate_conflicts).unwrap_or_else(|_| "[]".into()))
        .bind(&other_id)
        .execute(&mut *transaction)
        .await;
    }
    let mut next_status = if identity_status == "verified" {
        if material_map.is_empty() {
            return legacy_error(
                StatusCode::CONFLICT,
                "Verified machine identity cannot be replaced by an inventory report without identity material.",
            );
        }
        if fingerprint != stored_fingerprint {
            conflicts.push(json!({
                "type": "verified_identity_material_changed",
                "previous_fingerprint": stored_fingerprint,
                "observed_fingerprint": fingerprint,
                "observed_at": observed_at,
            }));
        }
        if conflicts.is_empty() {
            "verified".to_string()
        } else {
            "conflict".to_string()
        }
    } else if conflicts.is_empty() {
        if material_map.is_empty() {
            "unverified".to_string()
        } else {
            "candidate".to_string()
        }
    } else {
        "conflict".to_string()
    };
    let vendor: String = system_identity
        .get("sys_vendor")
        .and_then(Value::as_str)
        .unwrap_or("")
        .chars()
        .take(256)
        .collect();
    let product: String = system_identity
        .get("product_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .chars()
        .take(256)
        .collect();
    let system_uuid = material
        .get("product_uuid")
        .and_then(Value::as_str)
        .unwrap_or("");
    let sql = if identity_status == "verified" {
        "UPDATE core_agentmachine SET vendor = ?, product_name = ?, hardware_inventory = ?, inventory_source = 'host_sysfs_dmi_read_only', observed_at = ?, identity_conflicts = ?, identity_status = ?, updated_at = CURRENT_TIMESTAMP WHERE CAST(id AS TEXT) = ?"
    } else {
        "UPDATE core_agentmachine SET vendor = ?, product_name = ?, system_uuid = ?, identity_material = ?, identity_fingerprint = ?, hardware_inventory = ?, inventory_source = 'host_sysfs_dmi_read_only', observed_at = ?, identity_conflicts = ?, identity_status = ?, updated_at = CURRENT_TIMESTAMP WHERE CAST(id AS TEXT) = ?"
    };
    let mut query = sqlx::query(sql).bind(&vendor).bind(&product);
    if identity_status != "verified" {
        query = query
            .bind(system_uuid)
            .bind(material.to_string())
            .bind(&fingerprint);
    }
    let result = query
        .bind(inventory.to_string())
        .bind(&observed_at)
        .bind(serde_json::to_string(&conflicts).unwrap_or_else(|_| "[]".into()))
        .bind(&next_status)
        .bind(&machine_id)
        .execute(&mut *transaction)
        .await;
    if let Err(error) = result {
        return database_error(error.to_string());
    }
    if let Err(error) = transaction.commit().await {
        return database_error(error.to_string());
    }
    if next_status.is_empty() {
        next_status = "unverified".into();
    }
    Json(json!({
        "machine_id": machine_id,
        "agent_node_id": node.id,
        "identity_status": next_status,
        "identity_fingerprint": if fingerprint.is_empty() { Value::Null } else { json!(fingerprint) },
        "identity_conflicts": conflicts,
        "observed_at": observed_at,
        "attestation": "unverified_agent_report",
    }))
    .into_response()
}

fn telemetry_percent(value: Option<&Value>, field: &str) -> Result<Option<f64>, Response> {
    let Some(value) = value else { return Ok(None) };
    let number = value
        .as_f64()
        .filter(|number| number.is_finite() && (0.0..=100.0).contains(number))
        .ok_or_else(|| {
            error(
                StatusCode::BAD_REQUEST,
                &format!("{field} must be a number between 0 and 100."),
            )
        })?;
    Ok(Some(number))
}

fn telemetry_rate(value: Option<&Value>, field: &str) -> Result<Option<f64>, Response> {
    let Some(value) = value else { return Ok(None) };
    let number = value
        .as_f64()
        .filter(|number| number.is_finite() && *number >= 0.0)
        .ok_or_else(|| {
            error(
                StatusCode::BAD_REQUEST,
                &format!("{field} must be a non-negative number."),
            )
        })?;
    Ok(Some(number))
}

fn telemetry_items(payload: &Value, field: &str, allowed: &[&str]) -> Result<Vec<Value>, Response> {
    let Some(raw) = payload.get(field) else {
        return Ok(Vec::new());
    };
    let Some(items) = raw.as_array() else {
        return Err(error(
            StatusCode::BAD_REQUEST,
            &format!("{field} must be an array."),
        ));
    };
    if items.len() > 100 {
        return Err(error(
            StatusCode::BAD_REQUEST,
            &format!("{field} accepts at most 100 entries."),
        ));
    }
    let mut clean = Vec::new();
    for item in items {
        let Some(object) = item.as_object() else {
            return Err(error(
                StatusCode::BAD_REQUEST,
                &format!("{field} entries must be objects."),
            ));
        };
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if name.len() > 120 {
            return Err(error(
                StatusCode::BAD_REQUEST,
                &format!("{field} name is too long."),
            ));
        }
        let status = object
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        if status.len() > 40 {
            return Err(error(
                StatusCode::BAD_REQUEST,
                &format!("{field} status is too long."),
            ));
        }
        let mut entry = serde_json::Map::new();
        entry.insert("name".into(), json!(name));
        entry.insert("status".into(), json!(status));
        for key in allowed {
            let value = telemetry_percent(object.get(*key), &format!("{field}.{key}"))?;
            entry.insert(
                (*key).into(),
                value.map_or(Value::Null, |value| json!(value)),
            );
        }
        clean.push(Value::Object(entry));
    }
    Ok(clean)
}

pub async fn submit_telemetry(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let node = match authenticate_node(pool, &headers, payload.get("node_id")).await {
        Ok(node) => node,
        Err(response) => return response,
    };
    if serde_json::to_vec(&payload)
        .map(|bytes| bytes.len())
        .unwrap_or(0)
        > 32768
    {
        return error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "telemetry payload must not exceed 32 KiB.",
        );
    }
    let host = payload.get("host").and_then(Value::as_object);
    let cpu = match telemetry_percent(host.and_then(|host| host.get("cpu_pct")), "host.cpu_pct") {
        Ok(value) => value,
        Err(response) => return response,
    };
    let memory = match telemetry_percent(
        host.and_then(|host| host.get("memory_pct")),
        "host.memory_pct",
    ) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let disk = match telemetry_percent(host.and_then(|host| host.get("disk_pct")), "host.disk_pct")
    {
        Ok(value) => value,
        Err(response) => return response,
    };
    let network = match telemetry_percent(
        host.and_then(|host| host.get("network_pct")),
        "host.network_pct",
    ) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let network_rx = match telemetry_rate(
        host.and_then(|host| host.get("network_rx_bps")),
        "host.network_rx_bps",
    ) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let network_tx = match telemetry_rate(
        host.and_then(|host| host.get("network_tx_bps")),
        "host.network_tx_bps",
    ) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let virtual_machines =
        match telemetry_items(&payload, "virtual_machines", &["cpu_pct", "memory_pct"]) {
            Ok(items) => items,
            Err(response) => return response,
        };
    let kubernetes = match telemetry_items(&payload, "kubernetes", &["cpu_pct", "memory_pct"]) {
        Ok(items) => items,
        Err(response) => return response,
    };
    let vm_running = virtual_machines
        .iter()
        .filter(|item| {
            item.get("status")
                .and_then(Value::as_str)
                .is_some_and(|status| matches!(status, "active" | "running" | "started"))
        })
        .count() as i64;
    let k8s_ready = kubernetes
        .iter()
        .filter(|item| {
            item.get("status")
                .and_then(Value::as_str)
                .is_some_and(|status| {
                    matches!(status, "ready" | "running" | "active" | "succeeded")
                })
        })
        .count() as i64;
    let detail = json!({
        "host": {
            "cpu_pct": cpu,
            "memory_pct": memory,
            "disk_pct": disk,
            "network_pct": network,
            "network_rx_bps": network_rx,
            "network_tx_bps": network_tx,
        },
        "virtual_machines": virtual_machines,
        "kubernetes": kubernetes,
    });
    let id = uuid::Uuid::new_v4().simple().to_string();
    let captured_at = timestamp();
    let inserted = sqlx::query(
        "INSERT INTO core_agenttelemetry (id, tenant_id, project_id, node_id, captured_at, \
         host_cpu_pct, host_memory_pct, host_disk_pct, vm_total, vm_running, k8s_total, k8s_ready, detail) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&node.tenant_id)
    .bind(&node.project_id)
    .bind(&node.id)
    .bind(&captured_at)
    .bind(cpu)
    .bind(memory)
    .bind(disk)
    .bind(virtual_machines.len() as i64)
    .bind(vm_running)
    .bind(kubernetes.len() as i64)
    .bind(k8s_ready)
    .bind(serde_json::to_string(&detail).unwrap_or_else(|_| "{}".into()))
    .execute(pool)
    .await;
    match inserted {
        Ok(_) => Json(json!({
            "id": id,
            "node_id": node.id,
            "captured_at": captured_at,
            "virtual_machines": virtual_machines.len(),
            "kubernetes": kubernetes.len(),
        }))
        .into_response(),
        Err(cause) => database_error(cause.to_string()),
    }
}

fn telemetry_snapshot(row: &sqlx::any::AnyRow) -> Value {
    let detail: Value = row
        .try_get::<Option<String>, _>("detail")
        .ok()
        .flatten()
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_else(|| json!({}));
    json!({
        "id": row.try_get::<Option<String>, _>("id").ok().flatten(),
        "node_id": row.try_get::<Option<String>, _>("node_id").ok().flatten(),
        "captured_at": row.try_get::<Option<String>, _>("captured_at").ok().flatten(),
        "host": {
            "cpu_pct": row.try_get::<Option<f64>, _>("host_cpu_pct").ok().flatten(),
            "memory_pct": row.try_get::<Option<f64>, _>("host_memory_pct").ok().flatten(),
            "disk_pct": row.try_get::<Option<f64>, _>("host_disk_pct").ok().flatten(),
            "network_pct": detail
                .get("host")
                .and_then(|host| host.get("network_pct"))
                .and_then(Value::as_f64),
            "network_rx_bps": detail
                .get("host")
                .and_then(|host| host.get("network_rx_bps"))
                .and_then(Value::as_f64),
            "network_tx_bps": detail
                .get("host")
                .and_then(|host| host.get("network_tx_bps"))
                .and_then(Value::as_f64),
        },
        "virtual_machines": {
            "total": row.try_get::<Option<i64>, _>("vm_total").ok().flatten().unwrap_or(0),
            "running": row.try_get::<Option<i64>, _>("vm_running").ok().flatten().unwrap_or(0),
            "items": detail.get("virtual_machines").cloned().unwrap_or_else(|| json!([])),
        },
        "kubernetes": {
            "total": row.try_get::<Option<i64>, _>("k8s_total").ok().flatten().unwrap_or(0),
            "ready": row.try_get::<Option<i64>, _>("k8s_ready").ok().flatten().unwrap_or(0),
            "items": detail.get("kubernetes").cloned().unwrap_or_else(|| json!([])),
        },
    })
}

pub async fn list_telemetry(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
) -> Response {
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let user = match crate::billing_api::require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let admin = crate::billing_api::tenant_admin(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
        || crate::tenancy::project_editor(pool, &tenant_id, &project_id, user.id)
            .await
            .unwrap_or(false);
    if !admin {
        return error(
            StatusCode::FORBIDDEN,
            "Tenant or project administrator role is required.",
        );
    }
    let rows = sqlx::query(
        "SELECT CAST(id AS TEXT) AS id, CAST(node_id AS TEXT) AS node_id, CAST(captured_at AS TEXT) AS captured_at, \
         host_cpu_pct, host_memory_pct, host_disk_pct, vm_total, vm_running, k8s_total, k8s_ready, detail \
         FROM core_agenttelemetry WHERE tenant_id = ? AND project_id = ? \
         ORDER BY captured_at DESC LIMIT 50",
    )
    .bind(&tenant_id)
    .bind(&project_id)
    .fetch_all(pool)
    .await;
    match rows {
        Ok(rows) => Json(json!({
            "count": rows.len(),
            "results": rows.iter().map(telemetry_snapshot).collect::<Vec<_>>(),
        }))
        .into_response(),
        Err(cause) => database_error(cause.to_string()),
    }
}

#[cfg(test)]
mod mtls_tests {
    use super::*;
    use std::net::IpAddr;

    #[test]
    fn cidr_rules_cover_ipv4_and_ipv6() {
        let ip: IpAddr = "10.1.2.3".parse().unwrap();
        assert!(ip_in_rule(ip, "10.0.0.0/8"));
        assert!(!ip_in_rule(ip, "10.2.0.0/16"));
        assert!(ip_in_rule(ip, "10.1.2.3"));
        assert!(ip_in_rule(ip, "0.0.0.0/0"));
        let v6: IpAddr = "fd00::1".parse().unwrap();
        assert!(ip_in_rule(v6, "fd00::/8"));
        assert!(!ip_in_rule(v6, "fe00::/8"));
        assert!(ip_in_rule(v6, "::/0"));
    }

    #[test]
    fn fingerprints_compare_without_length_leaks() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
    }
}
