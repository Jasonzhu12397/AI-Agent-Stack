//! Rook-Ceph addon contract: validate and normalize what the console sends.
//!
//! The addon owns two networks of its own (Ceph replication and client traffic)
//! that must never overlap the worker control/data networks, so an enabled plan
//! fails closed on ambiguous input instead of being repaired downstream.

use serde_json::{json, Map, Value};
use std::net::{Ipv4Addr, Ipv6Addr};

#[derive(Debug, PartialEq, Eq)]
pub struct StorageAddonError(pub String);

impl StorageAddonError {
    fn new(code: &str) -> Self {
        Self(code.to_string())
    }
}

type Result<T> = std::result::Result<T, StorageAddonError>;

#[derive(Clone, Copy, Debug)]
struct Network {
    version: u8,
    bits: u128,
    prefix: u8,
}

fn parse_cidr(value: &Value, code: &str) -> Result<Network> {
    let text = value
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or_else(|| StorageAddonError::new(code))?;
    let (address, prefix) = text
        .split_once('/')
        .ok_or_else(|| StorageAddonError::new(code))?;
    let prefix: u8 = prefix.parse().map_err(|_| StorageAddonError::new(code))?;
    if let Ok(address) = address.parse::<Ipv4Addr>() {
        if !(8..=32).contains(&prefix) {
            return Err(StorageAddonError::new(code));
        }
        let bits = u32::from(address) as u128;
        let mask = mask_for(32, prefix);
        if bits & !mask != 0 {
            return Err(StorageAddonError::new(code));
        }
        return Ok(Network {
            version: 4,
            bits,
            prefix,
        });
    }
    if let Ok(address) = address.parse::<Ipv6Addr>() {
        if !(8..=128).contains(&prefix) {
            return Err(StorageAddonError::new(code));
        }
        let bits = u128::from(address);
        let mask = mask_for(128, prefix);
        if bits & !mask != 0 {
            return Err(StorageAddonError::new(code));
        }
        return Ok(Network {
            version: 6,
            bits,
            prefix,
        });
    }
    Err(StorageAddonError::new(code))
}

fn mask_for(width: u32, prefix: u8) -> u128 {
    if prefix == 0 {
        0
    } else {
        let host = width - prefix as u32;
        let full = if width == 128 {
            u128::MAX
        } else {
            (1u128 << width) - 1
        };
        full & !((1u128 << host) - 1)
    }
}

fn overlaps(a: Network, b: Network) -> bool {
    if a.version != b.version {
        return false;
    }
    let width: u32 = if a.version == 4 { 32 } else { 128 };
    let prefix = a.prefix.min(b.prefix);
    let mask = mask_for(width, prefix);
    (a.bits & mask) == (b.bits & mask)
}

fn valid_name(value: &Value, code: &str) -> Result<String> {
    let text = value.as_str().ok_or_else(|| StorageAddonError::new(code))?;
    if text.is_empty() || text.len() > 63 {
        return Err(StorageAddonError::new(code));
    }
    let bytes = text.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return Err(StorageAddonError::new(code));
    }
    if !bytes[bytes.len() - 1].is_ascii_lowercase() && !bytes[bytes.len() - 1].is_ascii_digit() {
        return Err(StorageAddonError::new(code));
    }
    if !bytes
        .iter()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
    {
        return Err(StorageAddonError::new(code));
    }
    Ok(text.to_string())
}

fn valid_interface(value: &Value, code: &str) -> Result<String> {
    let text = value.as_str().ok_or_else(|| StorageAddonError::new(code))?;
    if text.is_empty() || text.len() > 15 {
        return Err(StorageAddonError::new(code));
    }
    if !text
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'))
    {
        return Err(StorageAddonError::new(code));
    }
    Ok(text.to_string())
}

fn integer(value: &Value) -> Option<i64> {
    value.as_i64().filter(|_| !value.is_boolean())
}

