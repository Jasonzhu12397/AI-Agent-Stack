#![allow(clippy::result_large_err)]

//! Native cluster deployment read surface.

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};
use sqlx::Row;
use std::collections::HashMap;

use crate::proxy::AppState;

fn fail(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({"detail": message, "code": code}))).into_response()
}

fn column(state: &AppState, alias: &str, name: &str) -> String {
    let postgres = state
        .config
        .database_url
        .as_deref()
        .is_some_and(|url| url.starts_with("postgres"));
    if postgres {
        format!("to_char({alias}.{name} AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')")
    } else {
        format!("strftime('%Y-%m-%d %H:%M:%S', {alias}.{name})")
    }
}

fn json_text(state: &AppState) -> bool {
    state
        .config
        .database_url
        .as_deref()
        .is_some_and(|url| url.starts_with("postgres"))
}

fn parse_json(value: Option<String>) -> Value {
    value
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null)
}

pub(crate) fn network_spec_version(spec: &Value) -> i64 {
    let version = if let Some(nested) = spec.get("network_spec") {
        nested.get("network_spec_version")
    } else {
        spec.get("network_spec_version")
    };
    version
        .and_then(Value::as_i64)
        .filter(|value| *value >= 1)
        .unwrap_or(1)
}

pub(crate) fn network_spec_migration(spec: &Value) -> Value {
    if !spec.is_object() {
        return Value::Null;
    }
    let version = network_spec_version(spec);
    if version >= 2 {
        return Value::Null;
    }
    json!({
        "code": "NETWORK_SPEC_LEGACY",
        "version": version,
        "current_version": 2,
        "detail": "This deployment was planned before VLAN sub-interfaces were modelled. Its network spec still names the physical interface, which is not what a re-plan would produce. Re-plan the cluster from the current profile before re-running installation.",
    })
}

/// `GET /api/v1/tenants/{tenant}/projects/{project}/cluster-deployments/`
pub async fn list_deployments(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
) -> Response {
    let user = match crate::billing_api::require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            "Database unavailable.",
        );
    };
    if !matches!(
        crate::tenancy::project_access(pool, &tenant_id, &project_id, user.id).await,
        Ok(true)
    ) {
        return fail(StatusCode::NOT_FOUND, "NOT_FOUND", "Project not found.");
    }
    let created = column(&state, "deployment", "created_at");
    let updated = column(&state, "deployment", "updated_at");
    let started = column(&state, "deployment", "started_at");
    let finished = column(&state, "deployment", "finished_at");
    let text = |field: &str, alias: &str| {
        if json_text(&state) {
            format!("CAST({alias}.{field} AS TEXT)")
        } else {
            format!("{alias}.{field}")
        }
    };
    let sql = format!(
        "SELECT CAST(deployment.id AS TEXT) AS id, CAST(deployment.tenant_id AS TEXT) AS tenant_id, \
         CAST(deployment.project_id AS TEXT) AS project_id, deployment.cluster_name, \
         deployment.kubernetes_version, CAST(deployment.eph_node_id AS TEXT) AS eph_node_id, \
         CAST(deployment.target_node_id AS TEXT) AS target_node_id, deployment.status, \
         {} AS spec_text, {} AS plan_text, {} AS preflight_text, {} AS error_text, \
         {created} AS created, {updated} AS updated, {started} AS started, {finished} AS finished \
         FROM core_clusterdeployment deployment WHERE CAST(deployment.tenant_id AS TEXT) = ? \
         AND CAST(deployment.project_id AS TEXT) = ? ORDER BY deployment.created_at DESC, deployment.id DESC LIMIT 50",
        text("spec", "deployment"),
        text("plan_result", "deployment"),
        text("preflight_result", "deployment"),
        text("error", "deployment"),
    );
    let rows = match sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&tenant_id)
        .bind(&project_id)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(error) => {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "DATABASE_ERROR",
                &error.to_string(),
            )
        }
    };
    let results: Vec<Value> = rows
        .iter()
        .map(|row| {
            let spec = parse_json(row.try_get::<Option<String>, _>("spec_text").ok().flatten());
            let plan = parse_json(row.try_get::<Option<String>, _>("plan_text").ok().flatten());
            json!({
                "id": row.try_get::<String, _>("id").unwrap_or_default(),
                "tenant_id": row.try_get::<String, _>("tenant_id").unwrap_or_default(),
                "project_id": row.try_get::<String, _>("project_id").unwrap_or_default(),
                "cluster_name": row.try_get::<String, _>("cluster_name").unwrap_or_default(),
                "kubernetes_version": row.try_get::<String, _>("kubernetes_version").unwrap_or_default(),
                "eph_node_id": row.try_get::<String, _>("eph_node_id").unwrap_or_default(),
                "target_node_id": row.try_get::<Option<String>, _>("target_node_id").ok().flatten(),
                "status": row.try_get::<String, _>("status").unwrap_or_default(),
                "network_spec_status": {
                    "version": network_spec_version(&spec),
                    "current_version": 2,
                    "migration": network_spec_migration(&spec),
                },
                "spec": spec,
                "plan_result": plan,
                "preflight_result": parse_json(row.try_get::<Option<String>, _>("preflight_text").ok().flatten()),
                "cloud_control": plan.get("cloud_control").cloned().unwrap_or(Value::Null),
                "error": parse_json(row.try_get::<Option<String>, _>("error_text").ok().flatten()),
                "created_at": row.try_get::<Option<String>, _>("created").ok().flatten(),
                "updated_at": row.try_get::<Option<String>, _>("updated").ok().flatten(),
                "started_at": row.try_get::<Option<String>, _>("started").ok().flatten(),
                "finished_at": row.try_get::<Option<String>, _>("finished").ok().flatten(),
            })
        })
        .collect();
    Json(json!({"count": results.len(), "results": results})).into_response()
}

