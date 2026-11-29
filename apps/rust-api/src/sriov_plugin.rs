//! Validate and normalize the SR-IOV device plugin pools a cluster requests.
//!
//! Pools become ConfigMaps rendered by the target agent, so the platform
//! validates them once here: names, node selectors, resource selectors and
//! cross-pool conflicts (the same PCI function cannot be claimed twice, and
//! two ConfigMaps cannot be selected by the same nodes).

use serde_json::{json, Map, Value};
use std::collections::HashMap;

fn is_pool_name(value: &str) -> bool {
    if value.is_empty() || value.len() > 63 {
        return false;
    }
    let chars: Vec<char> = value.chars().collect();
    let first = chars[0];
    let last = chars[chars.len() - 1];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    if !(last.is_ascii_lowercase() || last.is_ascii_digit()) {
        return false;
    }
    chars
        .iter()
        .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || *ch == '-')
}

fn is_configmap_name(value: &str) -> bool {
    is_pool_name(value)
}

fn is_bdf(value: &str) -> bool {
    let chars: Vec<char> = value.chars().collect();
    if chars.len() != 12 {
        return false;
    }
    let hex = |ch: char| ch.is_ascii_hexdigit();
    chars[0..4].iter().all(|ch| hex(*ch))
        && chars[4] == ':'
        && chars[5..7].iter().all(|ch| hex(*ch))
        && chars[7] == ':'
        && chars[8..10].iter().all(|ch| hex(*ch))
        && chars[10] == '.'
        && chars[11].is_ascii_digit()
        && ('0'..='7').contains(&chars[11])
}

fn is_resource_name(value: &str) -> bool {
    if value.is_empty() || value.len() > 128 {
        return false;
    }
    let first = value.chars().next().unwrap_or(' ');
    if !(first.is_ascii_alphanumeric()) {
        return false;
    }
    value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '.' || ch == '-')
}

fn is_prefix(value: &str) -> bool {
    if value.is_empty() || value.len() > 63 {
        return false;
    }
    let first = value.chars().next().unwrap_or(' ');
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '.' || ch == '-')
}

fn is_vendor(value: &str) -> bool {
    value.len() == 4 && value.chars().all(|ch| ch.is_ascii_hexdigit())
}