fn network_segment(
    value: &Value,
    prefix_code: &str,
    forbidden: &[Network],
    forbidden_interfaces: &[String],
) -> Result<Value> {
    let object = value
        .as_object()
        .ok_or_else(|| StorageAddonError::new(&format!("{prefix_code}_INVALID")))?;
    let name = valid_name(
        object.get("name").unwrap_or(&Value::Null),
        &format!("{prefix_code}_NAME_INVALID"),
    )?;
    let interface = valid_interface(
        object.get("interface").unwrap_or(&Value::Null),
        &format!("{prefix_code}_INTERFACE_INVALID"),
    )?;
    if forbidden_interfaces.contains(&interface) {
        return Err(StorageAddonError::new(&format!(
            "{prefix_code}_INTERFACE_COLLISION"
        )));
    }
    let cidr = parse_cidr(
        object.get("cidr").unwrap_or(&Value::Null),
        &format!("{prefix_code}_CIDR_INVALID"),
    )?;
    for other in forbidden {
        if cidr.version == other.version && overlaps(cidr, *other) {
            return Err(StorageAddonError::new(&format!(
                "{prefix_code}_CIDR_OVERLAP"
            )));
        }
    }
    let mtu = match object.get("mtu") {
        None | Some(Value::Null) => 9000,
        Some(value) => integer(value)
            .filter(|mtu| (576..=9216).contains(mtu))
            .ok_or_else(|| StorageAddonError::new(&format!("{prefix_code}_MTU_INVALID")))?,
    };
    let vlan = match object.get("vlan") {
        None | Some(Value::Null) => Value::Null,
        Some(value) => {
            let vlan = integer(value)
                .filter(|vlan| (1..=4094).contains(vlan))
                .ok_or_else(|| StorageAddonError::new(&format!("{prefix_code}_VLAN_INVALID")))?;
            json!(vlan)
        }
    };
    Ok(json!({
        "name": name,
        "interface": interface,
        "cidr": object.get("cidr").and_then(Value::as_str).unwrap_or("").to_string(),
        "mtu": mtu,
        "vlan": vlan,
        "ipam": object.get("ipam").cloned().unwrap_or_else(|| json!("whereabouts")),
    }))
}

fn storage_nodes(value: &Value) -> Result<Vec<Value>> {
    let list = value
        .as_array()
        .filter(|list| !list.is_empty())
        .ok_or_else(|| StorageAddonError::new("STORAGE_ADDON_NODES_REQUIRED"))?;
    let mut nodes = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for item in list {
        let object = item
            .as_object()
            .ok_or_else(|| StorageAddonError::new("STORAGE_ADDON_NODE_INVALID"))?;
        let name = valid_name(
            object.get("name").unwrap_or(&Value::Null),
            "STORAGE_ADDON_NODE_NAME_INVALID",
        )?;
        if names.contains(&name) {
            return Err(StorageAddonError::new("STORAGE_ADDON_NODE_DUPLICATE"));
        }
        names.push(name.clone());
        let devices = object
            .get("devices")
            .and_then(Value::as_array)
            .filter(|devices| !devices.is_empty())
            .ok_or_else(|| StorageAddonError::new("STORAGE_ADDON_NODE_DEVICES_REQUIRED"))?;
        let mut normalized: Vec<String> = Vec::new();
        for device in devices {
            let path = device
                .as_str()
                .ok_or_else(|| StorageAddonError::new("STORAGE_ADDON_DEVICE_PATH_INVALID"))?;
            let valid = path.strip_prefix("/dev/").map(|rest| {
                !rest.is_empty()
                    && rest.len() <= 120
                    && rest
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-'))
            });
            if !valid.unwrap_or(false) || path.contains("..") {
                return Err(StorageAddonError::new("STORAGE_ADDON_DEVICE_PATH_INVALID"));
            }
            if !normalized.contains(&path.to_string()) {
                normalized.push(path.to_string());
            }
        }
        normalized.sort();
        nodes.push(json!({"name": name, "devices": normalized}));
    }
    Ok(nodes)
}

fn valid_image(value: &Value, code: &str) -> Result<String> {
    let text = value.as_str().ok_or_else(|| StorageAddonError::new(code))?;
    let (image, tag) = text
        .rsplit_once(':')
        .ok_or_else(|| StorageAddonError::new(code))?;
    if image.is_empty() || tag.is_empty() {
        return Err(StorageAddonError::new(code));
    }
    if !image
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '-'))
    {
        return Err(StorageAddonError::new(code));
    }
    if !tag
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(StorageAddonError::new(code));
    }
    Ok(text.to_string())
}

