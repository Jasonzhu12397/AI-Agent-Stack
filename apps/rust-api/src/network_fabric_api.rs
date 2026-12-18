//! Read-only aggregation for Network Fabric deployments.
//!
//! The browser used to fan out one `target.network.fabric.status` command per
//! Target Agent and poll each of them separately. A deployment has to be
//! inspectable as one unit: this endpoint joins the latest plan/apply/status
//! command per node for a given deployment id and returns the recorded gate.

use std::collections::BTreeMap;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use sqlx::Row;

use crate::proxy::AppState;

fn error(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({"error": {"code": code}}))).into_response()
}

fn database_error(detail: String) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({"error": {"code": "DATABASE_ERROR", "detail": detail}})),
    )
        .into_response()
}

fn valid_deployment_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// `GET /api/v1/tenants/{tenant_id}/projects/{project_id}/network-fabric/deployments/{deployment_id}/`
pub async fn deployment_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id, deployment_id)): Path<(String, String, String)>,
) -> Response {
    let user = match crate::billing_api::require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "IDENTITY_POOL_UNAVAILABLE");
    };
    if !valid_deployment_id(&deployment_id) {
        return error(
            StatusCode::BAD_REQUEST,
            "NETWORK_FABRIC_DEPLOYMENT_ID_INVALID",
        );
    }
    if let Err(response) =
        crate::agent_runtime_api::tenant_project_scope(pool, &tenant_id, &project_id, user.id).await
    {
        return response;
    }
    let finished = if crate::agent_runtime_api::is_postgres(&state) {
        "to_char(finished_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS') AS finished_at"
    } else {
        "strftime('%Y-%m-%d %H:%M:%S', finished_at) AS finished_at"
    };
    let sql = format!(
        "SELECT CAST(id AS TEXT) AS id, CAST(node_id AS TEXT) AS node_id, command_type, \
         CAST(payload AS TEXT) AS payload_text, status, CAST(result AS TEXT) AS result_text, \
         CAST(error AS TEXT) AS error_text, {finished} \
         FROM core_agentcommand \
         WHERE CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ? \
           AND command_type IN ('target.network.fabric.plan', \
             'target.network.fabric.apply', 'target.network.fabric.status', \
             'target.network.fabric.switch.apply', 'target.network.fabric.switch.status') \
         ORDER BY created_at DESC LIMIT 5000"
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
    let node_names: BTreeMap<String, String> = match sqlx::query(
        "SELECT CAST(id AS TEXT) AS id, name FROM core_agentnode \
         WHERE CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ?",
    )
    .bind(&tenant_id)
    .bind(&project_id)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows
            .iter()
            .map(|row| {
                (
                    row.try_get::<String, _>("id").unwrap_or_default(),
                    row.try_get::<String, _>("name").unwrap_or_default(),
                )
            })
            .collect(),
        Err(error) => return database_error(error.to_string()),
    };

    let mut latest_fabric: BTreeMap<String, Value> = BTreeMap::new();
    let mut latest_switch: BTreeMap<String, Value> = BTreeMap::new();
    for row in &rows {
        let node_id = row.try_get::<String, _>("node_id").unwrap_or_default();
        let command_type = row.try_get::<String, _>("command_type").unwrap_or_default();
        let is_switch = command_type.starts_with("target.network.fabric.switch.");
        if (is_switch && latest_switch.contains_key(&node_id))
            || (!is_switch && latest_fabric.contains_key(&node_id))
        {
            continue;
        }
        let payload: Value = row
            .try_get::<String, _>("payload_text")
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(Value::Null);
        let result: Value = row
            .try_get::<String, _>("result_text")
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(Value::Null);
        let error: Value = row
            .try_get::<String, _>("error_text")
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(Value::Null);
        let payload_id = payload
            .get("deployment_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        let result_id = result
            .get(if is_switch {
                "switch_bgp_deployment_id"
            } else {
                "network_fabric_deployment_id"
            })
            .and_then(Value::as_str)
            .unwrap_or("");
        if payload_id != deployment_id && result_id != deployment_id {
            continue;
        }
        let status = row.try_get::<String, _>("status").unwrap_or_default();
        let output = result.as_object();
        let command_id = row.try_get::<String, _>("id").unwrap_or_default();
        let finished_at = row.try_get::<String, _>("finished_at").unwrap_or_default();
        let error_code = error.get("code").and_then(Value::as_str).unwrap_or("");
        if is_switch {
            let fleet_devices = output
                .and_then(|output| output.get("switch_fabric_devices"))
                .cloned()
                .unwrap_or_else(|| json!([]));
            let fleet_device_list = fleet_devices.as_array().cloned().unwrap_or_default();
            let fleet_missing: Vec<Value> = fleet_device_list
                .iter()
                .flat_map(|device| {
                    device
                        .get("switch_bgp_missing_peers")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                })
                .collect();
            let fleet_sessions: Vec<Value> = fleet_device_list
                .iter()
                .flat_map(|device| {
                    device
                        .get("switch_bgp_sessions")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                })
                .collect();
            let fleet_verified = output
                .and_then(|output| output.get("switch_fabric_verified"))
                .and_then(Value::as_bool);
            let legacy_verified = output
                .and_then(|output| output.get("switch_bgp_verified"))
                .and_then(Value::as_bool);
            let verified = fleet_verified.or(legacy_verified).unwrap_or(false);
            let fleet_gate_ready = output
                .and_then(|output| output.get("switch_fabric_gate_ready"))
                .and_then(Value::as_bool);
            let legacy_gate_ready = output
                .and_then(|output| output.get("switch_bgp_gate_ready"))
                .and_then(Value::as_bool);
            let gate_ready = fleet_gate_ready.or(legacy_gate_ready).unwrap_or(verified);
            let fleet_mode = output
                .and_then(|output| output.get("switch_fabric_mode"))
                .and_then(Value::as_str);
            let legacy_mode = output
                .and_then(|output| output.get("switch_bgp_mode"))
                .and_then(Value::as_str);
            let fleet_failure = output
                .and_then(|output| output.get("switch_fabric_failure_code"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let legacy_observation = output
                .and_then(|output| output.get("switch_bgp_observation_error"))
                .and_then(Value::as_str)
                .unwrap_or("");
            latest_switch.insert(
                node_id,
                json!({
                    "command_id": command_id,
                    "command_type": command_type,
                    "command_status": status,
                    "mode": fleet_mode.or(legacy_mode).unwrap_or(""),
                    "vendor": output
                        .and_then(|output| output.get("switch_bgp_vendor"))
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                    "verified": verified,
                    "gate_ready": gate_ready,
                    "missing_peers": if fleet_device_list.is_empty() {
                        output
                            .and_then(|output| output.get("switch_bgp_missing_peers"))
                            .cloned()
                            .unwrap_or_else(|| json!([]))
                    } else {
                        json!(fleet_missing)
                    },
                    "sessions": if fleet_device_list.is_empty() {
                        output
                            .and_then(|output| output.get("switch_bgp_sessions"))
                            .cloned()
                            .unwrap_or_else(|| json!([]))
                    } else {
                        json!(fleet_sessions)
                    },
                    "devices": fleet_devices,
                    "device_count": fleet_device_list.len(),
                    "failed_device": output
                        .and_then(|output| output.get("switch_fabric_failed_device"))
                        .cloned()
                        .unwrap_or(Value::Null),
                    "observation_error": if fleet_failure.is_empty() {
                        legacy_observation
                    } else {
                        fleet_failure
                    },
                    "config_sha256": output
                        .and_then(|output| output.get("switch_bgp_config_sha256"))
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                    "change_approval_id": output
                        .and_then(|output| output.get("switch_bgp_change_approval_id"))
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                    "error_code": error_code,
                    "finished_at": finished_at,
                }),
            );
            continue;
        }
        let gate = output
            .and_then(|output| output.get("network_fabric_deployment_gate_ready"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mode = output
            .and_then(|output| output.get("network_fabric_mode"))
            .and_then(Value::as_str)
            .unwrap_or("");
        latest_fabric.insert(
            node_id,
            json!({
                "command_id": command_id,
                "command_type": command_type,
                "command_status": status,
                "mode": mode,
                "deployment_gate_ready": gate,
                "addon_ready": output
                    .and_then(|output| output.get("network_fabric_addon_ready"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                "bgp_verified": output
                    .and_then(|output| output.get("bgp_verified"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                "bgp_missing_peers": output
                    .and_then(|output| output.get("bgp_missing_peers"))
                    .cloned()
                    .unwrap_or_else(|| json!([])),
                "missing_bgp_peer_resources": output
                    .and_then(|output| output.get("network_fabric_missing_bgp_peer_resources"))
                    .cloned()
                    .unwrap_or_else(|| json!([])),
                "missing_bfd_profiles": output
                    .and_then(|output| output.get("network_fabric_missing_bfd_profiles"))
                    .cloned()
                    .unwrap_or_else(|| json!([])),
                "missing_bfd_sessions": output
                    .and_then(|output| output.get("network_fabric_missing_bfd_sessions"))
                    .cloned()
                    .unwrap_or_else(|| json!([])),
                "bgp_sessions": output
                    .and_then(|output| output.get("bgp_sessions"))
                    .cloned()
                    .unwrap_or_else(|| json!([])),
                "bgp_observation_error": output
                    .and_then(|output| output.get("bgp_observation_error"))
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                "bgp_preflight": output
                    .and_then(|output| output.get("bgp_preflight"))
                    .cloned()
                    .unwrap_or_else(|| json!({})),
                "load_balancer_services": output
                    .and_then(|output| output.get("network_fabric_load_balancer_services"))
                    .cloned()
                    .unwrap_or_else(|| json!([])),
                "load_balancer_pending_services": output
                    .and_then(|output| output.get("network_fabric_load_balancer_pending_services"))
                    .cloned()
                    .unwrap_or_else(|| json!([])),
                "metallb_pools": output
                    .and_then(|output| output.get("network_fabric_pools"))
                    .cloned()
                    .unwrap_or_else(|| json!([])),
                "metallb_advertisements": output
                    .and_then(|output| output.get("network_fabric_advertisements"))
                    .cloned()
                    .unwrap_or_else(|| json!([])),
                "metallb_bgp_peers": output
                    .and_then(|output| output.get("network_fabric_bgp_peers"))
                    .cloned()
                    .unwrap_or_else(|| json!([])),
                "metallb_bfd_profiles": output
                    .and_then(|output| output.get("network_fabric_bfd_profiles"))
                    .cloned()
                    .unwrap_or_else(|| json!([])),
                "frr_node_states": output
                    .and_then(|output| output.get("network_fabric_frr_node_states"))
                    .cloned()
                    .unwrap_or_else(|| json!([])),
                "unadvertised_load_balancer_services": output
                    .and_then(|output| output.get("network_fabric_unadvertised_load_balancer_services"))
                    .cloned()
                    .unwrap_or_else(|| json!([])),
                "plan_sha256": output
                    .and_then(|output| output.get("network_fabric_plan_sha256"))
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                "change_approval_id": output
                    .and_then(|output| output.get("network_fabric_change_approval_id"))
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                "error_code": error_code,
                "finished_at": finished_at,
            }),
        );
    }

    let mut node_ids: Vec<String> = latest_fabric
        .keys()
        .chain(latest_switch.keys())
        .cloned()
        .collect();
    node_ids.sort();
    node_ids.dedup();
    let nodes: Vec<Value> = node_ids
        .into_iter()
        .map(|node_id| {
            json!({
                "node_id": node_id,
                "node_name": node_names.get(&node_id).cloned().unwrap_or_default(),
                "fabric": latest_fabric.get(&node_id).cloned().unwrap_or(Value::Null),
                "switch_bgp": latest_switch.get(&node_id).cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    Json(json!({
        "deployment_id": deployment_id,
        "node_count": nodes.len(),
        "nodes": nodes,
    }))
    .into_response()
}

/// `POST /api/v1/tenants/{tenant_id}/projects/{project_id}/network-fabric/switch-credentials/`
///
/// The browser sends the switch password once. It is sealed with the platform
/// key and stored as a credential reference; the command payload only carries
/// `plugin://<id>` and the agent receives the plaintext at claim time.
pub async fn create_switch_credential(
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
        return error(StatusCode::SERVICE_UNAVAILABLE, "IDENTITY_POOL_UNAVAILABLE");
    };
    let scope =
        crate::agent_runtime_api::tenant_project_scope(pool, &tenant_id, &project_id, user.id)
            .await;
    if let Err(response) = scope {
        return response;
    }
    let Some(secret) = state.config.platform_secret_key.as_deref() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "PLATFORM_SECRET_KEY_UNAVAILABLE",
        );
    };
    let password = payload
        .get("password")
        .and_then(Value::as_str)
        .unwrap_or("");
    if password.is_empty() || password.len() > 4096 || password.contains('\0') {
        return error(
            StatusCode::BAD_REQUEST,
            "NETWORK_FABRIC_SWITCH_MANAGEMENT_PASSWORD_INVALID",
        );
    }
    let sealed = match crate::plugin_studio_api::seal_scope(
        secret,
        "network-fabric-switch-credential",
        password,
    ) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let credential_id = uuid::Uuid::new_v4().simple().to_string();
    let now = if crate::agent_runtime_api::is_postgres(&state) {
        "NOW()"
    } else {
        "datetime('now')"
    };
    let insert = format!(
        "INSERT INTO core_agentplugincredential (id, tenant_id, created_by_id, name, sealed_value, created_at) \
         VALUES (?, ?, ?, 'Network Fabric switch credential', ?, {now})"
    );
    if let Err(value) = sqlx::query(sqlx::AssertSqlSafe(insert))
        .bind(&credential_id)
        .bind(&tenant_id)
        .bind(user.id)
        .bind(&sealed)
        .execute(pool)
        .await
    {
        return database_error(value.to_string());
    }
    Json(json!({
        "credential_ref": format!("plugin://{credential_id}"),
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::valid_deployment_id;

    #[test]
    fn deployment_id_accepts_the_same_charset_as_the_command_contract() {
        assert!(valid_deployment_id("nf-prod-2026.12"));
        assert!(valid_deployment_id("0a1b"));
    }

    #[test]
    fn deployment_id_rejects_empty_traversal_and_overlong_values() {
        assert!(!valid_deployment_id(""));
        assert!(!valid_deployment_id("../etc"));
        assert!(!valid_deployment_id("-leading-dash"));
        assert!(!valid_deployment_id(&"a".repeat(129)));
    }
}
