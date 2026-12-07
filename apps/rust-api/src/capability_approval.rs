use std::collections::BTreeMap;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chrono::{Duration, Utc};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use sqlx::{AnyPool, Row};

use crate::audit::AuditEvent;
use crate::proxy::AppState;

pub const APPROVAL_TTL_MINUTES: i64 = 15;

#[derive(Debug)]
pub struct Denied {
    pub message: String,
    pub data: Value,
}

pub fn arguments_hash(arguments: &Value) -> String {
    let canonical = canonical_value(arguments);
    let bytes = serde_json::to_vec(&canonical).unwrap_or_default();
    hex::encode(Sha256::digest(bytes))
}

fn argument_key(secret: &str) -> [u8; 32] {
    let digest = Sha256::digest(format!("capability-approval:{secret}").as_bytes());
    let mut key = [0u8; 32];
    key.copy_from_slice(&digest[..32]);
    key
}

fn seal_arguments(secret: Option<&str>, arguments: &Value) -> String {
    let Some(secret) = secret.filter(|value| !value.trim().is_empty()) else {
        return String::new();
    };
    let body = serde_json::to_vec(&canonical_value(arguments)).unwrap_or_default();
    if body.len() > 16 * 1024 {
        return String::new();
    }
    let key = argument_key(secret);
    let Ok(cipher) = Aes256Gcm::new_from_slice(&key) else {
        return String::new();
    };
    let nonce = uuid::Uuid::new_v4();
    let nonce_bytes = &nonce.as_bytes()[..12];
    let Ok(ciphertext) = cipher.encrypt(
        Nonce::from_slice(nonce_bytes),
        Payload {
            msg: &body,
            aad: b"capability-approval/v1",
        },
    ) else {
        return String::new();
    };
    let mut sealed = Vec::with_capacity(12 + ciphertext.len());
    sealed.extend_from_slice(nonce_bytes);
    sealed.extend_from_slice(&ciphertext);
    STANDARD.encode(sealed)
}

fn open_arguments(secret: Option<&str>, sealed: &str) -> Option<Value> {
    let secret = secret.filter(|value| !value.trim().is_empty())?;
    let bytes = STANDARD.decode(sealed).ok()?;
    if bytes.len() < 12 {
        return None;
    }
    let key = argument_key(secret);
    let cipher = Aes256Gcm::new_from_slice(&key).ok()?;
    let plaintext = cipher
        .decrypt(
            Nonce::from_slice(&bytes[..12]),
            Payload {
                msg: &bytes[12..],
                aad: b"capability-approval/v1",
            },
        )
        .ok()?;
    serde_json::from_slice(&plaintext).ok()
}

fn redact_arguments(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut map = Map::new();
            for (key, item) in object {
                let lowered = key.to_ascii_lowercase();
                if [
                    "token",
                    "secret",
                    "password",
                    "credential",
                    "api_key",
                    "private_key",
                ]
                .iter()
                .any(|needle| lowered.contains(needle))
                {
                    map.insert(key.clone(), Value::String("***".to_string()));
                } else {
                    map.insert(key.clone(), redact_arguments(item));
                }
            }
            Value::Object(map)
        }
        Value::Array(items) => Value::Array(items.iter().map(redact_arguments).collect()),
        other => other.clone(),
    }
}

fn canonical_value(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut sorted = BTreeMap::new();
            for (key, item) in object {
                sorted.insert(key.clone(), canonical_value(item));
            }
            let mut map = Map::new();
            for (key, item) in sorted {
                map.insert(key, item);
            }
            Value::Object(map)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical_value).collect()),
        other => other.clone(),
    }
}

