#![allow(clippy::result_large_err)]
//! Native cluster deployment creation (preflight queue only).

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use sqlx::Row;

use crate::billing_api::require_user;
use crate::proxy::AppState;

fn fail(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message, "details": {}}})),
    )
        .into_response()
}

fn database_error(message: String) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"error": {"code": "DATABASE_UNAVAILABLE", "message": message}})),
    )
        .into_response()
}

fn vlan_link_base(value: &str) -> Option<String> {
    let (base, suffix) = value.split_once('.')?;
    if base.is_empty() || base.len() > 16 || suffix.is_empty() || suffix.len() > 5 {
        return None;
    }
    if !base
        .chars()
        .next()
        .map(|ch| ch.is_ascii_alphabetic())
        .unwrap_or(false)
    {
        return None;
    }
    if !base
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        return None;
    }
    if !suffix.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    Some(base.to_string())
}

fn normalize_link_names(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, item)| (key.clone(), normalize_link_names(item)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(normalize_link_names).collect()),
        Value::String(text) => vlan_link_base(text)
            .map(Value::String)
            .unwrap_or_else(|| value.clone()),
        _ => value.clone(),
    }
}

fn signature(spec: &Value) -> Value {
    let mut comparable = spec.clone();
    if let Some(object) = comparable.as_object_mut() {
        object.remove("network_evidence");
        object.remove("network_spec_version");
    }
    normalize_link_names(&comparable)
}

pub(crate) fn now_sql(state: &AppState) -> &'static str {
    if state
        .config
        .database_url
        .as_deref()
        .unwrap_or("")
        .starts_with("postgres")
    {
        "NOW()"
    } else {
        "datetime('now')"
    }
}