/// `GET /api/v1/cluster-deployments/{deployment_id}/`
pub async fn get_deployment(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(deployment_id): Path<String>,
) -> Response {
    let user = match crate::billing_api::require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            "Database unavailable.",
        );
    };
    let scope = sqlx::query(
        "SELECT CAST(tenant_id AS TEXT) AS tenant_id, CAST(project_id AS TEXT) AS project_id \
         FROM core_clusterdeployment WHERE CAST(id AS TEXT) = ? LIMIT 1",
    )
    .bind(&deployment_id)
    .fetch_optional(pool)
    .await;
    let (tenant_id, project_id) = match scope {
        Ok(Some(row)) => (
            row.try_get::<String, _>("tenant_id").unwrap_or_default(),
            row.try_get::<String, _>("project_id").unwrap_or_default(),
        ),
        Ok(None) => return fail(StatusCode::NOT_FOUND, "NOT_FOUND", "Not found."),
        Err(error) => {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "DATABASE_ERROR",
                &error.to_string(),
            )
        }
    };
    match crate::tenancy::project_access(pool, &tenant_id, &project_id, user.id).await {
        Ok(true) => {}
        Ok(false) => {
            return fail(
                StatusCode::FORBIDDEN,
                "PERMISSION_DENIED",
                "Project membership required.",
            )
        }
        Err(error) => return fail(StatusCode::INTERNAL_SERVER_ERROR, "DATABASE_ERROR", &error),
    }
    // Pull whatever the EPH reported since the last read before answering: a
    // stale snapshot was the normal case when only the sync buttons refreshed it.
    crate::cluster_sync_api::reconcile_deployment(
        &state,
        pool,
        &deployment_id,
        &tenant_id,
        &project_id,
    )
    .await;
    let created = column(&state, "deployment", "created_at");
    let updated = column(&state, "deployment", "updated_at");
    let started = column(&state, "deployment", "started_at");
    let finished = column(&state, "deployment", "finished_at");
    let text = |field: &str| {
        if json_text(&state) {
            format!("CAST(deployment.{field} AS TEXT)")
        } else {
            format!("deployment.{field}")
        }
    };
    let sql = format!(
        "SELECT CAST(deployment.id AS TEXT) AS id, CAST(deployment.tenant_id AS TEXT) AS tenant_id, \
         CAST(deployment.project_id AS TEXT) AS project_id, deployment.cluster_name, \
         deployment.kubernetes_version, CAST(deployment.eph_node_id AS TEXT) AS eph_node_id, \
         CAST(deployment.target_node_id AS TEXT) AS target_node_id, deployment.status, \
         {} AS spec_text, {} AS plan_text, {} AS preflight_text, {} AS error_text, \
         {created} AS created, {updated} AS updated, {started} AS started, {finished} AS finished \
         FROM core_clusterdeployment deployment WHERE CAST(deployment.id AS TEXT) = ? LIMIT 1",
        text("spec"),
        text("plan_result"),
        text("preflight_result"),
        text("error"),
    );
    let row = match sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&deployment_id)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return fail(StatusCode::NOT_FOUND, "NOT_FOUND", "Not found."),
        Err(error) => {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "DATABASE_ERROR",
                &error.to_string(),
            )
        }
    };
    let spec = parse_json(row.try_get::<Option<String>, _>("spec_text").ok().flatten());
    let plan = parse_json(row.try_get::<Option<String>, _>("plan_text").ok().flatten());
    let evidence = spec.get("network_evidence").and_then(Value::as_array);
    let evidence_status = match evidence {
        None => json!("missing"),
        Some(items) if items.is_empty() => json!("missing"),
        Some(items) => {
            let drift = network_evidence_drift(
                pool,
                crate::tenancy::is_postgres(&state),
                &project_id,
                items,
            )
            .await;
            if drift.is_empty() {
                json!({"status": "current", "drift": []})
            } else {
                json!({"status": "drift", "drift": drift})
            }
        }
    };
    Json(json!({
        "id": row.try_get::<String, _>("id").unwrap_or_default(),
        "tenant_id": row.try_get::<String, _>("tenant_id").unwrap_or_default(),
        "project_id": row.try_get::<String, _>("project_id").unwrap_or_default(),
        "cluster_name": row.try_get::<String, _>("cluster_name").unwrap_or_default(),
        "kubernetes_version": row.try_get::<String, _>("kubernetes_version").unwrap_or_default(),
        "eph_node_id": row.try_get::<String, _>("eph_node_id").unwrap_or_default(),
        "target_node_id": row.try_get::<Option<String>, _>("target_node_id").ok().flatten(),
        "status": row.try_get::<String, _>("status").unwrap_or_default(),
        "network_spec_status": {
            "version": network_spec_version(&spec),
            "current_version": 2,
            "migration": network_spec_migration(&spec),
        },
        "spec": spec,
        "plan_result": plan,
        "preflight_result": parse_json(row.try_get::<Option<String>, _>("preflight_text").ok().flatten()),
        "cloud_control": plan.get("cloud_control").cloned().unwrap_or(Value::Null),
        "error": parse_json(row.try_get::<Option<String>, _>("error_text").ok().flatten()),
        "created_at": row.try_get::<Option<String>, _>("created").ok().flatten(),
        "updated_at": row.try_get::<Option<String>, _>("updated").ok().flatten(),
        "started_at": row.try_get::<Option<String>, _>("started").ok().flatten(),
        "finished_at": row.try_get::<Option<String>, _>("finished").ok().flatten(),
        "network_evidence_status": evidence_status,
    }))
    .into_response()
}