fn now_text() -> String {
    Utc::now()
        .naive_utc()
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

fn expiry_text() -> String {
    (Utc::now().naive_utc() + Duration::minutes(APPROVAL_TTL_MINUTES))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

/// Gate a high/critical capability call.
///
/// Without an `approval_id` this creates (or reuses) a pending approval and
/// returns `APPROVAL_REQUIRED`. With an approval id it verifies that the
/// approval belongs to the same requester, capability, installation and
/// canonical argument body, then consumes it atomically before execution.
#[allow(clippy::too_many_arguments)]
pub async fn authorize_high_risk(
    pool: &AnyPool,
    tenant: &str,
    project: &str,
    requester_id: i64,
    capability: &str,
    plugin_key: &str,
    installation_id: &str,
    args_hash: &str,
    arguments: &Value,
    secret: Option<&str>,
    approval_id: &str,
) -> Result<(), Denied> {
    if approval_id.trim().is_empty() {
        let approved = sqlx::query(
            "SELECT CAST(id AS TEXT) AS id FROM core_capabilityapproval \
             WHERE tenant_id = ? AND project_id = ? AND requester_id = ? AND capability = ? \
             AND plugin_key = ? AND arguments_hash = ? AND status = 'approved' AND expires_at > ? \
             ORDER BY approved_at ASC LIMIT 1",
        )
        .bind(tenant)
        .bind(project)
        .bind(requester_id)
        .bind(capability)
        .bind(plugin_key)
        .bind(args_hash)
        .bind(now_text())
        .fetch_optional(pool)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "capability approval lookup failed");
            Denied {
                message: "The capability approval store is unavailable.".to_string(),
                data: json!({"code": "APPROVAL_STORE_UNAVAILABLE"}),
            }
        })?;
        if let Some(row) = approved {
            let id: String = row.try_get("id").unwrap_or_default();
            let consumed = sqlx::query(
                "UPDATE core_capabilityapproval SET status = 'consumed', consumed_at = ? \
                 WHERE CAST(id AS TEXT) = ? AND status = 'approved'",
            )
            .bind(now_text())
            .bind(&id)
            .execute(pool)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "capability approval consume failed");
                Denied {
                    message: "The capability approval could not be consumed.".to_string(),
                    data: json!({"code": "APPROVAL_STORE_UNAVAILABLE"}),
                }
            })?;
            if consumed.rows_affected() == 1 {
                return Ok(());
            }
        }
        let existing = sqlx::query(
            "SELECT CAST(id AS TEXT) AS id, CAST(expires_at AS TEXT) AS expires_at FROM core_capabilityapproval \
             WHERE tenant_id = ? AND project_id = ? AND requester_id = ? AND capability = ? \
             AND plugin_key = ? AND arguments_hash = ? AND status = 'pending' AND expires_at > ? \
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(tenant)
        .bind(project)
        .bind(requester_id)
        .bind(capability)
        .bind(plugin_key)
        .bind(args_hash)
        .bind(now_text())
        .fetch_optional(pool)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "capability approval lookup failed");
            Denied {
                message: "The capability approval store is unavailable.".to_string(),
                data: json!({"code": "APPROVAL_STORE_UNAVAILABLE"}),
            }
        })?;
        let (id, expires_at, created) = if let Some(row) = existing {
            (
                row.try_get::<String, _>("id").unwrap_or_default(),
                row.try_get::<String, _>("expires_at").unwrap_or_default(),
                false,
            )
        } else {
            let id = uuid::Uuid::new_v4().to_string();
            let expires_at = expiry_text();
            sqlx::query(
                "INSERT INTO core_capabilityapproval \
                 (id, tenant_id, project_id, requester_id, capability, plugin_key, installation_id, \
                  arguments_hash, arguments_sealed, status, created_at, expires_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'pending', ?, ?)",
            )
            .bind(&id)
            .bind(tenant)
            .bind(project)
            .bind(requester_id)
            .bind(capability)
            .bind(plugin_key)
            .bind(installation_id)
            .bind(args_hash)
            .bind(seal_arguments(secret, arguments))
            .bind(now_text())
            .bind(&expires_at)
            .execute(pool)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "capability approval insert failed");
                Denied {
                    message: "The capability approval could not be recorded.".to_string(),
                    data: json!({"code": "APPROVAL_STORE_UNAVAILABLE"}),
                }
            })?;
            (id, expires_at, true)
        };
        if created {
            notify_approvers(pool, tenant, project, requester_id, capability).await;
        }
        return Err(Denied {
            message: "This capability requires approval by a second tenant administrator."
                .to_string(),
            data: json!({
                "code": "APPROVAL_REQUIRED",
                "approval_id": id,
                "expires_at": expires_at,
                "retry_with": "approval_id",
            }),
        });
    }
    let row = sqlx::query(
        "SELECT CAST(id AS TEXT) AS id, status, tenant_id, project_id, requester_id, capability, \
         plugin_key, installation_id, arguments_hash, CAST(expires_at AS TEXT) AS expires_at FROM core_capabilityapproval \
         WHERE CAST(id AS TEXT) = ?",
    )
    .bind(approval_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| {
        tracing::warn!(%error, "capability approval verification failed");
        Denied {
            message: "The capability approval store is unavailable.".to_string(),
            data: json!({"code": "APPROVAL_STORE_UNAVAILABLE"}),
        }
    })?
    .ok_or_else(|| Denied {
        message: "The capability approval does not exist.".to_string(),
        data: json!({"code": "APPROVAL_NOT_FOUND"}),
    })?;
    let matches = row.try_get::<String, _>("tenant_id").ok().as_deref() == Some(tenant)
        && row.try_get::<String, _>("project_id").ok().as_deref() == Some(project)
        && row.try_get::<i64, _>("requester_id").ok() == Some(requester_id)
        && row.try_get::<String, _>("capability").ok().as_deref() == Some(capability)
        && row.try_get::<String, _>("plugin_key").ok().as_deref() == Some(plugin_key)
        && row
            .try_get::<Option<String>, _>("installation_id")
            .ok()
            .flatten()
            .as_deref()
            == Some(installation_id)
        && row.try_get::<String, _>("arguments_hash").ok().as_deref() == Some(args_hash);
    if !matches {
        return Err(Denied {
            message: "The approval does not match this capability call.".to_string(),
            data: json!({"code": "APPROVAL_MISMATCH"}),
        });
    }
    let status: String = row.try_get("status").unwrap_or_default();
    if status != "approved" {
        return Err(Denied {
            message: "The capability approval is not approved.".to_string(),
            data: json!({"code": "APPROVAL_NOT_APPROVED", "status": status}),
        });
    }
    let expires_at: String = row.try_get("expires_at").unwrap_or_default();
    if expires_at <= now_text() {
        return Err(Denied {
            message: "The capability approval has expired.".to_string(),
            data: json!({"code": "APPROVAL_EXPIRED"}),
        });
    }
    let updated = sqlx::query(
        "UPDATE core_capabilityapproval SET status = 'consumed', consumed_at = ? \
         WHERE CAST(id AS TEXT) = ? AND status = 'approved'",
    )
    .bind(now_text())
    .bind(approval_id)
    .execute(pool)
    .await
    .map_err(|error| {
        tracing::warn!(%error, "capability approval consumption failed");
        Denied {
            message: "The capability approval could not be consumed.".to_string(),
            data: json!({"code": "APPROVAL_STORE_UNAVAILABLE"}),
        }
    })?
    .rows_affected();
    if updated == 0 {
        return Err(Denied {
            message: "The capability approval was already consumed.".to_string(),
            data: json!({"code": "APPROVAL_ALREADY_CONSUMED"}),
        });
    }
    Ok(())
}

