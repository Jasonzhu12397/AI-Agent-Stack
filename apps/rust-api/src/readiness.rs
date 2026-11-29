//! Pre-install network readiness for a cluster deployment.
//!
//! The infrastructure profile is an intent; a deployment may only be handed to
//! the control plane once the project's observed machine inventory proves that
//! every role can be served by the declared networks. The report is also the
//! evidence bound to the plan, so a later inventory change is detectable.

use serde_json::{json, Map, Value};
use sqlx::Row;

use crate::proxy::AppState;

const OBSERVATION_WINDOW_HOURS: i64 = 24;

/// One machine as the readiness check sees it.
pub struct ObservedMachine {
    pub id: String,
    pub name: String,
    pub revision: i64,
    pub observed_at: String,
    pub inventory: Value,
}

/// Load the machines observed recently enough to be trusted.
pub async fn load_machines(
    pool: &sqlx::AnyPool,
    project_id: &str,
) -> Result<Vec<ObservedMachine>, String> {
    let cutoff = format!(
        "{}",
        (chrono::Utc::now() - chrono::Duration::hours(OBSERVATION_WINDOW_HOURS))
            .format("%Y-%m-%d %H:%M:%S")
    );
    let rows = sqlx::query(
        "SELECT CAST(machine.id AS TEXT) AS id, \
         COALESCE(NULLIF(machine.bmh_name, ''), node.name) AS name, \
         COALESCE(CAST(machine.inventory_revision AS INTEGER), 0) AS revision, \
         CAST(machine.observed_at AS TEXT) AS observed_at, \
         CAST(machine.hardware_inventory AS TEXT) AS inventory \
         FROM core_agentmachine machine \
         LEFT JOIN core_agentnode node ON CAST(node.id AS TEXT) = CAST(machine.agent_node_id AS TEXT) \
         WHERE CAST(machine.project_id AS TEXT) = ? AND machine.observed_at >= ? \
         ORDER BY node.name",
    )
    .bind(project_id)
    .bind(&cutoff)
    .fetch_all(pool)
    .await
    .map_err(|error| error.to_string())?;
    let mut machines = Vec::new();
    for row in rows {
        let inventory: Value = row
            .try_get::<Option<String>, _>("inventory")
            .ok()
            .flatten()
            .and_then(|text: String| serde_json::from_str(&text).ok())
            .unwrap_or_else(|| json!({}));
        machines.push(ObservedMachine {
            id: row.try_get("id").unwrap_or_default(),
            name: row.try_get("name").unwrap_or_default(),
            revision: row.try_get("revision").unwrap_or(0),
            observed_at: row.try_get("observed_at").unwrap_or_default(),
            inventory,
        });
    }
    Ok(machines)
}