const DEPLOYMENT_STAGES: [(&str, &str, &[&str]); 8] = [
    ("preflight", "Environment preflight", &["eph.preflight"]),
    (
        "eph-control-plane",
        "EPH single-node ready",
        &["eph.controlstack.apply"],
    ),
    (
        "metal3-bmh",
        "Metal3 / BMH registered",
        &["eph.metal3.bmh.apply", "eph.metal3.bmh.wait_ready"],
    ),
    (
        "target-control-plane",
        "Target control plane ready",
        &["eph.capi.cluster.apply", "eph.capi.cluster.wait_ready"],
    ),
    (
        "pivot-cleanup",
        "Pivot and EPH cleanup",
        &[
            "eph.target.agent.bootstrap",
            "target.capi.pivot",
            "target.metal3.verify_ownership",
            "target.eph.cleanup",
        ],
    ),
    (
        "workers",
        "Workers provisioned",
        &["target.worker.provision", "target.handoff.evaluate"],
    ),
    (
        "network-addons",
        "Network and addons ready",
        &["target.network.apply"],
    ),
    ("complete", "Deployment complete", &[]),
];

/// `GET /api/v1/cluster-deployments/{deployment_id}/progress/`
///
/// The server owns stage ordering and completion. The browser used to derive
/// all eight stages from a command page, which could label a deployment
/// complete from stale or partially loaded rows.
pub async fn get_deployment_progress(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(deployment_id): Path<String>,
) -> Response {
    let user = match crate::billing_api::require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            "Database unavailable.",
        );
    };
    let scope = sqlx::query(
        "SELECT CAST(tenant_id AS TEXT) AS tenant_id, CAST(project_id AS TEXT) AS project_id, status \
         FROM core_clusterdeployment WHERE CAST(id AS TEXT) = ? LIMIT 1",
    )
    .bind(&deployment_id)
    .fetch_optional(pool)
    .await;
    let (tenant_id, project_id, deployment_status) = match scope {
        Ok(Some(row)) => (
            row.try_get::<String, _>("tenant_id").unwrap_or_default(),
            row.try_get::<String, _>("project_id").unwrap_or_default(),
            row.try_get::<String, _>("status").unwrap_or_default(),
        ),
        Ok(None) => return fail(StatusCode::NOT_FOUND, "NOT_FOUND", "Not found."),
        Err(error) => {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "DATABASE_ERROR",
                &error.to_string(),
            )
        }
    };
    match crate::tenancy::project_access(pool, &tenant_id, &project_id, user.id).await {
        Ok(true) => {}
        Ok(false) => {
            return fail(
                StatusCode::FORBIDDEN,
                "PERMISSION_DENIED",
                "Project membership required.",
            )
        }
        Err(error) => return fail(StatusCode::INTERNAL_SERVER_ERROR, "DATABASE_ERROR", &error),
    }
    crate::cluster_sync_api::reconcile_deployment(
        &state,
        pool,
        &deployment_id,
        &tenant_id,
        &project_id,
    )
    .await;

    let created = column(&state, "command", "created_at");
    let started = column(&state, "command", "started_at");
    let finished = column(&state, "command", "finished_at");
    let sql = format!(
        "SELECT command_type, status, {created} AS created, {started} AS started, \
         {finished} AS finished FROM core_agentcommand command \
         WHERE CAST(deployment_id AS TEXT) = ? ORDER BY created_at DESC, id DESC LIMIT 200"
    );
    let rows = match sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(&deployment_id)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(error) => {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "DATABASE_ERROR",
                &error.to_string(),
            )
        }
    };
    let mut latest: HashMap<String, Value> = HashMap::new();
    for row in &rows {
        let command_type = row.try_get::<String, _>("command_type").unwrap_or_default();
        latest.entry(command_type).or_insert_with(|| {
            json!({
                "command_type": row.try_get::<String, _>("command_type").unwrap_or_default(),
                "status": row.try_get::<String, _>("status").unwrap_or_default(),
                "created_at": row.try_get::<Option<String>, _>("created").ok().flatten(),
                "started_at": row.try_get::<Option<String>, _>("started").ok().flatten(),
                "finished_at": row.try_get::<Option<String>, _>("finished").ok().flatten(),
            })
        });
    }

    let network = latest.get("target.network.apply");
    let handoff = latest.get("target.handoff.evaluate");
    let network_done = network.is_some_and(|item| item["status"] == "succeeded");
    let network_at = network
        .and_then(|item| {
            item["finished_at"]
                .as_str()
                .or_else(|| item["created_at"].as_str())
        })
        .unwrap_or("");
    let handoff_done = handoff.is_some_and(|item| {
        item["status"] == "succeeded"
            && item["finished_at"]
                .as_str()
                .or_else(|| item["created_at"].as_str())
                .is_some_and(|at| at > network_at)
    });
    let terminal_success = ["ready", "completed", "succeeded", "active"]
        .contains(&deployment_status.to_lowercase().as_str());
    let completed = terminal_success || (network_done && handoff_done);
    let terminal_failure = ["failed", "error"].contains(&deployment_status.to_lowercase().as_str());

    let mut stage_values = Vec::new();
    let mut succeeded_count = 0usize;
    let mut current_stage: Option<String> = None;
    for (id, title, actions) in DEPLOYMENT_STAGES {
        let commands: Vec<Value> = actions
            .iter()
            .filter_map(|action| latest.get(*action).cloned())
            .collect();
        let failed = commands.iter().any(|command| command["status"] == "failed");
        let active = commands.iter().any(|command| {
            matches!(
                command["status"].as_str(),
                Some("queued" | "running" | "waiting_approval")
            )
        });
        let all_succeeded = !actions.is_empty()
            && actions.iter().all(|action| {
                latest
                    .get(*action)
                    .is_some_and(|command| command["status"] == "succeeded")
            });
        let status = if completed {
            "succeeded"
        } else if failed {
            "failed"
        } else if active {
            "running"
        } else if all_succeeded {
            "succeeded"
        } else if !commands.is_empty() || (id == "complete" && network_done) {
            "running"
        } else {
            "queued"
        };
        if status == "succeeded" {
            succeeded_count += 1;
        }
        if matches!(status, "running" | "failed") && current_stage.is_none() {
            current_stage = Some(id.to_string());
        }
        stage_values.push(json!({
            "id": id,
            "title": title,
            "status": status,
            "actions": actions,
            "commands": commands,
        }));
    }
    let percent = if completed {
        100
    } else {
        ((succeeded_count * 100 + DEPLOYMENT_STAGES.len() / 2) / DEPLOYMENT_STAGES.len()) as u16
    };
    let overall = if completed {
        "succeeded"
    } else if terminal_failure || stage_values.iter().any(|stage| stage["status"] == "failed") {
        "failed"
    } else if stage_values
        .iter()
        .any(|stage| stage["status"] == "running")
    {
        "running"
    } else {
        "queued"
    };
    Json(json!({
        "deployment_id": deployment_id,
        "status": overall,
        "deployment_status": deployment_status,
        "percent": percent,
        "completed": completed,
        "current_stage": current_stage,
        "stages": stage_values,
    }))
    .into_response()
}

