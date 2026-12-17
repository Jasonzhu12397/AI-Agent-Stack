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
             'target.network.fabric.apply', 'target.network.fabric.status') \
         ORDER BY created_at DESC LIMIT 1000"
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

    let mut latest: BTreeMap<String, Value> = BTreeMap::new();
    for row in &rows {
        let node_id = row.try_get::<String, _>("node_id").unwrap_or_default();
        if latest.contains_key(&node_id) {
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
            .get("network_fabric_deployment_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        if payload_id != deployment_id && result_id != deployment_id {
            continue;
        }
        let status = row.try_get::<String, _>("status").unwrap_or_default();
        let command_type = row.try_get::<String, _>("command_type").unwrap_or_default();
        let output = result.as_object();
        let gate = output
            .and_then(|output| output.get("network_fabric_deployment_gate_ready"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mode = output
            .and_then(|output| output.get("network_fabric_mode"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let missing = output
            .and_then(|output| output.get("bgp_missing_peers"))
            .cloned()
            .unwrap_or_else(|| json!([]));
        let sessions = output
            .and_then(|output| output.get("bgp_sessions"))
            .cloned()
            .unwrap_or_else(|| json!([]));
        latest.insert(
            node_id.clone(),
            json!({
                "node_id": node_id,
                "node_name": node_names.get(&node_id).cloned().unwrap_or_default(),
                "command_id": row.try_get::<String, _>("id").unwrap_or_default(),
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
                "bgp_missing_peers": missing,
                "bgp_sessions": sessions,
                "bgp_observation_error": output
                    .and_then(|output| output.get("bgp_observation_error"))
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                "bgp_preflight": output
                    .and_then(|output| output.get("bgp_preflight"))
                    .cloned()
                    .unwrap_or_else(|| json!({})),
                "plan_sha256": output
                    .and_then(|output| output.get("network_fabric_plan_sha256"))
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                "change_approval_id": output
                    .and_then(|output| output.get("network_fabric_change_approval_id"))
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                "error_code": error
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                "finished_at": row.try_get::<String, _>("finished_at").unwrap_or_default(),
            }),
        );
    }

    let nodes: Vec<Value> = latest.into_values().collect();
    Json(json!({
        "deployment_id": deployment_id,
        "node_count": nodes.len(),
        "nodes": nodes,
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