fn text(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

fn nics(inventory: &Value) -> Vec<Value> {
    for key in ["nics", "network_interfaces", "interfaces"] {
        if let Some(items) = inventory.get(key).and_then(Value::as_array) {
            return items
                .iter()
                .filter(|item| item.is_object())
                .cloned()
                .collect();
        }
    }
    Vec::new()
}

fn nic_name(nic: &Value) -> String {
    for key in ["name", "interface", "device", "id"] {
        let value = text(nic.get(key));
        if !value.is_empty() {
            return value;
        }
    }
    String::new()
}

fn observed_bonds(inventory: &Value) -> Option<Vec<Value>> {
    for key in ["bonds", "bond_interfaces"] {
        if let Some(items) = inventory.get(key).and_then(Value::as_array) {
            return Some(
                items
                    .iter()
                    .filter(|item| item.is_object())
                    .cloned()
                    .collect(),
            );
        }
    }
    None
}

fn vlans(nic: &Value) -> Option<Vec<i64>> {
    for key in ["vlans", "vlan_ids"] {
        if let Some(items) = nic.get(key).and_then(Value::as_array) {
            return Some(items.iter().filter_map(Value::as_i64).collect::<Vec<i64>>());
        }
    }
    nic.get("vlan")
        .and_then(Value::as_i64)
        .map(|vlan| vec![vlan])
}

fn finding(
    code: &str,
    status: &str,
    network: &str,
    interface: &str,
    expected: Value,
    observed: Value,
) -> Value {
    json!({
        "code": code,
        "status": status,
        "network": network,
        "interface": interface,
        "expected": expected,
        "observed": observed,
    })
}

fn bond_findings(network: &Value, bond: &Value, observed: Option<&[Value]>) -> Vec<Value> {
    let name = text(bond.get("name"));
    let mode = text(bond.get("mode"));
    let members: Vec<String> = bond
        .get("interfaces")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let Some(observed) = observed else {
        return vec![finding(
            "HOST_BOND_EVIDENCE_MISSING",
            "unknown",
            &text(network.get("name")),
            &name,
            json!({"name": name, "mode": mode}),
            Value::Null,
        )];
    };
    let matched = observed.iter().find(|item| {
        ["name", "interface", "id"]
            .iter()
            .any(|key| text(item.get(key)) == name)
    });
    let Some(item) = matched else {
        return vec![finding(
            "HOST_BOND_MISSING",
            "fail",
            &text(network.get("name")),
            &name,
            Value::Null,
            Value::Null,
        )];
    };
    let mut findings = Vec::new();
    let observed_mode = text(item.get("mode")).or_else_nonempty(|| text(item.get("bond_mode")));
    if observed_mode.is_empty() {
        findings.push(finding(
            "HOST_BOND_MODE_UNKNOWN",
            "unknown",
            &text(network.get("name")),
            &name,
            Value::Null,
            Value::Null,
        ));
    } else if observed_mode != mode {
        findings.push(finding(
            "HOST_BOND_MODE_MISMATCH",
            "fail",
            &text(network.get("name")),
            &name,
            json!(mode),
            json!(observed_mode),
        ));
    }
    let mut observed_members: Vec<String> = Vec::new();
    for key in ["interfaces", "members", "slaves", "ports"] {
        if let Some(items) = item.get(key).and_then(Value::as_array) {
            observed_members = items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
            break;
        }
    }
    if observed_members.is_empty() {
        findings.push(finding(
            "HOST_BOND_MEMBERS_UNKNOWN",
            "unknown",
            &text(network.get("name")),
            &name,
            Value::Null,
            Value::Null,
        ));
    } else {
        let mut expected_sorted = members.clone();
        expected_sorted.sort();
        let mut observed_sorted = observed_members.clone();
        observed_sorted.sort();
        if expected_sorted != observed_sorted {
            findings.push(finding(
                "HOST_BOND_MEMBERS_MISMATCH",
                "fail",
                &text(network.get("name")),
                &name,
                json!(members),
                json!(observed_members),
            ));
        }
    }
    findings
}

trait NonEmpty {
    fn or_else_nonempty(self, other: impl FnOnce() -> String) -> String;
}

impl NonEmpty for String {
    fn or_else_nonempty(self, other: impl FnOnce() -> String) -> String {
        if self.is_empty() {
            other()
        } else {
            self
        }
    }
}

/// Compare the profile intent with one host's observed OS network data.
pub fn verify_host(profile_plan: &Value, role: &str, inventory: &Value) -> Value {
    let index: Map<String, Value> = nics(inventory)
        .into_iter()
        .filter_map(|nic| {
            let name = nic_name(&nic);
            (!name.is_empty()).then_some((name, nic))
        })
        .collect();
    let bonds = observed_bonds(inventory);
    let mut findings = Vec::new();
    let mut checked = Vec::new();
    for network in profile_plan
        .get("networks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let roles = network
            .get("host_roles")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let applies = roles.iter().any(|value| value.as_str() == Some(role));
        if !applies
            || !network
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true)
        {
            continue;
        }
        let name = text(network.get("name"));
        checked.push(json!(name));
        let bond = network.get("bond").filter(|bond| bond.is_object());
        let interface = if bond.is_some() {
            text(bond.and_then(|bond| bond.get("name")))
        } else {
            text(network.get("interface"))
        };
        let interfaces: Vec<String> = match bond {
            Some(bond) => bond
                .get("interfaces")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
            None => vec![text(network.get("interface"))],
        };
        let missing: Vec<String> = interfaces
            .iter()
            .filter(|item| !item.is_empty() && !index.contains_key(item.as_str()))
            .cloned()
            .collect();
        if !missing.is_empty() {
            findings.push(finding(
                "HOST_INTERFACE_MISSING",
                "fail",
                &name,
                &interface,
                json!(interfaces),
                json!(index.keys().cloned().collect::<Vec<String>>()),
            ));
        }
        if let Some(bond) = bond {
            findings.extend(bond_findings(&network, bond, bonds.as_deref()));
        }
        let mtu = network.get("mtu").and_then(Value::as_i64).unwrap_or(1500);
        let vlan = network.get("vlan").and_then(Value::as_i64);
        for item in &interfaces {
            let Some(nic) = index.get(item.as_str()) else {
                continue;
            };
            match nic.get("mtu").and_then(Value::as_i64) {
                None => findings.push(finding(
                    "HOST_MTU_UNKNOWN",
                    "unknown",
                    &name,
                    item,
                    json!(mtu),
                    Value::Null,
                )),
                Some(value) if value != mtu => findings.push(finding(
                    "HOST_MTU_MISMATCH",
                    "fail",
                    &name,
                    item,
                    json!(mtu),
                    json!(value),
                )),
                Some(_) => {}
            }
            if let Some(vlan) = vlan {
                match vlans(nic) {
                    None => findings.push(finding(
                        "HOST_VLAN_UNKNOWN",
                        "unknown",
                        &name,
                        item,
                        json!(vlan),
                        Value::Null,
                    )),
                    Some(values) if !values.contains(&vlan) => findings.push(finding(
                        "HOST_VLAN_MISMATCH",
                        "fail",
                        &name,
                        item,
                        json!(vlan),
                        json!(values),
                    )),
                    Some(_) => {}
                }
            }
        }
    }
    json!({
        "ok": findings.iter().all(|finding| finding.get("status") != Some(&json!("fail"))),
        "checked_networks": checked,
        "findings": findings.into_iter().take(20).collect::<Vec<Value>>(),
    })
}