pub(crate) async fn network_evidence_drift(
    pool: &sqlx::AnyPool,
    postgres: bool,
    project_id: &str,
    evidence: &[Value],
) -> Vec<Value> {
    let observed = crate::sqldialect::timestamp_millis(postgres, "observed_at");
    let machine_sql = format!(
        "SELECT inventory_revision, {observed} AS observed \
         FROM core_agentmachine WHERE CAST(project_id AS TEXT) = ? AND CAST(id AS TEXT) = ? LIMIT 1"
    );
    let mut drift = Vec::new();
    for item in evidence {
        let Some(object) = item.as_object() else {
            drift.push(json!({"machine_id": Value::Null, "code": "NETWORK_EVIDENCE_INVALID"}));
            continue;
        };
        let machine_id = object.get("machine_id").and_then(Value::as_str);
        let Some(machine_id) = machine_id else {
            drift.push(json!({"machine_id": Value::Null, "code": "NETWORK_EVIDENCE_INVALID"}));
            continue;
        };
        let machine = sqlx::query(sqlx::AssertSqlSafe(machine_sql.clone()))
            .bind(project_id)
            .bind(machine_id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten();
        let Some(machine) = machine else {
            drift.push(
                json!({"machine_id": machine_id, "code": "NETWORK_EVIDENCE_MACHINE_MISSING"}),
            );
            continue;
        };
        let current_revision = machine.try_get::<i64, _>("inventory_revision").unwrap_or(0);
        let expected_revision = object.get("inventory_revision").and_then(Value::as_i64);
        let current_observed = machine
            .try_get::<Option<String>, _>("observed")
            .ok()
            .flatten()
            .map(|value| normalize_observed(&value));
        let expected_observed = object
            .get("observed_at")
            .and_then(Value::as_str)
            .map(normalize_observed);
        if expected_revision != Some(current_revision) || expected_observed != current_observed {
            drift.push(json!({
                "machine_id": machine_id,
                "code": "NETWORK_EVIDENCE_STALE",
                "expected_revision": expected_revision,
                "current_revision": current_revision,
                "expected_observed_at": object.get("observed_at").cloned().unwrap_or(Value::Null),
                "current_observed_at": current_observed,
            }));
        }
    }
    drift
}

fn normalize_observed(value: &str) -> String {
    let mut text = value.trim().replace(' ', "T");
    if let Some(stripped) = text.strip_suffix("+00:00") {
        text = stripped.to_string();
    }
    if let Some(stripped) = text.strip_suffix('Z') {
        text = stripped.to_string();
    }
    while text.ends_with('0') && text.contains('.') {
        text.pop();
    }
    text.trim_end_matches('.').to_string()
}

/// `POST /api/v1/cluster-deployments/{deployment_id}/network/evidence/verify/`
pub async fn verify_network_evidence(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(deployment_id): Path<String>,
) -> Response {
    let user = match crate::billing_api::require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            "Database unavailable.",
        );
    };
    let row = sqlx::query(
        "SELECT CAST(tenant_id AS TEXT) AS tenant_id, CAST(project_id AS TEXT) AS project_id, \
         CASE WHEN ? THEN CAST(spec AS TEXT) ELSE spec END AS spec_text \
         FROM core_clusterdeployment WHERE CAST(id AS TEXT) = ? LIMIT 1",
    )
    .bind(json_text(&state))
    .bind(&deployment_id)
    .fetch_optional(pool)
    .await;
    let row = match row {
        Ok(Some(row)) => row,
        Ok(None) => return fail(StatusCode::NOT_FOUND, "NOT_FOUND", "Not found."),
        Err(error) => {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "DATABASE_ERROR",
                &error.to_string(),
            )
        }
    };
    let tenant_id: String = row.try_get("tenant_id").unwrap_or_default();
    let project_id: String = row.try_get("project_id").unwrap_or_default();
    if !crate::billing_api::tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return fail(
            StatusCode::FORBIDDEN,
            "FORBIDDEN",
            "Project membership required.",
        );
    }
    if !matches!(
        crate::tenancy::project_access(pool, &tenant_id, &project_id, user.id).await,
        Ok(true)
    ) {
        return fail(
            StatusCode::FORBIDDEN,
            "FORBIDDEN",
            "Project membership required.",
        );
    }
    let spec = parse_json(row.try_get::<Option<String>, _>("spec_text").ok().flatten());
    let evidence = spec.get("network_evidence").and_then(Value::as_array);
    let Some(items) = evidence.filter(|items| !items.is_empty()) else {
        return (
            StatusCode::CONFLICT,
            Json(json!({"status": "missing", "detail": "This deployment has no bound network evidence."})),
        )
            .into_response();
    };
    let drift = network_evidence_drift(
        pool,
        crate::tenancy::is_postgres(&state),
        &project_id,
        items,
    )
    .await;
    if drift.is_empty() {
        Json(json!({"status": "current", "checked_machines": items.len()})).into_response()
    } else {
        (
            StatusCode::CONFLICT,
            Json(json!({
                "status": "drift",
                "detail": "Node network inventory changed after the readiness check. Re-run network collection and create a new deployment.",
                "drift": drift,
            })),
        )
            .into_response()
    }
}