#[derive(Deserialize, Default)]
pub struct ApprovalQuery {
    status: Option<String>,
}

pub async fn list_approvals(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    Query(query): Query<ApprovalQuery>,
) -> Response {
    let user = match crate::billing_api::require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let role = match crate::tenancy::tenant_role(pool, &tenant_id, user.id).await {
        Ok(Some(role)) => role,
        Ok(None) => return not_found("Tenant not found."),
        Err(error) => return database_error_message(error),
    };
    if role != "owner" && role != "admin" {
        return forbidden("Tenant administrator permission required.");
    }
    let status = query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if status.is_some_and(|value| value.len() > 24) {
        return bad_request("status is too long.");
    }
    let rows = sqlx::query(
        "SELECT CAST(a.id AS TEXT) AS id, CAST(a.tenant_id AS TEXT) AS tenant_id, \
         CAST(a.project_id AS TEXT) AS project_id, a.requester_id, u.username AS requester_username, \
         a.capability, a.plugin_key, a.installation_id, a.arguments_hash, a.arguments_sealed, a.status, a.reason, \
         a.approved_by, d.username AS decided_by_username, CAST(a.created_at AS TEXT) AS created_at, CAST(a.expires_at AS TEXT) AS expires_at, \
         CAST(a.approved_at AS TEXT) AS approved_at, CAST(a.consumed_at AS TEXT) AS consumed_at \
         FROM core_capabilityapproval a LEFT JOIN platform_users u ON u.id = a.requester_id \
         LEFT JOIN platform_users d ON d.id = a.approved_by \
         WHERE CAST(a.tenant_id AS TEXT) = ? AND (? IS NULL OR a.status = ?) \
         ORDER BY a.created_at DESC LIMIT 200",
    )
    .bind(&tenant_id)
    .bind(status)
    .bind(status)
    .fetch_all(pool)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => return database_error(error),
    };
    let secret = state.config.platform_secret_key.as_deref();
    let results: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let stored_status = row.try_get::<String, _>("status").unwrap_or_default();
            let expires_at = row.try_get::<Option<String>, _>("expires_at").ok().flatten();
            let status = if stored_status == "pending"
                && expires_at.as_deref().is_some_and(|value| value <= now_text().as_str())
            {
                "expired".to_string()
            } else {
                stored_status
            };
            let arguments = row
                .try_get::<String, _>("arguments_sealed")
                .ok()
                .filter(|sealed| !sealed.is_empty())
                .and_then(|sealed| open_arguments(secret, &sealed))
                .map(|value| redact_arguments(&value));
            json!({
                "id": row.try_get::<String, _>("id").unwrap_or_default(),
                "tenant_id": row.try_get::<String, _>("tenant_id").unwrap_or_default(),
                "project_id": row.try_get::<String, _>("project_id").unwrap_or_default(),
                "requester_id": row.try_get::<i64, _>("requester_id").ok(),
                "requester_username": row.try_get::<Option<String>, _>("requester_username").ok().flatten(),
                "capability": row.try_get::<String, _>("capability").unwrap_or_default(),
                "plugin_key": row.try_get::<String, _>("plugin_key").unwrap_or_default(),
                "installation_id": row.try_get::<Option<String>, _>("installation_id").ok().flatten(),
                "arguments_hash": row.try_get::<String, _>("arguments_hash").unwrap_or_default(),
                "arguments": arguments,
                "status": status,
                "reason": row.try_get::<String, _>("reason").unwrap_or_default(),
                "approved_by": row.try_get::<Option<i64>, _>("approved_by").ok().flatten(),
                "decided_by_username": row.try_get::<Option<String>, _>("decided_by_username").ok().flatten(),
                "created_at": row.try_get::<Option<String>, _>("created_at").ok().flatten(),
                "expires_at": expires_at,
                "approved_at": row.try_get::<Option<String>, _>("approved_at").ok().flatten(),
                "consumed_at": row.try_get::<Option<String>, _>("consumed_at").ok().flatten(),
            })
        })
        .collect();
    Json(json!({"count": results.len(), "results": results})).into_response()
}