fn valid_rook_version(value: &Value) -> Result<String> {
    let code = "STORAGE_ADDON_ROOK_VERSION_INVALID";
    let text = value.as_str().ok_or_else(|| StorageAddonError::new(code))?;
    let rest = text
        .strip_prefix('v')
        .ok_or_else(|| StorageAddonError::new(code))?;
    let parts: Vec<&str> = rest.split('.').collect();
    if parts.len() != 3
        || parts
            .iter()
            .any(|part| part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()))
    {
        return Err(StorageAddonError::new(code));
    }
    Ok(text.to_string())
}

fn contract_forbidden(contract: &Value) -> Result<(Vec<Network>, Vec<String>)> {
    let object = contract
        .as_object()
        .ok_or_else(|| StorageAddonError::new("STORAGE_ADDON_WORKER_NETWORK_CONTRACT_INVALID"))?;
    let mut networks = Vec::new();
    for field in ["control_plane_cidr", "data_plane_cidr"] {
        networks.push(parse_cidr(
            object.get(field).unwrap_or(&Value::Null),
            "STORAGE_ADDON_WORKER_NETWORK_CIDR_INVALID",
        )?);
    }
    let mut interfaces = Vec::new();
    for field in ["control_plane_interface", "data_plane_interface"] {
        if let Some(interface) = object.get(field).and_then(Value::as_str) {
            if !interface.is_empty() {
                interfaces.push(interface.to_string());
            }
        }
    }
    Ok((networks, interfaces))
}

