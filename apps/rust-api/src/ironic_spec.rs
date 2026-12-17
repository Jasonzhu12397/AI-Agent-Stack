//! Ironic workload contract shared by creation, dispatch and the EPH.
//!
//! The normaliser never invents a value: every absent required key fails with
//! its own code so the console can report the exact gap.

use std::net::Ipv4Addr;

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
        _ => None,
    }
}

fn ipv4(value: Option<&Value>, code: &str) -> Result<Ipv4Addr, String> {
    value
        .and_then(Value::as_str)
        .and_then(|text| text.parse::<Ipv4Addr>().ok())
        .ok_or_else(|| code.to_string())
}

fn ipv4_network(value: Option<&Value>, code: &str) -> Result<(Ipv4Addr, u8), String> {
    let text = value
        .and_then(Value::as_str)
        .ok_or_else(|| code.to_string())?;
    let (address, prefix) = text.split_once('/').ok_or_else(|| code.to_string())?;
    let address = address.parse::<Ipv4Addr>().map_err(|_| code.to_string())?;
    let prefix = prefix.parse::<u8>().map_err(|_| code.to_string())?;
    if prefix > 32 {
        return Err(code.to_string());
    }
    Ok((address, prefix))
}

fn in_network(address: Ipv4Addr, network: Ipv4Addr, prefix: u8) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    (u32::from(address) & mask) == (u32::from(network) & mask)
}

fn normalize_dhcp_range(value: &Value) -> Result<Value, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "IRONIC_DHCP_RANGE_INVALID".to_string())?;
    let (network, prefix) = ipv4_network(object.get("network_cidr"), "IRONIC_DHCP_RANGE_INVALID")?;
    let start = ipv4(object.get("range_begin"), "IRONIC_DHCP_RANGE_INVALID")?;
    let end = ipv4(object.get("range_end"), "IRONIC_DHCP_RANGE_INVALID")?;
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    let network_number = u32::from(network) & mask;
    let broadcast_number = network_number | !mask;
    if u32::from(start) > u32::from(end)
        || !in_network(start, network, prefix)
        || !in_network(end, network, prefix)
        || u32::from(start) == network_number
        || u32::from(end) == broadcast_number
    {
        return Err("IRONIC_DHCP_RANGE_INVALID".into());
    }
    let mut result = Map::new();
    result.insert(
        "networkCIDR".into(),
        json!(format!("{}/{prefix}", Ipv4Addr::from(network_number))),
    );
    result.insert("rangeBegin".into(), json!(start.to_string()));
    result.insert("rangeEnd".into(), json!(end.to_string()));
    if let Some(gateway) = object
        .get("gateway_address")
        .filter(|value| !value.is_null())
    {
        let address = ipv4(Some(gateway), "IRONIC_DHCP_GATEWAY_INVALID")?;
        if !in_network(address, network, prefix)
            || (u32::from(start)..=u32::from(end)).contains(&u32::from(address))
        {
            return Err("IRONIC_DHCP_GATEWAY_INVALID".into());
        }
        result.insert("gatewayAddress".into(), json!(address.to_string()));
    }
    Ok(Value::Object(result))
}