#[derive(Deserialize, Default)]
pub struct DecisionBody {
    #[serde(default)]
    reason: String,
}

pub async fn approve(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, approval_id)): Path<(String, String)>,
    Json(body): Json<DecisionBody>,
) -> Response {
    decide(state, headers, tenant_id, approval_id, body, true).await
}

pub async fn reject(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, approval_id)): Path<(String, String)>,
    Json(body): Json<DecisionBody>,
) -> Response {
    decide(state, headers, tenant_id, approval_id, body, false).await
}

async fn decide(
    state: AppState,
    headers: HeaderMap,
    tenant_id: String,
    approval_id: String,
    body: DecisionBody,
    approve_request: bool,
) -> Response {
    let user = match crate::billing_api::require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let role = match crate::tenancy::tenant_role(pool, &tenant_id, user.id).await {
        Ok(Some(role)) => role,
        Ok(None) => return not_found("Tenant not found."),
        Err(error) => return database_error_message(error),
    };
    if role != "owner" && role != "admin" {
        return forbidden("Tenant administrator permission required.");
    }
    if body.reason.len() > 500 {
        return bad_request("reason must be at most 500 characters.");
    }
    let target_status = if approve_request {
        "approved"
    } else {
        "rejected"
    };
    let row = sqlx::query(
        "SELECT requester_id, status, CAST(expires_at AS TEXT) AS expires_at FROM core_capabilityapproval \
         WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?",
    )
    .bind(&approval_id)
    .bind(&tenant_id)
    .fetch_optional(pool)
    .await;
    let row = match row {
        Ok(Some(row)) => row,
        Ok(None) => return not_found("Capability approval not found."),
        Err(error) => return database_error(error),
    };
    if row.try_get::<i64, _>("requester_id").ok() == Some(user.id) {
        return forbidden("A different tenant administrator must decide this capability call.");
    }
    if row.try_get::<String, _>("status").ok().as_deref() != Some("pending") {
        return conflict("This capability approval is no longer pending.");
    }
    let expires_at: String = row.try_get("expires_at").unwrap_or_default();
    if expires_at <= now_text() {
        return conflict("This capability approval has expired.");
    }
    let now = now_text();
    let updated = sqlx::query(
        "UPDATE core_capabilityapproval SET status = ?, reason = ?, approved_by = ?, approved_at = ? \
         WHERE CAST(id AS TEXT) = ? AND status = 'pending'",
    )
    .bind(target_status)
    .bind(body.reason.trim())
    .bind(user.id)
    .bind(&now)
    .bind(&approval_id)
    .execute(pool)
    .await;
    match updated {
        Ok(result) if result.rows_affected() == 1 => {}
        Ok(_) => return conflict("This capability approval is no longer pending."),
        Err(error) => return database_error(error),
    }
    notify_requester(
        pool,
        &tenant_id,
        &approval_id,
        row.try_get::<i64, _>("requester_id").unwrap_or_default(),
        approve_request,
        body.reason.trim(),
    )
    .await;
    if let Some(url) = state.config.database_url.as_deref() {
        let event = if approve_request {
            "capability.approval.approved"
        } else {
            "capability.approval.rejected"
        };
        let record = crate::audit::record_event(
            pool,
            url,
            AuditEvent {
                tenant_id: Some(&tenant_id),
                project_id: None,
                event_type: event,
                resource_type: "capability_approval",
                resource_id: &approval_id,
                outcome: "success",
                actor_id: Some(user.id),
                request_id: "",
                remote_addr: None,
                user_agent: "capability-approval-api",
                metadata: json!({"reason": body.reason.trim()}),
            },
        )
        .await;
        if let Err(error) = record {
            tracing::warn!(%error, "capability approval audit event failed");
        }
    }
    Json(json!({"id": approval_id, "status": target_status})).into_response()
}