fn sriov_report(spec: &Value, machines: &[ObservedMachine]) -> (i64, i64, Vec<Value>) {
    let policies: Vec<Value> = spec
        .get("sriov_node_policy_manifests")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if policies.is_empty() {
        return (0, 0, Vec::new());
    }
    let required = spec
        .get("worker_replicas")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let mut ready = 0;
    let mut findings = Vec::new();
    for machine in machines {
        let mut pci_index = Map::new();
        for nic in nics(&machine.inventory) {
            let pci = text(nic.get("pci_address")).or_else_nonempty(|| text(nic.get("pci")));
            if !pci.is_empty() {
                pci_index.insert(pci.to_lowercase(), nic);
            }
        }
        let mut ok = true;
        for policy in &policies {
            let policy_spec = policy.get("spec").filter(|value| value.is_object());
            let selector = policy_spec
                .and_then(|spec| spec.get("nicSelector"))
                .filter(|value| value.is_object());
            let expected: Vec<String> = selector
                .and_then(|selector| {
                    selector
                        .get("rootDevices")
                        .or_else(|| selector.get("pciAddresses"))
                })
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|item| item.to_string().to_lowercase())
                        .collect()
                })
                .unwrap_or_default();
            let num_vfs = policy_spec
                .and_then(|spec| spec.get("numVfs"))
                .and_then(Value::as_i64);
            let policy_name = policy
                .get("metadata")
                .and_then(|metadata| metadata.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("sriov")
                .to_string();
            for pci in expected {
                let Some(nic) = pci_index.get(&pci) else {
                    ok = false;
                    findings.push(json!({
                        "machine_id": machine.id,
                        "name": machine.name,
                        "policy": policy_name,
                        "code": "SRIOV_PCI_ADDRESS_MISSING",
                        "pci_address": pci,
                    }));
                    continue;
                };
                if let (Some(num_vfs), Some(total)) =
                    (num_vfs, nic.get("sriov_totalvfs").and_then(Value::as_i64))
                {
                    if total < num_vfs {
                        ok = false;
                        findings.push(json!({
                            "machine_id": machine.id,
                            "name": machine.name,
                            "policy": policy_name,
                            "code": "SRIOV_TOTALVFS_INSUFFICIENT",
                            "pci_address": pci,
                            "expected": num_vfs,
                            "observed": total,
                        }));
                    }
                }
            }
        }
        if ok {
            ready += 1;
        }
    }
    (required, ready, findings)
}