/// Validate and normalize a storage addon spec.
///
/// `worker_network_contract` is the worker control/data binding, when the spec
/// carries one; its subnets and interfaces are forbidden for storage traffic.
pub fn plan(value: &Value, worker_network_contract: Option<&Value>) -> Result<Value> {
    let object = value
        .as_object()
        .ok_or_else(|| StorageAddonError::new("STORAGE_ADDON_SPEC_INVALID"))?;
    let enabled = object
        .get("enabled")
        .and_then(Value::as_bool)
        .ok_or_else(|| StorageAddonError::new("STORAGE_ADDON_ENABLED_REQUIRED"))?;
    if !enabled {
        return Ok(json!({"enabled": false, "type": "rook-ceph"}));
    }
    if let Some(kind) = object.get("type") {
        if kind.as_str() != Some("rook-ceph") {
            return Err(StorageAddonError::new("STORAGE_ADDON_TYPE_UNSUPPORTED"));
        }
    }
    let (mut forbidden, forbidden_interfaces) = match worker_network_contract {
        Some(contract) => contract_forbidden(contract)?,
        None => (Vec::new(), Vec::new()),
    };
    let network = object
        .get("network")
        .and_then(Value::as_object)
        .ok_or_else(|| StorageAddonError::new("STORAGE_ADDON_NETWORK_REQUIRED"))?;
    let internal = network_segment(
        network.get("internal").unwrap_or(&Value::Null),
        "STORAGE_ADDON_INTERNAL",
        &forbidden,
        &forbidden_interfaces,
    )?;
    let internal_network = parse_cidr(
        internal.get("cidr").unwrap_or(&Value::Null),
        "STORAGE_ADDON_INTERNAL_CIDR_INVALID",
    )?;
    forbidden.push(internal_network);
    let external = network_segment(
        network.get("external").unwrap_or(&Value::Null),
        "STORAGE_ADDON_EXTERNAL",
        &forbidden,
        &forbidden_interfaces,
    )?;
    if internal["interface"] == external["interface"] {
        return Err(StorageAddonError::new(
            "STORAGE_ADDON_INTERNAL_EXTERNAL_INTERFACE_COLLISION",
        ));
    }
    if internal["name"] == external["name"] {
        return Err(StorageAddonError::new(
            "STORAGE_ADDON_INTERNAL_EXTERNAL_NAME_COLLISION",
        ));
    }

    let namespace = valid_name(
        object.get("namespace").unwrap_or(&json!("rook-ceph")),
        "STORAGE_ADDON_NAMESPACE_INVALID",
    )?;
    let operator_namespace = valid_name(
        object
            .get("operator_namespace")
            .unwrap_or(&json!("rook-ceph")),
        "STORAGE_ADDON_OPERATOR_NAMESPACE_INVALID",
    )?;
    if namespace != operator_namespace {
        return Err(StorageAddonError::new("STORAGE_ADDON_NAMESPACE_MISMATCH"));
    }
    let cluster_name = valid_name(
        object.get("cluster_name").unwrap_or(&json!("rook-ceph")),
        "STORAGE_ADDON_CLUSTER_NAME_INVALID",
    )?;
    let rook_version = valid_rook_version(object.get("rook_version").unwrap_or(&Value::Null))?;
    let ceph_image = valid_image(
        object.get("ceph_image").unwrap_or(&Value::Null),
        "STORAGE_ADDON_CEPH_IMAGE_INVALID",
    )?;
    let data_dir = object
        .get("data_dir_host_path")
        .cloned()
        .unwrap_or_else(|| json!("/var/lib/rook"));
    let data_dir_text = data_dir.as_str().unwrap_or("");
    if !data_dir_text.starts_with('/')
        || data_dir_text.contains("..")
        || data_dir_text.contains('\\')
    {
        return Err(StorageAddonError::new("STORAGE_ADDON_DATA_DIR_INVALID"));
    }

    let storage = object
        .get("storage")
        .and_then(Value::as_object)
        .ok_or_else(|| StorageAddonError::new("STORAGE_ADDON_STORAGE_REQUIRED"))?;
    let nodes = storage_nodes(storage.get("nodes").unwrap_or(&Value::Null))?;
    let replication = match storage.get("replication") {
        None | Some(Value::Null) => 3,
        Some(value) => integer(value)
            .filter(|count| (1..=5).contains(count))
            .ok_or_else(|| StorageAddonError::new("STORAGE_ADDON_REPLICATION_INVALID"))?,
    };
    let failure_domain = storage
        .get("failure_domain")
        .and_then(Value::as_str)
        .unwrap_or("host")
        .to_string();
    if !matches!(failure_domain.as_str(), "host" | "rack" | "zone") {
        return Err(StorageAddonError::new(
            "STORAGE_ADDON_FAILURE_DOMAIN_INVALID",
        ));
    }
    if (nodes.len() as i64) < replication {
        return Err(StorageAddonError::new(
            "STORAGE_ADDON_NODE_COUNT_BELOW_REPLICATION",
        ));
    }
    let count = |field: &str, default: i64| -> Result<i64> {
        let nested = object.get(field).and_then(Value::as_object);
        match nested.and_then(|object| object.get("count")) {
            None | Some(Value::Null) => Ok(default),
            Some(value) => integer(value)
                .filter(|count| (1..=9).contains(count))
                .ok_or_else(|| {
                    StorageAddonError::new(&format!(
                        "STORAGE_ADDON_{}_COUNT_INVALID",
                        field.to_uppercase()
                    ))
                }),
        }
    };
    let mon_count = count("mon", 3)?;
    let mgr_count = count("mgr", 2)?;
    if mon_count > nodes.len() as i64 {
        return Err(StorageAddonError::new(
            "STORAGE_ADDON_MON_COUNT_EXCEEDS_NODES",
        ));
    }
    if mon_count % 2 == 0 {
        return Err(StorageAddonError::new(
            "STORAGE_ADDON_MON_COUNT_MUST_BE_ODD",
        ));
    }
    let dashboard = object
        .get("dashboard")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let dashboard = dashboard
        .as_object()
        .ok_or_else(|| StorageAddonError::new("STORAGE_ADDON_DASHBOARD_INVALID"))?;
    let dashboard_enabled = match dashboard.get("enabled") {
        None => true,
        Some(value) => value
            .as_bool()
            .ok_or_else(|| StorageAddonError::new("STORAGE_ADDON_DASHBOARD_INVALID"))?,
    };
    let dashboard_ssl = match dashboard.get("ssl") {
        None => true,
        Some(value) => value
            .as_bool()
            .ok_or_else(|| StorageAddonError::new("STORAGE_ADDON_DASHBOARD_INVALID"))?,
    };
    let classes = object
        .get("storage_classes")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let classes = classes
        .as_object()
        .ok_or_else(|| StorageAddonError::new("STORAGE_ADDON_STORAGE_CLASSES_INVALID"))?;
    let block = match classes.get("block") {
        None => true,
        Some(value) => value
            .as_bool()
            .ok_or_else(|| StorageAddonError::new("STORAGE_ADDON_STORAGE_CLASSES_INVALID"))?,
    };
    let filesystem = match classes.get("filesystem") {
        None => false,
        Some(value) => value
            .as_bool()
            .ok_or_else(|| StorageAddonError::new("STORAGE_ADDON_STORAGE_CLASSES_INVALID"))?,
    };
    if !block && !filesystem {
        return Err(StorageAddonError::new(
            "STORAGE_ADDON_STORAGE_CLASS_REQUIRED",
        ));
    }
    let field = |name: &str, default: &str, code: &str| -> Result<String> {
        match classes.get(name) {
            None => Ok(default.to_string()),
            Some(value) => valid_name(value, code),
        }
    };
    let block_pool = field(
        "block_pool",
        "rook-ceph-blockpool",
        "STORAGE_ADDON_BLOCK_POOL_INVALID",
    )?;
    let filesystem_name = field(
        "filesystem_name",
        "rook-ceph-filesystem",
        "STORAGE_ADDON_FILESYSTEM_NAME_INVALID",
    )?;
    let block_class = field(
        "block_class",
        "ceph-rbd",
        "STORAGE_ADDON_BLOCK_CLASS_INVALID",
    )?;
    let filesystem_class = field(
        "filesystem_class",
        "cephfs",
        "STORAGE_ADDON_FILESYSTEM_CLASS_INVALID",
    )?;
    let operator_install = match object.get("operator_install") {
        None => true,
        Some(value) => value
            .as_bool()
            .ok_or_else(|| StorageAddonError::new("STORAGE_ADDON_OPERATOR_INSTALL_INVALID"))?,
    };
    let timeout = match object.get("timeout_seconds") {
        None => 3600,
        Some(value) => integer(value)
            .filter(|seconds| (300..=7200).contains(seconds))
            .ok_or_else(|| StorageAddonError::new("STORAGE_ADDON_TIMEOUT_INVALID"))?,
    };
    let mut normalized = Map::new();
    normalized.insert("enabled".into(), json!(true));
    normalized.insert("type".into(), json!("rook-ceph"));
    normalized.insert("namespace".into(), json!(namespace));
    normalized.insert("operator_namespace".into(), json!(operator_namespace));
    normalized.insert("cluster_name".into(), json!(cluster_name));
    normalized.insert("rook_version".into(), json!(rook_version));
    normalized.insert("ceph_image".into(), json!(ceph_image));
    normalized.insert("data_dir_host_path".into(), json!(data_dir));
    normalized.insert(
        "network".into(),
        json!({"internal": internal, "external": external}),
    );
    normalized.insert(
        "storage".into(),
        json!({"nodes": nodes, "replication": replication, "failure_domain": failure_domain}),
    );
    normalized.insert("mon".into(), json!({"count": mon_count}));
    normalized.insert("mgr".into(), json!({"count": mgr_count}));
    normalized.insert(
        "dashboard".into(),
        json!({"enabled": dashboard_enabled, "ssl": dashboard_ssl}),
    );
    normalized.insert(
        "storage_classes".into(),
        json!({
            "block": block,
            "filesystem": filesystem,
            "block_pool": block_pool,
            "block_class": block_class,
            "filesystem_name": filesystem_name,
            "filesystem_class": filesystem_class,
        }),
    );
    normalized.insert("operator_install".into(), json!(operator_install));
    normalized.insert("timeout_seconds".into(), json!(timeout));
    Ok(Value::Object(normalized))
}