fn normalize_dhcp(value: &Value, ironic_version: &str) -> Result<Value, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "IRONIC_DHCP_CONFIG_INVALID".to_string())?;
    let mut result = Map::new();
    let has_main = ["network_cidr", "range_begin", "range_end"]
        .iter()
        .any(|key| object.get(*key).is_some_and(|value| !value.is_null()));
    let extra = object.get("extra_ranges");
    let extra = match extra {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) if items.len() <= 32 => items.clone(),
        _ => return Err("IRONIC_DHCP_RANGE_INVALID".into()),
    };
    if has_main {
        let main = normalize_dhcp_range(value)?;
        result.extend(main.as_object().expect("range object").clone());
    } else if extra.is_empty() {
        return Err("IRONIC_DHCP_RANGE_REQUIRED".into());
    }
    if !extra.is_empty() {
        let major = ironic_version
            .split('.')
            .next()
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(0);
        if major < 37 {
            return Err("IRONIC_DHCP_EXTRA_RANGES_VERSION_UNSUPPORTED".into());
        }
        let ranges = extra
            .iter()
            .map(normalize_dhcp_range)
            .collect::<Result<Vec<_>, _>>()?;
        result.insert("extraRanges".into(), json!(ranges));
    }
    let mut lease_ranges: Vec<(u32, u32)> = Vec::new();
    if has_main {
        let start = result
            .get("rangeBegin")
            .and_then(Value::as_str)
            .and_then(|value| value.parse::<Ipv4Addr>().ok())
            .ok_or_else(|| "IRONIC_DHCP_RANGE_INVALID".to_string())?;
        let end = result
            .get("rangeEnd")
            .and_then(Value::as_str)
            .and_then(|value| value.parse::<Ipv4Addr>().ok())
            .ok_or_else(|| "IRONIC_DHCP_RANGE_INVALID".to_string())?;
        lease_ranges.push((u32::from(start), u32::from(end)));
    }
    if let Some(Value::Array(ranges)) = result.get("extraRanges") {
        for range in ranges {
            let start = range
                .get("rangeBegin")
                .and_then(Value::as_str)
                .and_then(|value| value.parse::<Ipv4Addr>().ok())
                .ok_or_else(|| "IRONIC_DHCP_RANGE_INVALID".to_string())?;
            let end = range
                .get("rangeEnd")
                .and_then(Value::as_str)
                .and_then(|value| value.parse::<Ipv4Addr>().ok())
                .ok_or_else(|| "IRONIC_DHCP_RANGE_INVALID".to_string())?;
            lease_ranges.push((u32::from(start), u32::from(end)));
        }
    }
    lease_ranges.sort_unstable();
    for pair in lease_ranges.windows(2) {
        if pair[1].0 <= pair[0].1 {
            return Err("IRONIC_DHCP_RANGE_OVERLAP".into());
        }
    }
    if let Some(gateway) = object
        .get("gateway_address")
        .filter(|value| !value.is_null())
    {
        if !has_main {
            return Err("IRONIC_DHCP_GATEWAY_INVALID".into());
        }
        let address = ipv4(Some(gateway), "IRONIC_DHCP_GATEWAY_INVALID")?;
        let (network, prefix) =
            ipv4_network(object.get("network_cidr"), "IRONIC_DHCP_GATEWAY_INVALID")?;
        let start = result
            .get("rangeBegin")
            .and_then(Value::as_str)
            .and_then(|value| value.parse::<Ipv4Addr>().ok())
            .ok_or_else(|| "IRONIC_DHCP_RANGE_INVALID".to_string())?;
        let end = result
            .get("rangeEnd")
            .and_then(Value::as_str)
            .and_then(|value| value.parse::<Ipv4Addr>().ok())
            .ok_or_else(|| "IRONIC_DHCP_RANGE_INVALID".to_string())?;
        if !in_network(address, network, prefix)
            || (u32::from(start)..=u32::from(end)).contains(&u32::from(address))
        {
            return Err("IRONIC_DHCP_GATEWAY_INVALID".into());
        }
        result.insert("gatewayAddress".into(), json!(address.to_string()));
    }
    let dns = object.get("dns_address").filter(|value| !value.is_null());
    let serve_dns = object.get("serve_dns").filter(|value| !value.is_null());
    if dns.is_some() && serve_dns.is_some() {
        return Err("IRONIC_DHCP_DNS_CONFLICT".into());
    }
    if let Some(dns) = dns {
        let address = ipv4(Some(dns), "IRONIC_DHCP_DNS_INVALID")?;
        result.insert("dnsAddress".into(), json!(address.to_string()));
    }
    if let Some(serve_dns) = serve_dns {
        let flag = serve_dns
            .as_bool()
            .ok_or_else(|| "IRONIC_DHCP_CONFIG_INVALID".to_string())?;
        result.insert("serveDNS".into(), json!(flag));
    }
    for key in ["hosts", "ignore"] {
        if let Some(items) = object.get(key).filter(|value| !value.is_null()) {
            let list = items
                .as_array()
                .filter(|items| items.len() <= 4096)
                .ok_or_else(|| "IRONIC_DHCP_CONFIG_INVALID".to_string())?;
            if list.iter().any(|item| {
                item.as_str().is_none_or(|text| {
                    text.trim().is_empty() || text.len() > 512 || text.chars().any(char::is_control)
                })
            }) {
                return Err("IRONIC_DHCP_CONFIG_INVALID".into());
            }
            result.insert(
                key.into(),
                json!(list
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .collect::<Vec<_>>()),
            );
        }
    }
    Ok(Value::Object(result))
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
    networking.insert(
        "ipAddress".into(),
        json!(required_string(
            networking_value.get("ip_address"),
            "IRONIC_IP_ADDRESS_REQUIRED"
        )?),
    );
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
    for key in ["disable_host_network", "bind_interface"] {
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
    if let Some(dhcp) = networking_value
        .get("dhcp")
        .filter(|value| !value.is_null())
    {
        if networking
            .get("disableHostNetwork")
            .and_then(Value::as_bool)
            == Some(true)
        {
            return Err("IRONIC_DHCP_HOST_NETWORK_REQUIRED".into());
        }
        networking.insert(
            "dhcp".into(),
            normalize_dhcp(
                dhcp,
                object
                    .get("version")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )?,
        );
    }
    let high_availability = object
        .get("high_availability")
        .filter(|value| !value.is_null());
    if let Some(high_availability) = high_availability {
        let enabled = high_availability
            .as_bool()
            .ok_or_else(|| "IRONIC_HIGH_AVAILABILITY_INVALID".to_string())?;
        if enabled && networking.contains_key("dhcp") {
            return Err("IRONIC_DHCP_HA_UNSUPPORTED".into());
        }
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
    if let Some(high_availability) = high_availability {
        normalized.insert("highAvailability".into(), high_availability.clone());
    }
    Ok(Value::Object(normalized))
}

/// Fill only absent `networking.interface` and `ip_address` keys.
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
    for key in ["interface", "ip_address"] {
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
            "networking": {"interface": "eno1", "ip_address": "10.0.0.5"},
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
    fn dhcp_service_uses_a_validated_range_object() {
        let mut spec = valid();
        spec["networking"]["dhcp"] = json!({
            "network_cidr": "10.0.0.0/24",
            "range_begin": "10.0.0.100",
            "range_end": "10.0.0.180",
            "gateway_address": "10.0.0.1",
            "serve_dns": true
        });
        let normalized = normalize(&spec).unwrap();
        assert_eq!(
            normalized["networking"]["dhcp"]["rangeBegin"],
            json!("10.0.0.100")
        );
        assert_eq!(
            normalized["networking"]["dhcp"]["gatewayAddress"],
            json!("10.0.0.1")
        );
        assert_eq!(normalized["networking"]["ipAddress"], json!("10.0.0.5"));
    }

    #[test]
    fn dhcp_service_rejects_boolean_and_invalid_ranges() {
        let mut spec = valid();
        spec["networking"]["dhcp"] = json!(true);
        assert_eq!(normalize(&spec).unwrap_err(), "IRONIC_DHCP_CONFIG_INVALID");
        spec["networking"]["dhcp"] = json!({
            "network_cidr": "10.0.0.0/24",
            "range_begin": "10.0.1.10",
            "range_end": "10.0.1.20"
        });
        assert_eq!(normalize(&spec).unwrap_err(), "IRONIC_DHCP_RANGE_INVALID");
    }

    #[test]
    fn dhcp_service_rejects_overlapping_ranges_and_gateway_inside_pool() {
        let mut spec = valid();
        spec["networking"]["dhcp"] = json!({
            "network_cidr": "10.0.0.0/24",
            "range_begin": "10.0.0.100",
            "range_end": "10.0.0.180",
            "gateway_address": "10.0.0.120"
        });
        assert_eq!(normalize(&spec).unwrap_err(), "IRONIC_DHCP_GATEWAY_INVALID");

        spec["networking"]["dhcp"] = json!({
            "extra_ranges": [
                {
                    "network_cidr": "10.1.0.0/24",
                    "range_begin": "10.1.0.100",
                    "range_end": "10.1.0.180"
                },
                {
                    "network_cidr": "10.1.0.128/25",
                    "range_begin": "10.1.0.170",
                    "range_end": "10.1.0.200"
                }
            ]
        });
        spec["version"] = json!("37.0.0");
        assert_eq!(normalize(&spec).unwrap_err(), "IRONIC_DHCP_RANGE_OVERLAP");
    }

    #[test]
    fn dhcp_extra_ranges_require_ironic_37_or_newer() {
        let mut spec = valid();
        spec["networking"]["dhcp"] = json!({
            "extra_ranges": [{
                "network_cidr": "10.1.0.0/24",
                "range_begin": "10.1.0.100",
                "range_end": "10.1.0.180"
            }]
        });
        assert_eq!(
            normalize(&spec).unwrap_err(),
            "IRONIC_DHCP_EXTRA_RANGES_VERSION_UNSUPPORTED"
        );
    }

    #[test]
    fn dhcp_service_rejects_ha_and_disabled_host_network() {
        let mut spec = valid();
        spec["networking"]["dhcp"] = json!({
            "network_cidr": "10.0.0.0/24",
            "range_begin": "10.0.0.100",
            "range_end": "10.0.0.180"
        });
        spec["high_availability"] = json!(true);
        assert_eq!(normalize(&spec).unwrap_err(), "IRONIC_DHCP_HA_UNSUPPORTED");
        spec["high_availability"] = json!(false);
        spec["networking"]["disable_host_network"] = json!(true);
        assert_eq!(
            normalize(&spec).unwrap_err(),
            "IRONIC_DHCP_HOST_NETWORK_REQUIRED"
        );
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