/// Build the readiness report for a deployment spec whose profile is set.
pub fn report(
    profile: &Value,
    spec: &Value,
    machines: &[ObservedMachine],
) -> Result<Value, String> {
    let plan = crate::infra_api::plan(profile)?;
    let required_control = spec
        .get("control_plane_replicas")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let required_worker = spec
        .get("worker_replicas")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let mut control_ready = 0;
    let mut worker_ready = 0;
    let mut blocked = Vec::new();
    let mut with_findings = Vec::new();
    let mut evidence = Vec::new();
    for machine in machines {
        evidence.push(json!({
            "machine_id": machine.id,
            "name": machine.name,
            "inventory_revision": machine.revision,
            "observed_at": machine.observed_at,
        }));
        let control = verify_host(&plan, "control_plane", &machine.inventory);
        let worker = verify_host(&plan, "worker", &machine.inventory);
        let control_ok = control.get("ok").and_then(Value::as_bool).unwrap_or(false);
        let worker_ok = worker.get("ok").and_then(Value::as_bool).unwrap_or(false);
        if control_ok {
            control_ready += 1;
        }
        if worker_ok {
            worker_ready += 1;
        }
        if !control_ok && !worker_ok {
            blocked.push(json!({
                "machine_id": machine.id,
                "name": machine.name,
                "reason": "network_verification_failed",
            }));
        }
        if !control_ok || !worker_ok {
            with_findings.push(json!({
                "machine_id": machine.id,
                "name": machine.name,
                "roles": {"control_plane": control, "worker": worker},
            }));
        }
    }
    let (required_sriov, sriov_ready, sriov_findings) = sriov_report(spec, machines);
    Ok(json!({
        "required_control_plane": required_control,
        "required_worker": required_worker,
        "control_plane_ready": control_ready,
        "worker_ready": worker_ready,
        "observed_machines": machines.len(),
        "blocked_machines": blocked,
        "machines_with_findings": with_findings,
        "required_sriov_workers": required_sriov,
        "sriov_ready": sriov_ready,
        "sriov_findings": sriov_findings,
        "evidence": evidence,
        "evaluated_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, false),
        "ready": control_ready >= required_control
            && worker_ready >= required_worker
            && (required_sriov == 0 || sriov_ready >= required_sriov),
    }))
}