fn network_profile_ready(profile: &Value) -> bool {
    let networks = profile
        .get("networks")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    ["control", "provisioning"].iter().all(|role| {
        networks.iter().any(|network| {
            network.get("role").and_then(Value::as_str) == Some(*role)
                && network.get("enabled").and_then(Value::as_bool) != Some(false)
                && network
                    .get("cidr")
                    .and_then(Value::as_str)
                    .is_some_and(|cidr| !cidr.trim().is_empty())
        })
    })
}

/// `GET /api/v1/tenants/{tenant}/projects/{project}/cluster-deployments/defaults/`
///
/// Read-only defaults for the one-click deploy wizard. The server, not the
/// browser, owns the saved network profile, the last deployment's NTP/Ironic
/// values and the count of fleet records that currently pass boot-NIC checks.
pub async fn deployment_defaults(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
) -> Response {
    let user = match crate::billing_api::require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            "Database unavailable.",
        );
    };
    if !matches!(
        crate::tenancy::project_access(pool, &tenant_id, &project_id, user.id).await,
        Ok(true)
    ) {
        return fail(StatusCode::NOT_FOUND, "NOT_FOUND", "Project not found.");
    }
    let profile = sqlx::query_scalar::<_, Option<String>>(
        "SELECT CAST(profile AS TEXT) FROM core_infrastructurenetworkprofile \
         WHERE CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ? LIMIT 1",
    )
    .bind(&tenant_id)
    .bind(&project_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .flatten()
    .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    .filter(Value::is_object)
    .unwrap_or(Value::Null);
    let latest = sqlx::query_scalar::<_, Option<String>>(
        "SELECT CAST(spec AS TEXT) FROM core_clusterdeployment \
         WHERE CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ? \
         ORDER BY created_at DESC, id DESC LIMIT 1",
    )
    .bind(&tenant_id)
    .bind(&project_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .flatten()
    .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    .unwrap_or(Value::Null);
    let network_ready = network_profile_ready(&profile);
    let ports = crate::cloud_dispatch::pxe_ports(&json!({"infra_network_profile": profile}));
    let fleet = match crate::cloud_dispatch::load_fleet(pool, &project_id, &ports).await {
        Ok((fleet, skipped)) => json!({
            "eligible": fleet.len(),
            "total": fleet.len() + skipped.len(),
            "skipped": skipped,
        }),
        Err(error) => return fail(StatusCode::INTERNAL_SERVER_ERROR, "DATABASE_ERROR", &error),
    };
    Json(json!({
        "network_profile": profile,
        "network_ready": network_ready,
        "latest": {
            "ntp": latest.get("ntp").cloned().unwrap_or(Value::Null),
            "ironic": latest.get("ironic").cloned().unwrap_or(Value::Null),
            "infra_network_profile": latest
                .get("infra_network_profile")
                .cloned()
                .unwrap_or(Value::Null),
        },
        "fleet": fleet,
    }))
    .into_response()
}

#[cfg(test)]
mod deployment_default_tests {
    use super::network_profile_ready;
    use serde_json::json;

    #[test]
    fn requires_enabled_control_and_provisioning_networks_with_cidrs() {
        let profile = json!({"networks": [
            {"role": "control", "enabled": true, "cidr": "10.0.0.0/24"},
            {"role": "provisioning", "enabled": true, "cidr": "10.1.0.0/24"}
        ]});
        assert!(network_profile_ready(&profile));
        let disabled = json!({"networks": [
            {"role": "control", "enabled": true, "cidr": "10.0.0.0/24"},
            {"role": "provisioning", "enabled": false, "cidr": "10.1.0.0/24"}
        ]});
        assert!(!network_profile_ready(&disabled));
        let missing_cidr = json!({"networks": [
            {"role": "control", "ivp4": "10.0.0.0/24"},
            {"role": "provisioning", "cidr": " "}
        ]});
        assert!(!network_profile_ready(&missing_cidr));
    }
}
