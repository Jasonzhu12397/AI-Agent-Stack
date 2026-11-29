//! Derive the install artifacts a cluster spec needs from its network plan.
//!
//! The profile alone is intent; the EPH installs from manifests. This module
//! turns the validated plan into the same artifacts the old runtime stamped on
//! the spec: the normalized profile, the network spec, per-role networkData
//! templates, IP pools, SR-IOV node policies and the storage network binding.

use serde_json::{json, Value};

const NETWORK_SPEC_VERSION: i64 = 2;

fn network_by_role<'a>(plan: &'a Value, role: &str) -> Option<&'a Value> {
    plan.get("networks")?
        .as_array()?
        .iter()
        .find(|network| network.get("role").and_then(Value::as_str) == Some(role))
}

fn link_id(plan: &Value, network: &Value) -> Result<String, String> {
    crate::infra_api::link_id(plan, network)
}

fn derive_network_spec(plan: &Value) -> Result<Value, String> {
    let Some(control) = network_by_role(plan, "control") else {
        return Err("INFRA_NETWORK_CONTROL_DATA_REQUIRED".into());
    };
    let Some(data) = network_by_role(plan, "data") else {
        return Err("INFRA_NETWORK_CONTROL_DATA_REQUIRED".into());
    };
    let control_cidr = control
        .get("cidr")
        .and_then(Value::as_str)
        .map(str::to_string);
    let data_cidr = data.get("cidr").and_then(Value::as_str).map(str::to_string);
    let (Some(control_cidr), Some(data_cidr)) = (control_cidr, data_cidr) else {
        return Err("INFRA_NETWORK_CONTROL_DATA_CIDR_REQUIRED".into());
    };
    let control_link = link_id(plan, control)?;
    let data_link = link_id(plan, data)?;
    if control_link == data_link {
        return Err("INFRA_NETWORK_CONTROL_DATA_INTERFACE_COLLISION".into());
    }
    let dns = plan
        .get("dns_servers")
        .cloned()
        .unwrap_or_else(|| json!([]));
    let mut spec = json!({
        "control_plane_interface": control_link,
        "control_plane_cidr": control_cidr,
        "data_plane_interface": data_link,
        "data_plane_cidr": data_cidr,
        "data_plane_mtu": data.get("mtu").cloned().unwrap_or(json!(1500)),
        "network_spec_version": NETWORK_SPEC_VERSION,
    });
    if !dns.as_array().map(Vec::is_empty).unwrap_or(true) {
        spec["dns_servers"] = dns;
    }
    Ok(spec)
}

fn sriov_policies(plan: &Value) -> Result<Vec<Value>, String> {
    let mut documents = Vec::new();
    for network in plan
        .get("networks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        if network.get("role").and_then(Value::as_str) != Some("sriov") {
            continue;
        }
        let addresses: Vec<Value> = network
            .get("pci_addresses")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if addresses.is_empty() {
            continue;
        }
        let name =
            crate::infra_api::dns_name(network.get("name").and_then(Value::as_str).unwrap_or(""))?;
        documents.push(json!({
            "apiVersion": "sriovnetwork.openshift.io/v1",
            "kind": "SriovNetworkNodePolicy",
            "metadata": {"name": name, "namespace": "sriov-network-operator"},
            "spec": {
                "nodeSelector": {"feature.node.kubernetes.io/network-sriov.capable": "true"},
                "numVfs": network.get("num_vfs").cloned().unwrap_or(json!(0)),
                "nicSelector": {"rootDevices": addresses},
                "deviceType": "netdevice",
                "isRdma": false,
                "resourceName": name,
            },
        }));
    }
    Ok(documents)
}

fn ip_pools(plan: &Value, cluster_name: &str, namespace: &str) -> Result<Vec<Value>, String> {
    if crate::infra_api::dns_name(cluster_name).is_err() {
        return Err("INFRA_NETWORK_CLUSTER_NAME_INVALID".into());
    }
    let mut documents = Vec::new();
    for network in plan
        .get("networks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let pools: Vec<Value> = network
            .get("ip_pools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if pools.is_empty() {
            continue;
        }
        let name =
            crate::infra_api::dns_name(network.get("name").and_then(Value::as_str).unwrap_or(""))?;
        let mut spec = json!({
            "clusterName": cluster_name,
            "namePrefix": format!("{name}-"),
            "pools": pools,
        });
        if let Some(gateway) = network.get("gateway_ipv4").and_then(Value::as_str) {
            spec["gateway"] = json!(gateway);
        }
        documents.push(json!({
            "apiVersion": "ipam.metal3.io/v1alpha1",
            "kind": "IPPool",
            "metadata": {"name": name, "namespace": namespace},
            "spec": spec,
        }));
    }
    Ok(documents)
}

fn storage_network(plan: &Value) -> Option<Value> {
    let internal = network_by_role(plan, "storage-internal")?;
    let external = network_by_role(plan, "storage-external")?;
    Some(json!({
        "internal": {"name": internal.get("name").cloned().unwrap_or(Value::Null)},
        "external": {"name": external.get("name").cloned().unwrap_or(Value::Null)},
    }))
}