/// Gate a cluster request on the readiness report, mirroring the platform's
/// refusal: an unready project never reaches the control plane.
pub async fn gate(
    state: &AppState,
    pool: &sqlx::AnyPool,
    project_id: &str,
    spec: &Value,
) -> Result<Option<Value>, (u16, String)> {
    let Some(profile) = spec
        .get("infra_network_profile")
        .filter(|value| value.is_object())
    else {
        return Ok(None);
    };
    let machines = load_machines(pool, project_id)
        .await
        .map_err(|error| (500u16, error))?;
    let readiness = report(profile, spec, &machines).map_err(|error| (400u16, error))?;
    if readiness
        .get("ready")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        Ok(Some(readiness))
    } else {
        let _ = state;
        Err((409, "NETWORK_READINESS_GATE_FAILED".to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine(inventory: Value) -> ObservedMachine {
        ObservedMachine {
            id: "m1".into(),
            name: "node1".into(),
            revision: 1,
            observed_at: "2026-01-01T00:00:00Z".into(),
            inventory,
        }
    }

    fn profile() -> Value {
        json!({
            "networks": [
                {"name": "control", "role": "control", "interface": "eno1", "mtu": 9000, "cidr": "10.10.0.0/24", "ip_pools": [{"start": "10.10.0.10", "end": "10.10.0.50"}],
                 "host_roles": ["control_plane", "worker"]},
                {"name": "data", "role": "data", "interface": "eno2", "mtu": 1500, "cidr": "10.20.0.0/24", "ip_pools": [{"start": "10.20.0.10", "end": "10.20.0.50"}],
                 "host_roles": ["control_plane", "worker"]},
                {"name": "storage-external", "role": "storage-external", "interface": "eno4", "mtu": 9000, "cidr": "10.40.0.0/24", "ip_pools": [{"start": "10.40.0.10", "end": "10.40.0.50"}],
                 "host_roles": ["worker", "storage"]},
                {"name": "storage", "role": "storage-internal", "interface": "eno3", "mtu": 9000, "cidr": "10.30.0.0/24", "ip_pools": [{"start": "10.30.0.10", "end": "10.30.0.50"}],
                 "host_roles": ["worker", "storage"]},
            ],
            "dns_servers": ["1.1.1.1"],
        })
    }

    #[test]
    fn a_host_with_both_links_and_matching_mtu_is_ready() {
        let inventory = json!({"nics": [
            {"name": "eno1", "mtu": 9000},
            {"name": "eno3", "mtu": 9000},
            {"name": "eno2", "mtu": 1500},
            {"name": "eno3", "mtu": 9000},
        ]});
        let plan = crate::infra_api::plan(&profile()).unwrap();
        let result = verify_host(&plan, "control_plane", &inventory);
        assert_eq!(result["ok"], json!(true));
    }

    #[test]
    fn a_host_missing_a_declared_interface_fails_with_a_finding() {
        let inventory = json!({"nics": [{"name": "eno1", "mtu": 9000}]});
        let plan = crate::infra_api::plan(&profile()).unwrap();
        let result = verify_host(&plan, "worker", &inventory);
        assert_eq!(result["ok"], json!(false));
        assert_eq!(
            result["findings"][0]["code"],
            json!("HOST_INTERFACE_MISSING")
        );
    }

    #[test]
    fn a_vlan_mismatch_fails() {
        let mut profile = profile();
        profile["networks"][1]["vlan"] = json!(20);
        let inventory = json!({"nics": [
            {"name": "eno1", "mtu": 9000},
            {"name": "eno2", "mtu": 1500, "vlans": [10]},
        ]});
        let plan = crate::infra_api::plan(&profile).unwrap();
        let result = verify_host(&plan, "worker", &inventory);
        assert_eq!(result["ok"], json!(false));
        assert!(result["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|finding| finding["code"] == json!("HOST_VLAN_MISMATCH")));
    }

    #[test]
    fn an_insufficient_fleet_is_not_ready() {
        let spec = json!({"control_plane_replicas": 1, "worker_replicas": 2});
        let inventory = json!({"nics": [
            {"name": "eno1", "mtu": 9000},
            {"name": "eno2", "mtu": 1500},
            {"name": "eno3", "mtu": 9000},
            {"name": "eno4", "mtu": 9000},
        ]});
        let report = report(&profile(), &spec, &[machine(inventory)]).unwrap();
        assert_eq!(report["ready"], json!(false));
        assert_eq!(report["worker_ready"], json!(1));
    }
}