fn strings(value: Option<&Value>) -> Option<Vec<String>> {
    let items = value?.as_array()?;
    let mut out = Vec::new();
    for item in items {
        out.push(item.as_str()?.to_string());
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn yaml_object(value: &Value) -> Result<Value, ()> {
    match value {
        Value::String(text) => {
            if text.len() > 1024 * 1024 {
                return Err(());
            }
            serde_yaml::from_str::<serde_yaml::Value>(text)
                .ok()
                .and_then(|yaml| serde_json::to_value(yaml).ok())
                .ok_or(())
        }
        other => Ok(other.clone()),
    }
}

fn normalize_toleration(value: &Value) -> Result<Value, String> {
    let value = match value {
        Value::String(text) => {
            if text.len() > 16 * 1024 {
                return Err("SRIOV_DEVICE_PLUGIN_TOLERATION_INVALID".into());
            }
            serde_yaml::from_str::<serde_yaml::Value>(text)
                .ok()
                .and_then(|yaml| serde_json::to_value(yaml).ok())
                .ok_or_else(|| "SRIOV_DEVICE_PLUGIN_TOLERATION_INVALID".to_string())?
        }
        other => other.clone(),
    };
    let object = value
        .as_object()
        .ok_or_else(|| "SRIOV_DEVICE_PLUGIN_TOLERATION_INVALID".to_string())?;
    let effect = object.get("effect").and_then(Value::as_str).unwrap_or("");
    if !["NoSchedule", "PreferNoSchedule", "NoExecute"].contains(&effect) {
        return Err("SRIOV_DEVICE_PLUGIN_TOLERATION_INVALID".into());
    }
    let key = object.get("key").and_then(Value::as_str).unwrap_or("");
    if key.is_empty() {
        return Err("SRIOV_DEVICE_PLUGIN_TOLERATION_INVALID".into());
    }
    let operator = object.get("operator").and_then(Value::as_str).unwrap_or("");
    if !["Equal", "Exists"].contains(&operator) {
        return Err("SRIOV_DEVICE_PLUGIN_TOLERATION_INVALID".into());
    }
    let toleration_value = object.get("value");
    if operator == "Equal" {
        let present = toleration_value
            .and_then(Value::as_str)
            .map(|text| !text.is_empty())
            .unwrap_or(false);
        if !present {
            return Err("SRIOV_DEVICE_PLUGIN_TOLERATION_INVALID".into());
        }
        return Ok(json!({
            "effect": effect,
            "key": key,
            "operator": operator,
            "value": toleration_value.cloned().unwrap_or(Value::Null),
        }));
    }
    let absent = match toleration_value {
        None | Some(Value::Null) => true,
        Some(Value::String(text)) => text.is_empty(),
        _ => false,
    };
    if !absent {
        return Err("SRIOV_DEVICE_PLUGIN_TOLERATION_INVALID".into());
    }
    Ok(json!({"effect": effect, "key": key, "operator": operator}))
}

fn normalize_pool_resources(config: &Value) -> Result<Vec<Value>, String> {
    let object = config
        .as_object()
        .ok_or_else(|| "SRIOV_DEVICE_PLUGIN_RESOURCE_LIST_REQUIRED".to_string())?;
    let resources = object
        .get("resourceList")
        .and_then(Value::as_array)
        .ok_or_else(|| "SRIOV_DEVICE_PLUGIN_RESOURCE_LIST_REQUIRED".to_string())?;
    if resources.is_empty() {
        return Err("SRIOV_DEVICE_PLUGIN_RESOURCE_LIST_REQUIRED".into());
    }
    let mut normalized = Vec::new();
    let mut identities: Vec<(String, String)> = Vec::new();
    let mut pool_devices: Vec<String> = Vec::new();
    for resource in resources {
        let object = resource
            .as_object()
            .ok_or_else(|| "SRIOV_DEVICE_PLUGIN_RESOURCE_INVALID".to_string())?;
        let name = object
            .get("resourceName")
            .and_then(Value::as_str)
            .unwrap_or("");
        let prefix = object
            .get("resourcePrefix")
            .and_then(Value::as_str)
            .unwrap_or("");
        let rdma = object.get("isRdma").and_then(Value::as_bool);
        let selectors = object
            .get("selectors")
            .filter(|value| value.is_object())
            .ok_or_else(|| "SRIOV_DEVICE_PLUGIN_RESOURCE_INVALID".to_string())?;
        if !is_resource_name(name) || !is_prefix(prefix) || rdma.is_none() {
            return Err("SRIOV_DEVICE_PLUGIN_RESOURCE_INVALID".into());
        }
        let identity = (prefix.to_string(), name.to_string());
        if identities.contains(&identity) {
            return Err("SRIOV_DEVICE_PLUGIN_RESOURCE_DUPLICATE".into());
        }
        identities.push(identity);
        let vendors = strings(selectors.get("vendors"))
            .filter(|items| items.iter().all(|item| is_vendor(item)))
            .ok_or_else(|| "SRIOV_DEVICE_PLUGIN_SELECTORS_INVALID".to_string())?;
        let drivers = strings(selectors.get("drivers"))
            .ok_or_else(|| "SRIOV_DEVICE_PLUGIN_SELECTORS_INVALID".to_string())?;
        let root_devices = strings(selectors.get("rootDevices"))
            .filter(|items| items.iter().all(|item| is_bdf(item)))
            .ok_or_else(|| "SRIOV_DEVICE_PLUGIN_SELECTORS_INVALID".to_string())?;
        let selector_rdma = selectors
            .get("isRdma")
            .and_then(Value::as_bool)
            .ok_or_else(|| "SRIOV_DEVICE_PLUGIN_SELECTORS_INVALID".to_string())?;
        if Some(selector_rdma) != rdma {
            return Err("SRIOV_DEVICE_PLUGIN_SELECTORS_INVALID".into());
        }
        let devices: Vec<String> = root_devices
            .iter()
            .map(|item| item.to_lowercase())
            .collect();
        let mut unique = devices.clone();
        unique.sort();
        unique.dedup();
        if unique.len() != devices.len() {
            return Err("SRIOV_DEVICE_PLUGIN_ROOT_DEVICE_DUPLICATE".into());
        }
        if devices.iter().any(|device| pool_devices.contains(device)) {
            return Err("SRIOV_DEVICE_PLUGIN_ROOT_DEVICE_DUPLICATE".into());
        }
        pool_devices.extend(devices.iter().cloned());
        normalized.push(json!({
            "resourceName": name,
            "resourcePrefix": prefix,
            "isRdma": rdma.unwrap(),
            "selectors": {
                "vendors": vendors.iter().map(|item| item.to_lowercase()).collect::<Vec<String>>(),
                "drivers": drivers,
                "rootDevices": devices,
                "isRdma": selector_rdma,
            },
        }));
    }
    Ok(normalized)
}

/// Validate a pool map and return it normalized in the same shape the target
/// agent renders.
pub fn validate(value: &Value) -> Result<Value, String> {
    let pools = value
        .as_object()
        .filter(|object| !object.is_empty())
        .ok_or_else(|| "SRIOV_DEVICE_PLUGIN_POOLS_REQUIRED".to_string())?;
    let mut normalized = Map::new();
    let mut configmaps: HashMap<String, Value> = HashMap::new();
    let mut device_configmap: HashMap<String, String> = HashMap::new();
    let mut assignments: Vec<(String, Map<String, Value>)> = Vec::new();
    for (pool_name, pool) in pools {
        if !is_pool_name(pool_name) {
            return Err("SRIOV_DEVICE_PLUGIN_POOL_NAME_INVALID".into());
        }
        let pool = pool
            .as_object()
            .ok_or_else(|| "SRIOV_DEVICE_PLUGIN_POOL_INVALID".to_string())?;
        let selectors = pool
            .get("node_selectors")
            .and_then(Value::as_object)
            .filter(|object| {
                !object.is_empty()
                    && object
                        .values()
                        .all(|item| item.as_str().map(|text| !text.is_empty()).unwrap_or(false))
            })
            .ok_or_else(|| "SRIOV_DEVICE_PLUGIN_NODE_SELECTORS_REQUIRED_OR_INVALID".to_string())?;
        let configmap_name = pool
            .get("sriov_network_device_plugin_configmap_name")
            .and_then(Value::as_str)
            .ok_or_else(|| "SRIOV_DEVICE_PLUGIN_CONFIGMAP_NAME_INVALID".to_string())?;
        if !is_configmap_name(configmap_name) {
            return Err("SRIOV_DEVICE_PLUGIN_CONFIGMAP_NAME_INVALID".into());
        }
        let raw = pool
            .get("sriov_network_device_plugin_configmap_data")
            .ok_or_else(|| "SRIOV_DEVICE_PLUGIN_RESOURCE_LIST_REQUIRED".to_string())?;
        let config = yaml_object(raw)
            .map_err(|_| "SRIOV_DEVICE_PLUGIN_CONFIGMAP_DATA_INVALID".to_string())?;
        let resources = normalize_pool_resources(&config)?;
        let tolerations = match pool.get("tolerations") {
            None => Vec::new(),
            Some(Value::Array(items)) => {
                let mut out = Vec::new();
                for item in items {
                    out.push(normalize_toleration(item)?);
                }
                out
            }
            Some(_) => return Err("SRIOV_DEVICE_PLUGIN_TOLERATIONS_INVALID".into()),
        };
        for (prior_configmap, prior_selectors) in &assignments {
            let overlap = !prior_selectors.iter().any(|(key, value)| {
                selectors
                    .get(key)
                    .map(|mine| mine != value)
                    .unwrap_or(false)
            });
            if prior_configmap != configmap_name && overlap {
                return Err("SRIOV_DEVICE_PLUGIN_POOL_NODE_SELECTORS_OVERLAP".into());
            }
        }
        assignments.push((configmap_name.to_string(), selectors.clone()));
        let normalized_config = json!({"resourceList": resources});
        if let Some(previous) = configmaps.get(configmap_name) {
            if previous != &normalized_config {
                return Err("SRIOV_DEVICE_PLUGIN_CONFIGMAP_CONTENT_CONFLICT".into());
            }
        }
        let devices: Vec<String> = normalized_config["resourceList"]
            .as_array()
            .unwrap_or(&Vec::new())
            .iter()
            .filter_map(|resource| resource["selectors"]["rootDevices"].as_array().cloned())
            .flatten()
            .filter_map(|value| value.as_str().map(str::to_string))
            .collect();
        let first_seen = !configmaps.contains_key(configmap_name);
        configmaps.insert(configmap_name.to_string(), normalized_config.clone());
        if first_seen {
            for device in &devices {
                if let Some(owner) = device_configmap.get(device) {
                    if owner != configmap_name {
                        return Err(
                            "SRIOV_DEVICE_PLUGIN_ROOT_DEVICE_ASSIGNED_TO_MULTIPLE_CONFIGMAPS"
                                .into(),
                        );
                    }
                }
                device_configmap.insert(device.clone(), configmap_name.to_string());
            }
        }
        normalized.insert(
            pool_name.clone(),
            json!({
                "node_selectors": selectors,
                "tolerations": tolerations,
                "sriov_network_device_plugin_configmap_name": configmap_name,
                "sriov_network_device_plugin_configmap_data": normalized_config,
            }),
        );
    }
    Ok(Value::Object(normalized))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool() -> Value {
        json!({
            "nodes": {
                "node_selectors": {"role": "worker"},
                "sriov_network_device_plugin_configmap_name": "sriov-dp",
                "sriov_network_device_plugin_configmap_data": {
                    "resourceList": [{
                        "resourceName": "sriov_net",
                        "resourcePrefix": "intel.com",
                        "isRdma": false,
                        "selectors": {
                            "vendors": ["8086"],
                            "drivers": ["ice"],
                            "rootDevices": ["0000:3B:00.0"],
                            "isRdma": false,
                        },
                    }],
                },
                "tolerations": [{"effect": "NoSchedule", "key": "node-role", "operator": "Exists"}],
            }
        })
    }

    #[test]
    fn a_valid_pool_is_normalized() {
        let normalized = validate(&pool()).unwrap();
        let resource =
            &normalized["nodes"]["sriov_network_device_plugin_configmap_data"]["resourceList"][0];
        assert_eq!(
            resource["selectors"]["rootDevices"][0],
            json!("0000:3b:00.0")
        );
        assert_eq!(
            normalized["nodes"]["tolerations"][0]["operator"],
            json!("Exists")
        );
    }

    #[test]
    fn an_empty_pool_map_is_refused() {
        assert_eq!(
            validate(&json!({})).unwrap_err(),
            "SRIOV_DEVICE_PLUGIN_POOLS_REQUIRED"
        );
    }

    #[test]
    fn a_duplicate_pci_function_inside_one_pool_is_refused() {
        let mut value = pool();
        let resource =
            value["nodes"]["sriov_network_device_plugin_configmap_data"]["resourceList"][0].clone();
        value["nodes"]["sriov_network_device_plugin_configmap_data"]["resourceList"]
            .as_array_mut()
            .unwrap()
            .push(resource);
        assert_eq!(
            validate(&value).unwrap_err(),
            "SRIOV_DEVICE_PLUGIN_RESOURCE_DUPLICATE"
        );
    }

    #[test]
    fn the_same_pci_function_in_two_configmaps_is_refused() {
        let mut value = json!({"pools": pool()["nodes"].clone()});
        let second = pool()["nodes"].clone();
        let mut second = second.as_object().unwrap().clone();
        second.insert(
            "sriov_network_device_plugin_configmap_name".into(),
            json!("sriov-dp-2"),
        );
        second.insert("node_selectors".into(), json!({"role": "control"}));
        value["second"] = Value::Object(second);
        assert_eq!(
            validate(&value).unwrap_err(),
            "SRIOV_DEVICE_PLUGIN_ROOT_DEVICE_ASSIGNED_TO_MULTIPLE_CONFIGMAPS"
        );
    }
}