/// Worker control/data binding carried by the spec, if any.
pub fn worker_contract(spec: &Value) -> Option<Value> {
    spec.get("worker_network_contract")
        .filter(|value| value.is_object())
        .cloned()
        .or_else(|| {
            let provisioning = spec.get("worker_provisioning")?;
            provisioning
                .get("worker_network_contract")
                .or_else(|| provisioning.get("network_contract"))
                .filter(|value| value.is_object())
                .cloned()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Value {
        json!({
            "enabled": true,
            "rook_version": "v1.14.0",
            "ceph_image": "quay.io/ceph/ceph:v18.2.2",
            "network": {
                "internal": {"name": "ceph-internal", "interface": "eno3", "cidr": "10.30.0.0/24", "mtu": 9000},
                "external": {"name": "ceph-external", "interface": "eno4", "cidr": "10.40.0.0/24", "mtu": 9000},
            },
            "storage": {
                "nodes": [
                    {"name": "node-1", "devices": ["/dev/sdb", "/dev/sdc", "/dev/sdb"]},
                    {"name": "node-2", "devices": ["/dev/sdb"]},
                    {"name": "node-3", "devices": ["/dev/sdb"]},
                ],
            },
        })
    }

    #[test]
    fn a_full_plan_is_normalized() {
        let plan = plan(&base(), None).unwrap();
        assert_eq!(plan["type"], json!("rook-ceph"));
        assert_eq!(plan["network"]["internal"]["ipam"], json!("whereabouts"));
        assert_eq!(
            plan["storage"]["nodes"][0]["devices"],
            json!(["/dev/sdb", "/dev/sdc"])
        );
        assert_eq!(plan["mon"]["count"], json!(3));
        assert_eq!(plan["storage_classes"]["filesystem"], json!(false));
    }

    #[test]
    fn a_storage_subnet_may_not_overlap_worker_networks() {
        let contract =
            json!({"control_plane_cidr": "10.30.0.0/24", "data_plane_cidr": "10.20.0.0/24"});
        let error = plan(&base(), Some(&contract)).unwrap_err();
        assert_eq!(error.0, "STORAGE_ADDON_INTERNAL_CIDR_OVERLAP");
    }

    #[test]
    fn an_interface_may_not_collide_with_the_worker_binding() {
        let contract = json!({
            "control_plane_cidr": "10.10.0.0/24",
            "data_plane_cidr": "10.20.0.0/24",
            "control_plane_interface": "eno3",
        });
        let error = plan(&base(), Some(&contract)).unwrap_err();
        assert_eq!(error.0, "STORAGE_ADDON_INTERNAL_INTERFACE_COLLISION");
    }

    #[test]
    fn replication_beyond_the_node_list_fails() {
        let mut spec = base();
        spec["storage"]["replication"] = json!(4);
        let error = plan(&spec, None).unwrap_err();
        assert_eq!(error.0, "STORAGE_ADDON_NODE_COUNT_BELOW_REPLICATION");
    }

    #[test]
    fn an_even_mon_count_is_refused() {
        let mut spec = base();
        spec["mon"] = json!({"count": 2});
        let error = plan(&spec, None).unwrap_err();
        assert_eq!(error.0, "STORAGE_ADDON_MON_COUNT_MUST_BE_ODD");
    }

    #[test]
    fn a_disabled_addon_ignores_the_rest() {
        let plan = plan(&json!({"enabled": false}), None).unwrap();
        assert_eq!(plan, json!({"enabled": false, "type": "rook-ceph"}));
    }

    #[test]
    fn a_device_path_may_not_escape_dev() {
        let mut spec = base();
        spec["storage"]["nodes"][0]["devices"] = json!(["/dev/../etc/passwd"]);
        let error = plan(&spec, None).unwrap_err();
        assert_eq!(error.0, "STORAGE_ADDON_DEVICE_PATH_INVALID");
    }

    #[test]
    fn worker_contract_is_read_from_worker_provisioning() {
        let spec = json!({"worker_provisioning": {"network_contract": {"control_plane_cidr": "10.10.0.0/24"}}});
        assert!(worker_contract(&spec).unwrap()["control_plane_cidr"].is_string());
    }
}