/// Stamp the derived artifacts onto a spec. Returns an error code when the
/// profile cannot produce a consistent network spec.
pub fn apply(
    spec: &mut Value,
    plan: &Value,
    cluster_name: &str,
    namespace: &str,
) -> Result<(), String> {
    let network_spec = derive_network_spec(plan)?;
    let rendered = crate::infra_api::render(plan)?;
    let role_data = rendered
        .get("role_network_data")
        .cloned()
        .unwrap_or_else(|| json!({}));
    spec["infra_network_profile"] = json!({
        "networks": plan.get("networks").cloned().unwrap_or_else(|| json!([])),
        "dns_servers": plan.get("dns_servers").cloned().unwrap_or_else(|| json!([])),
    });
    spec["network_spec"] = network_spec;
    spec["data_template"] = role_data
        .get("control_plane")
        .cloned()
        .unwrap_or(Value::Null);
    spec["worker_data_template"] = role_data.get("worker").cloned().unwrap_or(Value::Null);
    spec["storage_data_template"] = role_data.get("storage").cloned().unwrap_or(Value::Null);
    spec["ip_pool_manifests"] = json!(ip_pools(plan, cluster_name, namespace)?);
    spec["sriov_node_policy_manifests"] = json!(sriov_policies(plan)?);
    if let Some(addresses) = spec.get("eph_network_addresses").and_then(Value::as_object) {
        spec["eph_network"] = crate::eph_network::render(plan, addresses)?;
    }
    if let Some(network) = storage_network(plan) {
        if let Some(addon) = spec.get_mut("storage_addon").and_then(Value::as_object_mut) {
            if addon.get("enabled") == Some(&json!(true))
                && addon.get("network").map(Value::is_null).unwrap_or(true)
            {
                addon.insert("network".into(), network);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(vlan: Option<i64>) -> Value {
        let mut data = json!({
            "name": "data", "role": "data", "interface": "eno2", "mtu": 1500,
            "cidr": "10.20.0.0/24", "ip_pools": [{"start": "10.20.0.10", "end": "10.20.0.20", "prefix": 24}],
            "host_roles": ["control_plane", "worker", "storage"],
        });
        if let Some(vlan) = vlan {
            data["vlan"] = json!(vlan);
        }
        json!({
            "networks": [
                {"name": "control", "role": "control", "interface": "eno1", "mtu": 9000,
                 "cidr": "10.10.0.0/24", "ip_pools": [{"start": "10.10.0.10", "end": "10.10.0.20", "prefix": 24}],
                 "host_roles": ["control_plane", "worker", "storage"]},
                data,
                {"name": "storage", "role": "storage-internal", "interface": "eno3", "mtu": 9000,
                 "cidr": "10.30.0.0/24", "ip_pools": [{"start": "10.30.0.10", "end": "10.30.0.20", "prefix": 24}],
                 "host_roles": ["storage"]},
                {"name": "storage-ext", "role": "storage-external", "interface": "eno4", "mtu": 9000,
                 "cidr": "10.40.0.0/24", "ip_pools": [{"start": "10.40.0.10", "end": "10.40.0.20", "prefix": 24}],
                 "host_roles": ["storage"]},
                {"name": "sriov-1", "role": "sriov", "interface": "eno5", "mtu": 1500, "pci_addresses": ["0000:3b:00.0"], "num_vfs": 8,
                 "host_roles": ["worker"]},
            ],
            "dns_servers": ["10.10.0.53"],
        })
    }

    #[test]
    fn stamps_network_spec_templates_and_pools() {
        let plan = crate::infra_api::plan(&profile(None)).unwrap();
        let mut spec = json!({"storage_addon": {"enabled": true}});
        apply(&mut spec, &plan, "lab", "metal3").unwrap();
        assert_eq!(
            spec["network_spec"]["control_plane_interface"],
            json!("eno1")
        );
        assert_eq!(spec["network_spec"]["data_plane_interface"], json!("eno2"));
        assert_eq!(spec["network_spec"]["network_spec_version"], json!(2));
        assert_eq!(spec["ip_pool_manifests"].as_array().unwrap().len(), 4);
        assert_eq!(
            spec["sriov_node_policy_manifests"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            spec["data_template"]["networks"]["ipv4"]
                .as_array()
                .map(Vec::len),
            Some(2)
        );
        assert!(
            spec["worker_data_template"]["networks"]["ipv4"]
                .as_array()
                .unwrap()
                .len()
                >= 2
        );
        assert_eq!(
            spec["storage_addon"]["network"]["internal"]["name"],
            json!("storage")
        );
    }

    #[test]
    fn a_vlan_names_the_sub_interface() {
        let plan = crate::infra_api::plan(&profile(Some(100))).unwrap();
        let mut spec = json!({});
        apply(&mut spec, &plan, "lab", "metal3").unwrap();
        assert_eq!(
            spec["network_spec"]["data_plane_interface"],
            json!("eno2.100")
        );
    }

    #[test]
    fn ip_pools_carry_the_cluster_name() {
        let plan = crate::infra_api::plan(&profile(None)).unwrap();
        let mut spec = json!({});
        apply(&mut spec, &plan, "lab-cluster", "metal3").unwrap();
        assert_eq!(
            spec["ip_pool_manifests"][0]["spec"]["clusterName"],
            json!("lab-cluster")
        );
        assert_eq!(
            spec["ip_pool_manifests"][0]["metadata"]["namespace"],
            json!("metal3")
        );
    }
}
