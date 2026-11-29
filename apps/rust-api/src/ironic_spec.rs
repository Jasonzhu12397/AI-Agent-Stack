//! Ironic workload contract shared by creation, dispatch and the EPH.
//!
//! The normaliser never invents a value: every absent required key fails with
//! its own code so the console can report the exact gap.

use serde_json::{json, Map, Value};

const CR_NAMESPACE: &str = "baremetal-operator-system";

const REQUIRED_IMAGES: [&str; 3] = ["ironic", "deploy_ramdisk_downloader", "keepalived"];

fn image_key(key: &str) -> Option<&'static str> {
    match key {
        "ironic" => Some("ironic"),
        "deploy_ramdisk_downloader" => Some("deployRamdiskDownloader"),
        "keepalived" => Some("keepalived"),
        "deploy_ramdisk_branch" => Some("deployRamdiskBranch"),
        _ => None,
    }
}

fn network_string_key(key: &str) -> Option<&'static str> {
    match key {
        "interface" => Some("interface"),
        "ip_address" => Some("ipAddress"),
        "external_ip" => Some("externalIP"),
        "external_callback_url" => Some("externalCallbackURL"),
        "image_server_external_url" => Some("imageServerExternalURL"),
        "ip_address_manager" => Some("ipAddressManager"),
        _ => None,
    }
}

fn network_integer_key(key: &str) -> Option<&'static str> {
    match key {
        "api_port" => Some("apiPort"),
        "rpc_port" => Some("rpcPort"),
        "image_server_port" => Some("imageServerPort"),
        "image_server_tls_port" => Some("imageServerTLSPort"),
        _ => None,
    }
}

fn network_boolean_key(key: &str) -> Option<&'static str> {
    match key {
        "disable_host_network" => Some("disableHostNetwork"),
        "bind_interface" => Some("bindInterface"),
        "dhcp" => Some("dhcp"),
        _ => None,
    }
}

fn required_string(value: Option<&Value>, code: &str) -> Result<String, String> {
    match value.and_then(Value::as_str).map(str::trim) {
        Some(text) if !text.is_empty() && text.len() <= 512 => Ok(text.to_string()),
        _ => Err(code.to_string()),
    }
}

fn integer(value: &Value) -> Option<i64> {
    value.as_i64().filter(|_| !value.is_boolean())
}

/// Normalize a platform `ironic` block into the camelCase CR spec.
pub fn normalize(value: &Value) -> Result<Value, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "IRONIC_SPEC_INVALID".to_string())?;
    if let Some(namespace) = object.get("namespace") {
        if namespace.as_str() != Some(CR_NAMESPACE) {
            return Err("IRONIC_NAMESPACE_UNSUPPORTED".into());
        }
    }
    let images_value = object
        .get("images")
        .and_then(Value::as_object)
        .ok_or_else(|| "IRONIC_IMAGES_REQUIRED".to_string())?;
    let mut images = Map::new();
    for key in [
        "ironic",
        "deploy_ramdisk_downloader",
        "keepalived",
        "deploy_ramdisk_branch",
    ] {
        let cr_key = image_key(key).unwrap_or(key);
        if REQUIRED_IMAGES.contains(&key) {
            let image = required_string(images_value.get(key), "IRONIC_IMAGE_REQUIRED")?;
            images.insert(cr_key.to_string(), json!(image));
        } else if let Some(value) = images_value.get(key).filter(|value| !value.is_null()) {
            let image = required_string(Some(value), "IRONIC_IMAGE_INVALID")?;
            images.insert(cr_key.to_string(), json!(image));
        }
    }
    let networking_value = object
        .get("networking")
        .and_then(Value::as_object)
        .ok_or_else(|| "IRONIC_NETWORKING_REQUIRED".to_string())?;
    let mut networking = Map::new();
    networking.insert(
        "interface".into(),
        json!(required_string(
            networking_value.get("interface"),
            "IRONIC_INTERFACE_REQUIRED"
        )?),
    );
    if networking_value.get("dhcp").and_then(Value::as_bool) != Some(true) {
        networking.insert(
            "ipAddress".into(),
            json!(required_string(
                networking_value.get("ip_address"),
                "IRONIC_IP_ADDRESS_REQUIRED"
            )?),
        );
    }
    for key in [
        "external_ip",
        "external_callback_url",
        "image_server_external_url",
        "ip_address_manager",
    ] {
        if networking_value.contains_key(key) {
            continue;
        }
        if let Some(value) = networking_value.get(key).filter(|value| !value.is_null()) {
            let text = required_string(Some(value), "IRONIC_NETWORKING_INVALID")?;
            networking.insert(
                network_string_key(key).unwrap_or(key).to_string(),
                json!(text),
            );
        }
    }
    for key in [
        "api_port",
        "rpc_port",
        "image_server_port",
        "image_server_tls_port",
    ] {
        let Some(value) = networking_value.get(key).filter(|value| !value.is_null()) else {
            continue;
        };
        let port = integer(value)
            .filter(|port| (1..=65535).contains(port))
            .ok_or_else(|| "IRONIC_NETWORKING_INVALID".to_string())?;
        networking.insert(
            network_integer_key(key).unwrap_or(key).to_string(),
            json!(port),
        );
    }
    for key in ["disable_host_network", "bind_interface", "dhcp"] {
        let Some(value) = networking_value.get(key).filter(|value| !value.is_null()) else {
            continue;
        };
        let flag = value
            .as_bool()
            .ok_or_else(|| "IRONIC_NETWORKING_INVALID".to_string())?;
        networking.insert(
            network_boolean_key(key).unwrap_or(key).to_string(),
            json!(flag),
        );
    }
    if let Some(value) = networking_value.get("mac_addresses") {
        let list = value
            .as_array()
            .filter(|list| (1..=16).contains(&list.len()))
            .ok_or_else(|| "IRONIC_NETWORKING_INVALID".to_string())?;
        let mut addresses = Vec::new();
        for item in list {
            let address = item
                .as_str()
                .map(str::trim)
                .filter(|address| !address.is_empty())
                .ok_or_else(|| "IRONIC_NETWORKING_INVALID".to_string())?;
            addresses.push(json!(address));
        }
        networking.insert("macAddresses".into(), json!(addresses));
    }
    let mut normalized = Map::new();
    normalized.insert(
        "apiCredentialsName".into(),
        json!(required_string(
            object.get("api_credentials_name"),
            "IRONIC_CREDENTIALS_REQUIRED"
        )?),
    );
    normalized.insert(
        "version".into(),
        json!(required_string(
            object.get("version"),
            "IRONIC_VERSION_REQUIRED"
        )?),
    );
    normalized.insert("images".into(), Value::Object(images));
    normalized.insert("networking".into(), Value::Object(networking));
    Ok(Value::Object(normalized))
}

