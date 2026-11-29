//! Cloud Control dispatch for a newly created cluster deployment.
//!
//! The platform owns the fleet inventory; the control plane owns the
//! provisioning machinery. A deployment is only real once the control plane
//! accepted the handoff, so this module builds the install spec from the
//! observed machines and refuses to hand over an empty or undersized fleet.

use serde_json::{json, Value};
use sqlx::Row;

use crate::proxy::AppState;

/// Namespace shared with the platform's historical uuid5 identities, so a
/// cluster keeps the same installation id across runtimes.
const ID_NAMESPACE: &str = "7f1c3b52-9d0a-5a2e-8f7b-5f2a6d4c9e11";

fn text(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

fn first_int(mapping: &Value, keys: &[&str]) -> i64 {
    for key in keys {
        let Some(value) = mapping.get(*key) else {
            continue;
        };
        if value.is_boolean() {
            continue;
        }
        if let Some(number) = value.as_i64() {
            if number > 0 {
                return number;
            }
        }
        if let Some(text) = value.as_str() {
            if let Ok(number) = text.trim().parse::<i64>() {
                if number > 0 {
                    return number;
                }
            }
        }
    }
    0
}

fn hardware_facts(inventory: &Value) -> (i64, i64, i64) {
    if !inventory.is_object() {
        return (0, 0, 0);
    }
    let mut candidates = vec![inventory.clone()];
    for key in ["hardware", "system", "resources", "cpu_info", "memory_info"] {
        if let Some(nested) = inventory.get(key).filter(|value| value.is_object()) {
            candidates.push(nested.clone());
        }
    }
    let mut cpu = 0;
    let mut ram = 0;
    let mut disk = 0;
    for candidate in &candidates {
        if cpu == 0 {
            cpu = first_int(candidate, &["cpu_cores", "cpu_count", "cores", "cpu"]);
        }
        if ram == 0 {
            ram = first_int(
                candidate,
                &["ram_mib", "memory_mib", "ram_mebibytes", "memory"],
            );
        }
        if disk == 0 {
            disk = first_int(candidate, &["disk_gib", "storage_gib", "disk", "storage"]);
        }
    }
    (cpu, ram, disk)
}

fn boot_mac(inventory: &Value, preferred_ports: &[String]) -> String {
    let direct = text(inventory.get("boot_mac"));
    if !direct.is_empty() {
        return direct.to_lowercase();
    }
    for key in ["nics", "network_interfaces", "interfaces"] {
        let Some(items) = inventory.get(key).and_then(Value::as_array) else {
            continue;
        };
        for nic in items {
            let name = text(nic.get("name"));
            let mac = text(nic.get("mac")).to_lowercase();
            if !mac.is_empty()
                && preferred_ports
                    .iter()
                    .any(|port| port.eq_ignore_ascii_case(&name))
            {
                return mac;
            }
        }
        for nic in items {
            let mac = text(nic.get("mac")).to_lowercase();
            if mac.is_empty() {
                continue;
            }
            if nic.get("pxe").and_then(Value::as_bool).unwrap_or(false) {
                return mac;
            }
        }
        for nic in items {
            let mac = text(nic.get("mac")).to_lowercase();
            if !mac.is_empty() {
                return mac;
            }
        }
    }
    String::new()
}

fn bmc_address(endpoint: &str) -> String {
    let trimmed = endpoint.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    without_scheme.split('/').next().unwrap_or("").to_string()
}

fn slug(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars().flat_map(char::to_lowercase) {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else if !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= 63 {
            break;
        }
    }
    out.trim_matches('-').to_string()
}

/// Build the machine specs the install plan needs, plus the reasons machines
/// were left out.
pub async fn load_fleet(
    pool: &sqlx::AnyPool,
    project_id: &str,
    preferred_ports: &[String],
) -> Result<(Vec<Value>, Vec<String>), String> {
    let rows = sqlx::query(
        "SELECT CAST(machine.id AS TEXT) AS id, machine.bmh_name, machine.bmc_endpoint, \
         machine.bmc_credential_ref, CAST(machine.hardware_inventory AS TEXT) AS inventory, \
         machine.identity_status, machine.bmc_tls_verify, CAST(node.name AS TEXT) AS node_name, \
         CAST(node.labels AS TEXT) AS node_labels \
         FROM core_agentmachine machine \
         LEFT JOIN core_agentnode node ON CAST(node.id AS TEXT) = CAST(machine.agent_node_id AS TEXT) \
         WHERE CAST(machine.project_id AS TEXT) = ? ORDER BY node.name",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await
    .map_err(|error| error.to_string())?;
    let mut fleet = Vec::new();
    let mut skipped = Vec::new();
    for row in rows {
        let id: String = row.try_get("id").unwrap_or_default();
        let bmh: String = row.try_get("bmh_name").unwrap_or_default();
        let node: String = row.try_get("node_name").unwrap_or_default();
        let name = {
            let bmh_slug = slug(&bmh);
            if bmh_slug.is_empty() {
                slug(&node)
            } else {
                bmh_slug
            }
        };
        let name = if name.is_empty() { slug(&id) } else { name };
        if name.is_empty() {
            skipped.push(format!("{id}: no BMH name could be derived"));
            continue;
        }
        let endpoint: String = row.try_get("bmc_endpoint").unwrap_or_default();
        if endpoint.is_empty() {
            skipped.push(format!("{name}: bmc_endpoint is not configured"));
            continue;
        }
        let credential_ref: String = row.try_get("bmc_credential_ref").unwrap_or_default();
        if credential_ref.is_empty() {
            skipped.push(format!("{name}: bmc_credential_ref is not configured"));
            continue;
        }
        let inventory: Value = row
            .try_get::<Option<String>, _>("inventory")
            .ok()
            .flatten()
            .and_then(|text: String| serde_json::from_str(&text).ok())
            .unwrap_or_else(|| json!({}));
        let boot = boot_mac(&inventory, preferred_ports);
        if boot.is_empty() {
            skipped.push(format!(
                "{name}: hardware_inventory has no unambiguous boot NIC"
            ));
            continue;
        }
        let (cpu, ram, disk) = hardware_facts(&inventory);
        let labels: Value = row
            .try_get::<Option<String>, _>("node_labels")
            .ok()
            .flatten()
            .and_then(|text: String| serde_json::from_str(&text).ok())
            .unwrap_or_else(|| json!({}));
        let tls_verify: i64 = row.try_get("bmc_tls_verify").unwrap_or(1);
        fleet.push(json!({
            "name": name,
            "machine_id": id,
            "project_id": project_id,
            "bmc_address": bmc_address(&endpoint),
            "boot_mac": boot,
            "secret_ref": format!("{name}-bmc"),
            "cpu_cores": cpu,
            "ram_mib": ram,
            "disk_gib": disk,
            "labels": labels,
            "identity_status": row.try_get::<String, _>("identity_status").unwrap_or_default(),
            "online": true,
            "tls_verify": tls_verify != 0,
        }));
    }
    Ok((fleet, skipped))
}

/// Deterministic identity for an installation and cluster.
pub fn identity(
    tenant_id: &str,
    project_id: &str,
    eph_node: &str,
    cluster_name: &str,
) -> (String, String) {
    let namespace = uuid::Uuid::parse_str(ID_NAMESPACE).expect("namespace uuid");
    let installation = uuid::Uuid::new_v5(
        &namespace,
        format!("installation:{tenant_id}:{project_id}:{eph_node}").as_bytes(),
    );
    let cluster = uuid::Uuid::new_v5(
        &namespace,
        format!("cluster:{tenant_id}:{project_id}:{cluster_name}").as_bytes(),
    );
    (installation.to_string(), cluster.to_string())
}

/// The physical ports on the PXE link, taken from the deployment's profile.
pub fn pxe_ports(spec: &Value) -> Vec<String> {
    let Some(profile) = spec
        .get("infra_network_profile")
        .filter(|value| value.is_object())
    else {
        return Vec::new();
    };
    let Ok(plan) = crate::infra_api::plan(profile) else {
        return Vec::new();
    };
    let mut ports = Vec::new();
    for network in plan
        .get("networks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        if network.get("role").and_then(Value::as_str) != Some("provisioning") {
            continue;
        }
        if let Some(bond) = network.get("bond").filter(|bond| bond.is_object()) {
            for port in bond
                .get("interfaces")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
            {
                if let Some(text) = port.as_str() {
                    ports.push(text.to_string());
                }
            }
        } else if let Some(text) = network.get("interface").and_then(Value::as_str) {
            ports.push(text.to_string());
        }
    }
    ports
}

/// Build the control-plane spec for a deployment or explain why it cannot be
/// built. The spec is the cluster request itself, extended with the fleet and
/// the defaults the install path relies on.
pub fn build_control_spec(
    tenant_id: &str,
    project_id: &str,
    eph_node: &str,
    spec: &Value,
    fleet: &[Value],
) -> Result<Value, (u16, String)> {
    if fleet.is_empty() {
        return Err((409, "FLEET_INVENTORY_EMPTY".into()));
    }
    let cluster_name = spec
        .get("cluster_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let control_plane_count = spec
        .get("control_plane_replicas")
        .and_then(Value::as_i64)
        .unwrap_or(1);
    let worker_replicas = spec
        .get("worker_replicas")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if (fleet.len() as i64) < control_plane_count + worker_replicas {
        return Err((409, "FLEET_INVENTORY_INSUFFICIENT".into()));
    }
    let (installation_id, cluster_id) = identity(tenant_id, project_id, eph_node, &cluster_name);
    let mut control = spec.clone();
    control["cluster_name"] = json!(cluster_name);
    control["installation_id"] = json!(installation_id);
    control["cluster_id"] = json!(cluster_id);
    if control.get("namespace").is_none() {
        control["namespace"] = json!("metal3");
    }
    if control.get("k8s_version").is_none() {
        control["k8s_version"] = control
            .get("kubernetes_version")
            .cloned()
            .unwrap_or_else(|| json!("v1.37.2"));
    }
    control["control_plane_count"] = json!(control_plane_count);
    control["fleet"] = json!(fleet);
    control["bmc_credential_mode"] = json!("preprovisioned");
    Ok(control)
}

/// POST the deployment to the control plane. Errors are classified so the
/// console can distinguish "not configured" from a real upstream failure.
pub async fn dispatch(control: &Value, deployment_id: &str) -> Result<(), (u16, String)> {
    let client = crate::cluster_sync_api::cloud_control_client_pub()
        .map_err(|_| (503, "CLOUD_CONTROL_NOT_CONFIGURED".to_string()))?;
    let base = std::env::var("CLOUD_CONTROL_API_URL").unwrap_or_default();
    let body = json!({
        "deployment_id": deployment_id,
        "installation_id": control.get("installation_id").cloned().unwrap_or(Value::Null),
        "cluster_id": control.get("cluster_id").cloned().unwrap_or(Value::Null),
        "spec": control,
    });
    let response = client
        .post(format!(
            "{}/api/v1/control/deployments",
            base.trim_end_matches('/')
        ))
        .json(&body)
        .send()
        .await
        .map_err(|_| (502, "CLOUD_CONTROL_DISPATCH_FAILED".to_string()))?;
    if !response.status().is_success() {
        return Err((502, "CLOUD_CONTROL_DISPATCH_FAILED".to_string()));
    }
    Ok(())
}

/// Convenience used by the create endpoint: load fleet, build, dispatch and
/// surface the classified failure.
pub async fn hand_off(
    state: &AppState,
    pool: &sqlx::AnyPool,
    tenant_id: &str,
    project_id: &str,
    eph_node: &str,
    spec: &Value,
    deployment_id: &str,
) -> Result<Value, (u16, String)> {
    let _ = state;
    let ports = pxe_ports(spec);
    let (fleet, skipped) = load_fleet(pool, project_id, &ports)
        .await
        .map_err(|e| (500u16, e))?;
    let control = build_control_spec(tenant_id, project_id, eph_node, spec, &fleet)?;
    dispatch(&control, deployment_id).await?;
    Ok(json!({"control": control, "skipped": skipped}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fleet(count: usize) -> Vec<Value> {
        (0..count)
            .map(|index| json!({"name": format!("node-{index}"), "machine_id": index.to_string()}))
            .collect()
    }

    #[test]
    fn identities_are_stable_across_calls() {
        let first = identity("t", "p", "n", "lab");
        let second = identity("t", "p", "n", "lab");
        assert_eq!(first, second);
        assert_ne!(first.0, identity("t", "p", "other", "lab").0);
    }

    #[test]
    fn an_empty_fleet_is_refused() {
        let spec = json!({"cluster_name": "lab", "kubernetes_version": "v1.30.2", "control_plane_replicas": 1, "worker_replicas": 0});
        let result = build_control_spec("t", "p", "n", &spec, &[]);
        assert_eq!(
            result.unwrap_err(),
            (409, "FLEET_INVENTORY_EMPTY".to_string())
        );
    }

    #[test]
    fn an_undersized_fleet_is_refused() {
        let spec = json!({"cluster_name": "lab", "kubernetes_version": "v1.30.2", "control_plane_replicas": 3, "worker_replicas": 1});
        let result = build_control_spec("t", "p", "n", &spec, &fleet(2));
        assert_eq!(
            result.unwrap_err(),
            (409, "FLEET_INVENTORY_INSUFFICIENT".to_string())
        );
    }

    #[test]
    fn the_spec_carries_the_machines_and_evidence() {
        let spec = json!({
            "cluster_name": "lab", "kubernetes_version": "v1.30.2",
            "control_plane_replicas": 1, "worker_replicas": 1,
            "network_evidence": [{"machine_id": "0"}],
        });
        let control = build_control_spec("t", "p", "n", &spec, &fleet(3)).unwrap();
        assert_eq!(control["namespace"], json!("metal3"));
        assert_eq!(control["bmc_credential_mode"], json!("preprovisioned"));
        assert_eq!(control["control_plane_count"], json!(1));
        assert_eq!(control["fleet"].as_array().unwrap().len(), 3);
        assert_eq!(control["network_evidence"][0]["machine_id"], json!("0"));
        assert_eq!(control["installation_id"].as_str().unwrap().len(), 36);
    }
}