async fn notify_approvers(
    pool: &AnyPool,
    tenant_id: &str,
    project_id: &str,
    requester_id: i64,
    capability: &str,
) {
    let approvers = sqlx::query_scalar::<_, i64>(
        "SELECT CAST(user_id AS BIGINT) FROM core_tenantmembership \
         WHERE CAST(tenant_id AS TEXT) = ? AND role IN ('owner', 'admin') \
         AND CAST(user_id AS BIGINT) <> ?",
    )
    .bind(tenant_id)
    .bind(requester_id)
    .fetch_all(pool)
    .await;
    let approvers = match approvers {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "could not resolve capability approvers");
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
                kind: "capability.approval.requested",
                title: "High-risk capability awaiting approval",
                body: capability,
                link: "/management?tab=governance",
            },
        )
        .await
        {
            tracing::warn!(%error, user_id, "capability approval notification failed");
        }
    }
}

async fn notify_requester(
    pool: &AnyPool,
    tenant_id: &str,
    approval_id: &str,
    requester_id: i64,
    approved: bool,
    reason: &str,
) {
    if requester_id <= 0 {
        return;
    }
    let (kind, title) = if approved {
        ("capability.approval.approved", "Capability call approved")
    } else {
        ("capability.approval.rejected", "Capability call rejected")
    };
    if let Err(error) = crate::inbox_api::record(
        pool,
        crate::inbox_api::Notice {
            tenant_id,
            project_id: None,
            user_id: requester_id,
            kind,
            title,
            body: if reason.is_empty() {
                approval_id
            } else {
                reason
            },
            link: "/management?tab=governance",
        },
    )
    .await
    {
        tracing::warn!(%error, requester_id, "capability approval result notification failed");
    }
}