/// Fill only absent `networking.interface` / `ip_address` / `dhcp` keys.
///
/// Returns the updated config and the provenance labels actually used.
pub fn apply_provisioning_defaults(
    ironic: &Value,
    defaults: &Value,
    sources: &[String],
) -> (Value, Vec<String>) {
    let Some(object) = ironic.as_object() else {
        return (ironic.clone(), Vec::new());
    };
    let mut networking = object
        .get("networking")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut filled = Vec::new();
    for key in ["interface", "ip_address", "dhcp"] {
        let present = match networking.get(key) {
            None | Some(Value::Null) => false,
            Some(Value::String(text)) => !text.is_empty(),
            Some(Value::Bool(flag)) => *flag,
            Some(_) => true,
        };
        if present {
            continue;
        }
        let value = defaults.get(key).cloned().unwrap_or(Value::Null);
        let usable = match &value {
            Value::Null => false,
            Value::String(text) => !text.is_empty(),
            _ => true,
        };
        if !usable {
            continue;
        }
        networking.insert(key.to_string(), value);
        filled.push(key.to_string());
    }
    if filled.is_empty() {
        return (ironic.clone(), Vec::new());
    }
    let used = sources
        .iter()
        .filter(|label| {
            let key = match label.as_str() {
                "interface" => "interface",
                "ip_address" | "ip_address_subnet" => "ip_address",
                "dhcp" => "dhcp",
                _ => return false,
            };
            filled.iter().any(|filled| filled == key)
        })
        .cloned()
        .collect();
    let mut updated = object.clone();
    updated.insert("networking".into(), Value::Object(networking));
    (Value::Object(updated), used)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid() -> Value {
        json!({
            "api_credentials_name": "ironic-credentials",
            "version": "24.0.0",
            "images": {
                "ironic": "quay.io/metal3-io/ironic:main",
                "deploy_ramdisk_downloader": "quay.io/metal3-io/ironic-ipa-downloader:main",
                "keepalived": "quay.io/metal3-io/keepalived:main",
            },
            "networking": {"interface": "eno1", "ip_address": "10.0.0.5", "dhcp": false},
        })
    }

    #[test]
    fn a_valid_config_becomes_camel_case() {
        let normalized = normalize(&valid()).unwrap();
        assert_eq!(
            normalized["apiCredentialsName"],
            json!("ironic-credentials")
        );
        assert!(normalized["images"]["deployRamdiskDownloader"].is_string());
        assert_eq!(normalized["networking"]["ipAddress"], json!("10.0.0.5"));
        assert_eq!(normalized["images"]["deployRamdiskBranch"], Value::Null);
    }

    #[test]
    fn dhcp_does_not_require_a_static_address() {
        let mut spec = valid();
        spec["networking"] = json!({"interface": "eno1", "dhcp": true});
        let normalized = normalize(&spec).unwrap();
        assert!(normalized["networking"].get("ipAddress").is_none());
        assert_eq!(normalized["networking"]["dhcp"], json!(true));
    }

    #[test]
    fn a_static_config_without_an_address_fails() {
        let mut spec = valid();
        spec["networking"] = json!({"interface": "eno1"});
        assert_eq!(normalize(&spec).unwrap_err(), "IRONIC_IP_ADDRESS_REQUIRED");
    }

    #[test]
    fn a_foreign_namespace_is_refused() {
        let mut spec = valid();
        spec["namespace"] = json!("default");
        assert_eq!(
            normalize(&spec).unwrap_err(),
            "IRONIC_NAMESPACE_UNSUPPORTED"
        );
    }

    #[test]
    fn defaults_only_fill_absent_keys_and_report_their_source() {
        let mut spec = valid();
        spec["networking"] = json!({});
        let defaults = json!({"interface": "eno2", "ip_address": "10.0.0.9", "dhcp": false});
        let (updated, used) = apply_provisioning_defaults(
            &spec,
            &defaults,
            &["interface".into(), "ip_address_subnet".into()],
        );
        assert_eq!(updated["networking"]["interface"], json!("eno2"));
        assert_eq!(updated["networking"]["ip_address"], json!("10.0.0.9"));
        assert_eq!(
            used,
            vec!["interface".to_string(), "ip_address_subnet".to_string()]
        );
    }
}