async fn deployment_timestamps(
    pool: &sqlx::AnyPool,
    deployment_id: &str,
) -> (Value, Value, Value, Value) {
    let row = sqlx::query(
        "SELECT CAST(created_at AS TEXT) AS created, CAST(updated_at AS TEXT) AS updated, \
         CAST(started_at AS TEXT) AS started, CAST(finished_at AS TEXT) AS finished \
         FROM core_clusterdeployment WHERE CAST(id AS TEXT) = ? LIMIT 1",
    )
    .bind(deployment_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    match row {
        Some(row) => (
            row.try_get::<Option<String>, _>("created")
                .ok()
                .flatten()
                .map(Value::String)
                .unwrap_or(Value::Null),
            row.try_get::<Option<String>, _>("updated")
                .ok()
                .flatten()
                .map(Value::String)
                .unwrap_or(Value::Null),
            row.try_get::<Option<String>, _>("started")
                .ok()
                .flatten()
                .map(Value::String)
                .unwrap_or(Value::Null),
            row.try_get::<Option<String>, _>("finished")
                .ok()
                .flatten()
                .map(Value::String)
                .unwrap_or(Value::Null),
        ),
        None => (Value::Null, Value::Null, Value::Null, Value::Null),
    }
}

pub async fn create_deployment(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
    Json(payload): Json<Value>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return database_error("Identity pool is not configured.".into());
    };
    match crate::tenancy::project_editor(pool, &tenant_id, &project_id, user.id).await {
        Ok(true) => {}
        Ok(false) => {
            return fail(
                StatusCode::FORBIDDEN,
                "PROJECT_EDITOR_REQUIRED",
                "Project editor permission required.",
            )
        }
        Err(error) => return database_error(error),
    }
    if !payload.is_object() {
        return fail(
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST",
            "Request body must be a JSON object.",
        );
    }
    let eph_node_id = payload
        .get("eph_node_id")
        .and_then(Value::as_str)
        .and_then(|value| uuid::Uuid::parse_str(value).ok());
    let Some(eph_node_id) = eph_node_id else {
        return fail(
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST",
            "A valid eph_node_id is required.",
        );
    };
    let now = now_sql(&state);
    let freshness = if now == "NOW()" {
        "NOW() - INTERVAL '60 seconds'"
    } else {
        "datetime('now', '-60 seconds')"
    };
    let node_sql = "SELECT CAST(node.id AS TEXT) AS id, node.status \
         FROM core_agentnode node WHERE CAST(node.id AS TEXT) = ? \
           AND CAST(node.tenant_id AS TEXT) = ? AND CAST(node.project_id AS TEXT) = ? \
           AND node.node_type = 'eph_node' LIMIT 1";
    let node = match sqlx::query(node_sql)
        .bind(eph_node_id.to_string())
        .bind(&tenant_id)
        .bind(&project_id)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => row,
        Ok(None) => {
            return fail(
                StatusCode::NOT_FOUND,
                "NOT_FOUND",
                "The selected EPH node was not found.",
            )
        }
        Err(error) => return database_error(error.to_string()),
    };
    let node_status: String = node.try_get("status").unwrap_or_default();
    let fresh_sql = format!(
        "SELECT CASE WHEN last_seen_at IS NOT NULL AND last_seen_at >= {freshness} \
         THEN 1 ELSE 0 END AS fresh FROM core_agentnode WHERE CAST(id AS TEXT) = ?"
    );
    let fresh: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe((fresh_sql).to_string()))
        .bind(eph_node_id.to_string())
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .unwrap_or(0);
    if node_status != "online" || fresh == 0 {
        return fail(
            StatusCode::CONFLICT,
            "EPH_NODE_STALE",
            "The selected EPH agent must have a fresh heartbeat.",
        );
    }
    let Some(raw_spec) = payload
        .get("cluster_spec")
        .filter(|value| value.is_object())
    else {
        return fail(
            StatusCode::BAD_REQUEST,
            "INVALID_CLUSTER_SPEC",
            "cluster_spec must be an object.",
        );
    };
    let cluster_name = raw_spec
        .get("cluster_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if cluster_name.is_empty()
        || cluster_name.len() > 63
        || !cluster_name
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
    {
        return fail(
            StatusCode::BAD_REQUEST,
            "INVALID_CLUSTER_SPEC",
            "cluster_name must be a lowercase DNS label up to 63 characters.",
        );
    }
    let kubernetes_version = raw_spec
        .get("kubernetes_version")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if kubernetes_version.is_empty() || kubernetes_version.len() > 40 {
        return fail(
            StatusCode::BAD_REQUEST,
            "INVALID_CLUSTER_SPEC",
            "kubernetes_version is required.",
        );
    }
    let image_url = raw_spec
        .get("image_url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let image_url_valid = url::Url::parse(image_url).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
    });
    if !image_url_valid {
        return fail(
            StatusCode::BAD_REQUEST,
            "INVALID_CLUSTER_SPEC",
            "image_url must be a published http or https boot image URL without credentials.",
        );
    }
    let mut spec = raw_spec.clone();
    if spec
        .get("infra_network_profile")
        .filter(|value| value.is_object())
        .is_none()
    {
        let saved: Option<String> = sqlx::query_scalar(
            "SELECT CAST(profile AS TEXT) FROM core_infrastructurenetworkprofile \
             WHERE CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ? LIMIT 1",
        )
        .bind(&tenant_id)
        .bind(&project_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
        if let Some(profile) = saved.and_then(|text| serde_json::from_str::<Value>(&text).ok()) {
            spec["infra_network_profile"] = profile;
        }
    }
    match spec.get("control_plane_replicas").and_then(Value::as_i64) {
        Some(value) if [1, 3, 5, 7].contains(&value) => {}
        _ => {
            return fail(
                StatusCode::BAD_REQUEST,
                "INVALID_CLUSTER_SPEC",
                "control_plane_replicas must be one of 1, 3, 5, 7.",
            )
        }
    }
    match spec.get("worker_replicas").and_then(Value::as_i64) {
        Some(value) if (0..=1000).contains(&value) && value >= 0 => {}
        _ => {
            return fail(
                StatusCode::BAD_REQUEST,
                "INVALID_CLUSTER_SPEC",
                "worker_replicas must be an integer from 0 to 1000.",
            )
        }
    }
    if let Some(worker) = spec.get("worker_provisioning").cloned() {
        if !worker.is_object() {
            return fail(
                StatusCode::BAD_REQUEST,
                "INVALID_CLUSTER_SPEC",
                "worker_provisioning must be a JSON object.",
            );
        }
        if let Some(pools) = worker.get("sriov_device_plugin").cloned() {
            match crate::sriov_plugin::validate(&pools) {
                Ok(normalized) => {
                    if let Some(worker) = spec
                        .get_mut("worker_provisioning")
                        .and_then(Value::as_object_mut)
                    {
                        worker.insert("sriov_device_plugin".into(), normalized);
                    }
                }
                Err(code) => return fail(StatusCode::BAD_REQUEST, "INVALID_CLUSTER_SPEC", &code),
            }
        }
    }
    let mut derived_plan: Option<Value> = None;
    let readiness_report = if let Some(profile) = spec
        .get("infra_network_profile")
        .filter(|value| value.is_object())
    {
        let profile = profile.clone();
        let machines = match crate::readiness::load_machines(pool, &project_id).await {
            Ok(machines) => machines,
            Err(error) => return database_error(error),
        };
        let inventories: Vec<Value> = machines
            .iter()
            .map(|machine| machine.inventory.clone())
            .collect();
        let (profile, sources, warnings) =
            crate::spec_derive::fill_sriov_pci(&profile, &inventories);
        spec["infra_network_profile"] = profile.clone();
        let mut defaults = spec
            .get("network_defaults")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_else(|| {
                json!({"sriov_pci_sources": {}, "warnings": []})
                    .as_object()
                    .cloned()
                    .unwrap_or_default()
            });
        defaults.insert("sriov_pci_sources".into(), sources);
        defaults.insert("warnings".into(), json!(warnings));
        spec["network_defaults"] = Value::Object(defaults);
        let report = match crate::readiness::report(&profile, &spec, &machines) {
            Ok(report) => report,
            Err(code) => {
                return fail(
                    StatusCode::BAD_REQUEST,
                    &code,
                    "The infrastructure network profile is not usable.",
                )
            }
        };
        if !report
            .get("ready")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": {
                        "code": "NETWORK_READINESS_GATE_FAILED",
                        "message": "The project fleet does not satisfy the declared networks yet.",
                    },
                    "network_readiness": report,
                })),
            )
                .into_response();
        }
        spec["network_evidence"] = report.get("evidence").cloned().unwrap_or_else(|| json!([]));
        let namespace = spec
            .get("namespace")
            .and_then(Value::as_str)
            .unwrap_or("metal3")
            .to_string();
        match crate::infra_api::plan(&profile) {
            Ok(plan) => {
                derived_plan = Some(plan.clone());
                if let Err(code) =
                    crate::spec_derive::apply(&mut spec, &plan, cluster_name, &namespace)
                {
                    return fail(
                        StatusCode::BAD_REQUEST,
                        &code,
                        "The infrastructure network profile cannot be rendered.",
                    );
                }
                let ports = crate::cloud_dispatch::pxe_ports(&spec);
                let fleet = match crate::cloud_dispatch::load_fleet(pool, &project_id, &ports).await
                {
                    Ok((fleet, _)) => fleet,
                    Err(error) => return database_error(error),
                };
                if spec
                    .get("eph_network_addresses")
                    .map(Value::is_object)
                    .unwrap_or(false)
                {
                    if let Some(defaults) = spec
                        .get_mut("network_defaults")
                        .and_then(Value::as_object_mut)
                    {
                        defaults.insert("eph_network_configured".into(), json!(true));
                    }
                }
                let bmc = crate::bmc_network::findings(&fleet, &plan, &spec, None);
                if let Some(defaults) = spec
                    .get_mut("network_defaults")
                    .and_then(Value::as_object_mut)
                {
                    defaults.insert("bmc_network".into(), bmc.clone());
                    if let Some(warnings) =
                        defaults.get_mut("warnings").and_then(Value::as_array_mut)
                    {
                        if let Some(extra) = bmc.get("warnings").and_then(Value::as_array) {
                            warnings.extend(extra.iter().cloned());
                        }
                    }
                }
            }
            Err(code) => {
                return fail(
                    StatusCode::BAD_REQUEST,
                    &code,
                    "The infrastructure network profile is not usable.",
                )
            }
        }
        Some(report)
    } else {
        None
    };
    if spec.get("ironic").is_some() {
        let ironic = spec.get("ironic").cloned().unwrap_or(Value::Null);
        if !ironic.is_object() {
            return fail(
                StatusCode::BAD_REQUEST,
                "INVALID_CLUSTER_SPEC",
                "ironic: IRONIC_SPEC_INVALID",
            );
        }
        if let Some(plan) = derived_plan.as_ref() {
            let provisioning = plan
                .get("networks")
                .and_then(Value::as_array)
                .and_then(|networks| {
                    networks.iter().find(|network| {
                        network.get("role").and_then(Value::as_str) == Some("provisioning")
                            && network
                                .get("enabled")
                                .and_then(Value::as_bool)
                                .unwrap_or(true)
                    })
                })
                .cloned();
            let mut defaults = serde_json::Map::new();
            let mut sources: Vec<String> = Vec::new();
            let mut warnings: Vec<Value> = Vec::new();
            if let Some(network) = provisioning {
                let ironic_dhcp_enabled = ironic
                    .pointer("/networking/dhcp")
                    .is_some_and(|value| !value.is_null());
                if network.get("dhcp").and_then(Value::as_bool) == Some(true)
                    && ironic_dhcp_enabled
                {
                    return fail(
                        StatusCode::BAD_REQUEST,
                        "INVALID_CLUSTER_SPEC",
                        "ironic: IRONIC_DHCP_EXTERNAL_SERVER_CONFLICT",
                    );
                }
                match crate::infra_api::link_id(plan, &network) {
                    Ok(interface) if !interface.is_empty() => {
                        defaults.insert("interface".into(), json!(interface));
                        sources.push("interface".into());
                    }
                    _ => warnings.push(json!("IRONIC_TEMPLATE_INTERFACE_UNAVAILABLE")),
                }
                let eph_address = spec
                    .get("eph_network_addresses")
                    .and_then(Value::as_object)
                    .and_then(|addresses| {
                        addresses
                            .get("provisioning")
                            .or_else(|| addresses.get("control"))
                    })
                    .and_then(Value::as_str)
                    .map(|value| value.split('/').next().unwrap_or(value).trim().to_string())
                    .filter(|value| !value.is_empty());
                if let Some(address) = eph_address {
                    defaults.insert("ip_address".into(), json!(address));
                    sources.push("ip_address".into());
                } else {
                    let derived = crate::cluster_sync_api::first_free_host(&network);
                    if !derived.is_empty() {
                        let bare = derived.split('/').next().unwrap_or(&derived).to_string();
                        defaults.insert("ip_address".into(), json!(bare));
                        sources.push("ip_address_subnet".into());
                    } else {
                        warnings.push(json!("IRONIC_TEMPLATE_ADDRESS_UNAVAILABLE"));
                    }
                }
            } else {
                warnings.push(json!("IRONIC_TEMPLATE_PROVISIONING_NETWORK_MISSING"));
            }
            if !defaults.is_empty() {
                let (updated, used) = crate::ironic_spec::apply_provisioning_defaults(
                    &ironic,
                    &Value::Object(defaults),
                    &sources,
                );
                if !used.is_empty() {
                    spec["ironic"] = updated;
                    spec["ironic_defaults_sources"] = json!(used);
                }
            }
            let current = spec.get("ironic").cloned().unwrap_or(Value::Null);
            if let Err(code) = crate::ironic_spec::normalize(&current) {
                return fail(
                    StatusCode::BAD_REQUEST,
                    "INVALID_CLUSTER_SPEC",
                    &format!("ironic: {code}"),
                );
            }
            if !warnings.is_empty() {
                if let Some(list) = spec
                    .get_mut("network_defaults")
                    .and_then(Value::as_object_mut)
                    .and_then(|defaults| defaults.get_mut("warnings"))
                    .and_then(Value::as_array_mut)
                {
                    list.extend(warnings);
                }
            }
        }
    }
    if let Some(fabric) = spec.get("network_fabric").cloned().filter(Value::is_object) {
        match crate::network_fabric::validate(&fabric) {
            Ok(normalized) => spec["network_fabric"] = normalized,
            Err(error) => {
                return fail(
                    StatusCode::BAD_REQUEST,
                    "INVALID_CLUSTER_SPEC",
                    &format!("network_fabric: {}", error.0),
                )
            }
        }
    }
    if let Some(addon) = spec.get("storage_addon").cloned().filter(Value::is_object) {
        let contract = crate::storage_addon::worker_contract(&spec);
        match crate::storage_addon::plan(&addon, contract.as_ref()) {
            Ok(normalized) => spec["storage_addon"] = normalized,
            Err(error) => {
                return fail(
                    StatusCode::BAD_REQUEST,
                    "INVALID_CLUSTER_SPEC",
                    &format!("storage_addon: {}", error.0),
                )
            }
        }
    }
    let idempotency_key = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_string();
    if idempotency_key.is_empty() || idempotency_key.len() > 128 {
        return fail(
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST",
            "A valid Idempotency-Key header is required.",
        );
    }
    let ironic_configured = spec.get("ironic").map(Value::is_object).unwrap_or(false);
    let preflight = json!({
        "network_readiness": readiness_report,
        "ironic_workload": {
            "configured": ironic_configured,
            "warnings": if ironic_configured { json!([]) } else { json!(["IRONIC_WORKLOAD_CR_REQUIRED"]) },
            "defaults_sources": spec.get("ironic_defaults_sources").cloned().unwrap_or_else(|| json!([])),
        },
        "network_defaults": spec.get("network_defaults").cloned()
            .unwrap_or_else(|| json!({"sriov_pci_sources": {}, "warnings": []})),
    });
    let text = |field: &str| {
        if now == "NOW()" {
            format!("CAST(deployment.{field} AS TEXT)")
        } else {
            format!("deployment.{field}")
        }
    };
    let existing_sql = format!(
        "SELECT CAST(deployment.id AS TEXT) AS id, CAST(deployment.project_id AS TEXT) AS project_id, \
         deployment.cluster_name, deployment.kubernetes_version, \
         CAST(deployment.eph_node_id AS TEXT) AS eph_node_id, deployment.status, \
         {} AS spec_text, {} AS plan_text, {} AS preflight_text FROM core_clusterdeployment deployment \
         WHERE CAST(deployment.tenant_id AS TEXT) = ? AND deployment.idempotency_key = ? LIMIT 1",
        text("spec"),
        text("plan_result"),
        text("preflight_result")
    );
    if let Ok(Some(row)) = sqlx::query(sqlx::AssertSqlSafe((existing_sql).to_string()))
        .bind(&tenant_id)
        .bind(&idempotency_key)
        .fetch_optional(pool)
        .await
    {
        let existing_id: String = row.try_get("id").unwrap_or_default();
        let existing_project: String = row.try_get("project_id").unwrap_or_default();
        let existing_node: String = row.try_get("eph_node_id").unwrap_or_default();
        let existing_spec: Option<String> = row.try_get("spec_text").ok();
        let spec_matches = existing_spec
            .as_deref()
            .and_then(|text| serde_json::from_str::<Value>(text).ok())
            .map(|value| signature(&value) == signature(&spec))
            .unwrap_or(false);
        if existing_project != project_id
            || existing_node != eph_node_id.to_string()
            || !spec_matches
        {
            return fail(
                StatusCode::CONFLICT,
                "IDEMPOTENCY_MISMATCH",
                "Idempotency-Key was used for a different cluster plan.",
            );
        }
        let stored_preflight = row
            .try_get::<Option<String>, _>("preflight_text")
            .ok()
            .flatten()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        let mut merged_preflight = stored_preflight.clone();
        if let (Some(object), Some(existing)) =
            (merged_preflight.as_object_mut(), preflight.as_object())
        {
            for (key, value) in existing {
                object.insert(key.clone(), value.clone());
            }
        }
        if merged_preflight != stored_preflight {
            let update = format!(
                "UPDATE core_clusterdeployment SET preflight_result = ?, updated_at = {now} \
                 WHERE CAST(id AS TEXT) = ?"
            );
            let _ = sqlx::query(sqlx::AssertSqlSafe((update).to_string()))
                .bind(serde_json::to_string(&merged_preflight).unwrap_or_default())
                .bind(&existing_id)
                .execute(pool)
                .await;
        }
        let evidence = spec
            .get("network_evidence")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if !evidence.is_empty() {
            let drift = crate::cluster_api::network_evidence_drift(
                pool,
                crate::tenancy::is_postgres(&state),
                &project_id,
                &evidence,
            )
            .await;
            if !drift.is_empty() {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({
                        "error": {
                            "code": "NETWORK_EVIDENCE_DRIFT",
                            "message": "Node network inventory changed after the readiness check.",
                        },
                        "drift": drift,
                    })),
                )
                    .into_response();
            }
        }
        let stored_plan = row
            .try_get::<Option<String>, _>("plan_text")
            .ok()
            .flatten()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        let cached = stored_plan
            .get("cloud_control")
            .filter(|value| value.is_object() && value.get("spec").is_some())
            .cloned();
        let control = match cached {
            Some(cached) => cached,
            None => {
                let ports = crate::cloud_dispatch::pxe_ports(&spec);
                match crate::cloud_dispatch::load_fleet(pool, &project_id, &ports).await {
                    Ok((fleet, _)) => match crate::cloud_dispatch::build_control_spec(
                        &tenant_id,
                        &project_id,
                        &eph_node_id.to_string(),
                        &spec,
                        &fleet,
                    ) {
                        Ok(control) => control,
                        Err((status, code)) => {
                            let status =
                                StatusCode::from_u16(status).unwrap_or(StatusCode::CONFLICT);
                            return fail(
                                status,
                                &code,
                                "The project fleet cannot satisfy this cluster plan.",
                            );
                        }
                    },
                    Err(error) => return database_error(error),
                }
            }
        };
        match crate::cloud_dispatch::dispatch(&control, &existing_id).await {
            Ok(()) => {
                let mut plan = stored_plan.clone();
                if let Some(object) = plan.as_object_mut() {
                    object.insert("cloud_control".into(), control.clone());
                }
                let status = "provisioning";
                let update = format!(
                    "UPDATE core_clusterdeployment SET status = 'provisioning', \
                     started_at = COALESCE(started_at, {now}), plan_result = ?, error = '' \
                     WHERE CAST(id AS TEXT) = ?"
                );
                if let Err(error) = sqlx::query(sqlx::AssertSqlSafe((update).to_string()))
                    .bind(serde_json::to_string(&plan).unwrap_or_default())
                    .bind(&existing_id)
                    .execute(pool)
                    .await
                {
                    return database_error(error.to_string());
                }
                let (created_at, updated_at, started_at, finished_at) =
                    deployment_timestamps(pool, &existing_id).await;
                return Json(json!({
                    "id": existing_id,
                    "tenant_id": tenant_id,
                    "project_id": project_id,
                    "cluster_name": row.try_get::<String, _>("cluster_name").unwrap_or_default(),
                    "kubernetes_version": row.try_get::<String, _>("kubernetes_version").unwrap_or_default(),
                    "eph_node_id": existing_node,
                    "target_node_id": Value::Null,
                    "status": status,
                    "network_spec_status": {
                        "version": crate::cluster_api::network_spec_version(&spec),
                        "current_version": 2,
                        "migration": crate::cluster_api::network_spec_migration(&spec),
                    },
                    "spec": spec,
                    "plan_result": plan,
                    "preflight_result": merged_preflight,
                    "cloud_control": control,
                    "error": null,
                    "created": false,
                    "created_at": created_at,
                    "updated_at": updated_at,
                    "started_at": started_at,
                    "finished_at": finished_at,
                }))
                .into_response();
            }
            Err((status, code)) => {
                let error_value = json!({"code": code, "retryable": true});
                let _ = sqlx::query(
                    "UPDATE core_clusterdeployment SET error = ? WHERE CAST(id AS TEXT) = ?",
                )
                .bind(serde_json::to_string(&error_value).unwrap_or_default())
                .bind(&existing_id)
                .execute(pool)
                .await;
                let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
                return fail(
                    status,
                    &code,
                    "Cloud Control did not accept the deployment.",
                );
            }
        }
    }
    let deployment_id = uuid::Uuid::new_v4().simple().to_string();
    let ports = crate::cloud_dispatch::pxe_ports(&spec);
    let control = match crate::cloud_dispatch::load_fleet(pool, &project_id, &ports).await {
        Ok((fleet, _)) => match crate::cloud_dispatch::build_control_spec(
            &tenant_id,
            &project_id,
            &eph_node_id.to_string(),
            &spec,
            &fleet,
        ) {
            Ok(control) => control,
            Err((status, code)) => {
                let status = StatusCode::from_u16(status).unwrap_or(StatusCode::CONFLICT);
                return fail(
                    status,
                    &code,
                    "The project fleet cannot satisfy this cluster plan.",
                );
            }
        },
        Err(error) => return database_error(error),
    };
    let plan_hash = crate::deployment_hash::plan_hash(&spec);
    let insert = format!(
        "INSERT INTO core_clusterdeployment (id, plan_hash, tenant_id, project_id, eph_node_id, \
         target_node_id, requested_by_id, cluster_name, kubernetes_version, spec, plan_result, \
         preflight_result, status, idempotency_key, error, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, NULL, ?, ?, ?, ?, '{{}}', ?, 'preflight_queued', ?, '', {now}, {now})"
    );
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe((insert).to_string()))
        .bind(&deployment_id)
        .bind(&plan_hash)
        .bind(&tenant_id)
        .bind(&project_id)
        .bind(eph_node_id.to_string())
        .bind(user.id)
        .bind(cluster_name)
        .bind(&kubernetes_version)
        .bind(serde_json::to_string(&spec).unwrap_or_default())
        .bind(serde_json::to_string(&preflight).unwrap_or_default())
        .bind(&idempotency_key)
        .execute(pool)
        .await
    {
        let message = error.to_string();
        if message.to_ascii_lowercase().contains("unique") {
            return fail(
                StatusCode::CONFLICT,
                "IDEMPOTENCY_CONFLICT",
                "A deployment with this idempotency key already exists.",
            );
        }
        return database_error(message);
    }
    let status = "provisioning";
    let mut plan = json!({});
    let mut error_value = Value::Null;
    match crate::cloud_dispatch::dispatch(&control, &deployment_id).await {
        Ok(()) => {
            let _ = crate::audit::record_event(
                pool,
                state.config.database_url.as_deref().unwrap_or(""),
                crate::audit::AuditEvent {
                    tenant_id: Some(&tenant_id),
                    project_id: Some(&project_id),
                    event_type: "cluster_deployment.created",
                    resource_type: "cluster_deployment",
                    resource_id: &deployment_id,
                    outcome: "success",
                    actor_id: Some(user.id),
                    request_id: "",
                    remote_addr: None,
                    user_agent: "",
                    metadata: json!({
                        "cluster_name": cluster_name,
                        "kubernetes_version": kubernetes_version,
                        "eph_node_id": eph_node_id.to_string(),
                    }),
                },
            )
            .await;
            plan = json!({"cloud_control": control});
            let update = format!(
                "UPDATE core_clusterdeployment SET status = 'provisioning', started_at = {now}, \
                 plan_result = ?, error = '' WHERE CAST(id AS TEXT) = ?"
            );
            if let Err(error) = sqlx::query(sqlx::AssertSqlSafe((update).to_string()))
                .bind(serde_json::to_string(&plan).unwrap_or_default())
                .bind(&deployment_id)
                .execute(pool)
                .await
            {
                return database_error(error.to_string());
            }
        }
        Err((status_code, code)) => {
            error_value = json!({"code": code, "retryable": true});
            let _ = sqlx::query(
                "UPDATE core_clusterdeployment SET error = ? WHERE CAST(id AS TEXT) = ?",
            )
            .bind(serde_json::to_string(&error_value).unwrap_or_default())
            .bind(&deployment_id)
            .execute(pool)
            .await;
            let status_code = StatusCode::from_u16(status_code).unwrap_or(StatusCode::BAD_GATEWAY);
            return fail(
                status_code,
                &code,
                "Cloud Control did not accept the deployment.",
            );
        }
    }
    let (created_at, updated_at, started_at, finished_at) =
        deployment_timestamps(pool, &deployment_id).await;
    (
        StatusCode::ACCEPTED,
        Json(json!({
            "id": deployment_id,
            "tenant_id": tenant_id,
            "project_id": project_id,
            "cluster_name": cluster_name,
            "kubernetes_version": kubernetes_version,
            "eph_node_id": eph_node_id.to_string(),
            "status": status,
            "spec": spec,
            "plan_result": plan,
            "preflight_result": preflight,
            "cloud_control": control,
            "error": error_value,
            "created": true,
            "created_at": created_at,
            "updated_at": updated_at,
            "started_at": started_at,
            "finished_at": finished_at,
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vlan_sub_interface_matches_its_physical_name() {
        let old =
            json!({"network_spec": {"data_plane_interface": "eno2"}, "network_spec_version": 1});
        let new = json!({"network_spec": {"data_plane_interface": "eno2.100"}});
        assert_eq!(signature(&old), signature(&new));
    }

    #[test]
    fn bound_network_evidence_does_not_change_the_plan() {
        let left = json!({"cluster_name": "lab", "network_evidence": [{"machine_id": "m1"}]});
        let right = json!({"cluster_name": "lab", "network_evidence": [{"machine_id": "m2"}]});
        assert_eq!(signature(&left), signature(&right));
    }

    #[test]
    fn different_plans_stay_different() {
        let left = json!({"cluster_name": "lab"});
        let right = json!({"cluster_name": "prod"});
        assert_ne!(signature(&left), signature(&right));
    }
}