fn bad_request(message: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"detail": message}))).into_response()
}

fn forbidden(message: &str) -> Response {
    (StatusCode::FORBIDDEN, Json(json!({"detail": message}))).into_response()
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

fn database_error_message(message: String) -> Response {
    tracing::error!(%message, "capability approval tenant lookup failed");
    unavailable()
}

fn database_error(error: sqlx::Error) -> Response {
    tracing::error!(%error, "capability approval database operation failed");
    unavailable()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argument_hashes_are_stable_across_object_order() {
        let first = json!({"a": 1, "b": {"y": 2, "x": [3, 4]}});
        let second = json!({"b": {"x": [3, 4], "y": 2}, "a": 1});
        assert_eq!(arguments_hash(&first), arguments_hash(&second));
        assert_ne!(arguments_hash(&first), arguments_hash(&json!({"a": 2})));
    }

    async fn approval_pool() -> AnyPool {
        sqlx::any::install_default_drivers();
        let pool = sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE core_capabilityapproval (id VARCHAR(64) PRIMARY KEY, tenant_id VARCHAR(64) NOT NULL, project_id VARCHAR(64) NOT NULL, requester_id BIGINT NOT NULL, capability VARCHAR(120) NOT NULL, plugin_key VARCHAR(120) NOT NULL, installation_id VARCHAR(64), arguments_hash CHAR(64) NOT NULL, arguments_sealed TEXT NOT NULL DEFAULT '', status VARCHAR(24) NOT NULL, reason TEXT NOT NULL DEFAULT '', approved_by BIGINT, created_at TIMESTAMP NOT NULL, expires_at TIMESTAMP NOT NULL, approved_at TIMESTAMP, consumed_at TIMESTAMP)",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    #[test]
    fn approval_arguments_are_sealed_and_secret_fields_are_redacted() {
        let arguments = json!({"target": "node-1", "api_token": "super-secret"});
        let sealed = seal_arguments(Some("test-secret-key-0123456789abcdef"), &arguments);
        assert!(!sealed.is_empty());
        assert!(!sealed.contains("super-secret"));
        let opened = open_arguments(Some("test-secret-key-0123456789abcdef"), &sealed).unwrap();
        assert_eq!(opened["target"], "node-1");
        assert_eq!(redact_arguments(&opened)["api_token"], "***");
        assert!(open_arguments(Some("another-secret-key-0123456789"), &sealed).is_none());
        assert!(seal_arguments(None, &arguments).is_empty());
    }

    #[tokio::test]
    async fn an_approved_matching_call_is_consumed_without_resending_the_id() {
        let pool = approval_pool().await;
        let hash = arguments_hash(&json!({"target": "node-1"}));
        let denied = authorize_high_risk(
            &pool,
            "tenant",
            "project",
            7,
            "metal3.reboot",
            "metal3",
            "install-1",
            &hash,
            &json!({"target": "node-1"}),
            Some("test-secret-key-0123456789abcdef"),
            "",
        )
        .await
        .err()
        .unwrap();
        let id = denied.data["approval_id"].as_str().unwrap().to_string();
        sqlx::query("UPDATE core_capabilityapproval SET status = 'approved', approved_by = 8, approved_at = ? WHERE id = ?")
            .bind(now_text())
            .bind(&id)
            .execute(&pool)
            .await
            .unwrap();
        authorize_high_risk(
            &pool,
            "tenant",
            "project",
            7,
            "metal3.reboot",
            "metal3",
            "install-1",
            &hash,
            &json!({"target": "node-1"}),
            Some("test-secret-key-0123456789abcdef"),
            "",
        )
        .await
        .expect("a matching approved call is consumed");
        let replay = authorize_high_risk(
            &pool,
            "tenant",
            "project",
            7,
            "metal3.reboot",
            "metal3",
            "install-1",
            &hash,
            &json!({"target": "node-1"}),
            Some("test-secret-key-0123456789abcdef"),
            "",
        )
        .await
        .err()
        .expect("the consumed approval cannot be replayed");
        assert_eq!(replay.data["code"], "APPROVAL_REQUIRED");
    }

    #[tokio::test]
    async fn high_risk_calls_require_a_bound_approval() {
        let pool = approval_pool().await;
        let hash = arguments_hash(&json!({"target": "node-1"}));
        let denied = authorize_high_risk(
            &pool,
            "tenant",
            "project",
            7,
            "metal3.reboot",
            "metal3",
            "install-1",
            &hash,
            &json!({"target": "node-1"}),
            Some("test-secret-key-0123456789abcdef"),
            "",
        )
        .await
        .err()
        .expect("first call must request approval");
        assert_eq!(denied.data["code"], "APPROVAL_REQUIRED");
        let id = denied.data["approval_id"].as_str().unwrap().to_string();
        sqlx::query(
            "UPDATE core_capabilityapproval SET status = 'approved', approved_by = 8, approved_at = ? WHERE id = ?",
        )
        .bind(now_text())
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
        authorize_high_risk(
            &pool,
            "tenant",
            "project",
            7,
            "metal3.reboot",
            "metal3",
            "install-1",
            &hash,
            &json!({"target": "node-1"}),
            Some("test-secret-key-0123456789abcdef"),
            &id,
        )
        .await
        .expect("approved call executes once");
        let second = authorize_high_risk(
            &pool,
            "tenant",
            "project",
            7,
            "metal3.reboot",
            "metal3",
            "install-1",
            &hash,
            &json!({"target": "node-1"}),
            Some("test-secret-key-0123456789abcdef"),
            &id,
        )
        .await
        .err()
        .expect("consumed approval cannot be replayed");
        assert_eq!(second.data["code"], "APPROVAL_NOT_APPROVED");
        let mismatch = authorize_high_risk(
            &pool,
            "tenant",
            "project",
            7,
            "metal3.reboot",
            "metal3",
            "install-1",
            &arguments_hash(&json!({"target": "node-2"})),
            &json!({"target": "node-2"}),
            Some("test-secret-key-0123456789abcdef"),
            &id,
        )
        .await
        .err();
        // The approval is already consumed, but a different body must never match it.
        assert_eq!(mismatch.unwrap().data["code"], "APPROVAL_MISMATCH");
    }
}
