#![allow(clippy::result_large_err)]

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::Cursor;
use std::net::Ipv4Addr;

use base64::Engine;
use calamine::{open_workbook_from_rs, Data, Reader, Xlsx};

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Map, Value};
use sqlx::Row;

use crate::proxy::AppState;
use crate::tenancy::project_access;

const ROLES: [&str; 9] = [
    "control",
    "data",
    "storage-internal",
    "storage-external",
    "sriov",
    "roce",
    "provisioning",
    "bmc",
    "secondary",
];

const HOST_ROLES: [&str; 3] = ["control_plane", "worker", "storage"];

#[derive(Clone)]
struct Network {
    index: i64,
    name: String,
    role: String,
    enabled: bool,
    vlan: Option<i64>,
    mtu: i64,
    dhcp: bool,
    default_route: bool,
    cidr: Option<String>,
    gateway: Option<String>,
    ip_pools: Vec<Value>,
    bond: Option<Value>,
    interface: Option<String>,
    pci_addresses: Vec<String>,
    num_vfs: i64,
    data_plane: String,
    host_roles: Vec<String>,
    allocations: BTreeMap<String, String>,
}

fn fail(code: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"detail": code}))).into_response()
}

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"detail": "Database is not configured."})),
    )
        .into_response()
}

fn db_error(error: impl std::fmt::Display) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({"detail": format!("Database error: {error}")})),
    )
        .into_response()
}

fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({"detail": "Project not found."})),
    )
        .into_response()
}

fn is_name(value: &str) -> bool {
    if value.is_empty() || value.len() > 63 {
        return false;
    }
    let first = value.chars().next().unwrap_or(' ');
    let last = value.chars().last().unwrap_or(' ');
    (first.is_ascii_lowercase() || first.is_ascii_digit())
        && (last.is_ascii_lowercase() || last.is_ascii_digit())
        && value
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '-' | '_'))
}

fn is_interface(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | ':' | '@' | '-'))
}

fn is_pci(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 12
        && bytes[4] == b':'
        && bytes[7] == b':'
        && bytes[10] == b'.'
        && value.chars().enumerate().all(|(index, ch)| match index {
            4 | 7 => ch == ':',
            10 => ch == '.',
            11 => ch.is_ascii_digit() && ch <= '7',
            _ => ch.is_ascii_hexdigit(),
        })
}

fn parse_cidr(value: &str) -> Option<(Ipv4Addr, u8)> {
    let (address, prefix) = value.split_once('/')?;
    let address: Ipv4Addr = address.parse().ok()?;
    let prefix: u8 = prefix.parse().ok()?;
    if !(8..=32).contains(&prefix) {
        return None;
    }
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    let number = u32::from(address);
    if number & mask != number {
        return None;
    }
    Some((address, prefix))
}

fn cidr_from_pools(value: Option<&Value>) -> Option<String> {
    let first = value?.as_array()?.first()?.as_object()?;
    let start: Ipv4Addr = first.get("start")?.as_str()?.parse().ok()?;
    let prefix = first.get("prefix")?.as_u64()? as u8;
    if !(1..=32).contains(&prefix) {
        return None;
    }
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    let base = Ipv4Addr::from(u32::from(start) & mask);
    Some(format!("{base}/{prefix}"))
}

fn ip_in_cidr(ip: Ipv4Addr, cidr: (Ipv4Addr, u8)) -> bool {
    let mask = if cidr.1 == 0 {
        0
    } else {
        u32::MAX << (32 - cidr.1)
    };
    u32::from(ip) & mask == u32::from(cidr.0)
}

fn overlaps(left: (Ipv4Addr, u8), right: (Ipv4Addr, u8)) -> bool {
    let left_end = u32::from(left.0)
        | if left.1 == 32 {
            0
        } else {
            (1u32 << (32 - left.1)) - 1
        };
    let right_end = u32::from(right.0)
        | if right.1 == 32 {
            0
        } else {
            (1u32 << (32 - right.1)) - 1
        };
    u32::from(left.0) <= right_end && u32::from(right.0) <= left_end
}

pub(crate) fn dns_name(name: &str) -> Result<String, String> {
    let mut text = String::new();
    for ch in name.trim().to_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' {
            text.push(ch);
        } else {
            text.push('-');
        }
    }
    while text.contains("--") {
        text = text.replace("--", "-");
    }
    let text = text
        .trim_matches('-')
        .chars()
        .take(63)
        .collect::<String>()
        .trim_end_matches('-')
        .to_string();
    if !is_name(&text) || text.starts_with('-') || text.ends_with('-') {
        return Err("INFRA_NETWORK_NAME_INVALID".into());
    }
    Ok(text)
}

fn default_host_roles(role: &str) -> Vec<String> {
    let all = vec!["control_plane", "worker", "storage"];
    match role {
        "control" => vec!["control_plane"],
        "data" => vec!["worker"],
        "provisioning" => vec!["control_plane", "worker"],
        "storage-internal" | "storage-external" => vec!["storage", "worker"],
        "sriov" | "roce" => vec!["worker"],
        "bmc" => Vec::new(),
        _ => all,
    }
    .into_iter()
    .map(str::to_string)
    .collect()
}

fn parse_network(value: &Value, index: i64) -> Result<Network, String> {
    let Some(object) = value.as_object() else {
        return Err("INFRA_NETWORK_INVALID".into());
    };
    let name = object.get("name").and_then(Value::as_str).unwrap_or("");
    if !is_name(name) {
        return Err("INFRA_NETWORK_NAME_INVALID".into());
    }
    let role = object
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("secondary");
    if !ROLES.contains(&role) {
        return Err("INFRA_NETWORK_ROLE_INVALID".into());
    }
    let enabled = match object.get("enabled") {
        None => true,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err("INFRA_NETWORK_ENABLED_INVALID".into()),
    };
    let vlan = match object.get("vlan") {
        None | Some(Value::Null) => None,
        Some(Value::Number(value))
            if value
                .as_i64()
                .map(|number| (1..=4094).contains(&number))
                .unwrap_or(false) =>
        {
            value.as_i64()
        }
        Some(_) => return Err("INFRA_NETWORK_VLAN_INVALID".into()),
    };
    let mtu = match object.get("mtu") {
        None => 1500,
        Some(Value::Number(value))
            if value
                .as_i64()
                .map(|number| (576..=9216).contains(&number))
                .unwrap_or(false) =>
        {
            value.as_i64().unwrap_or(1500)
        }
        Some(_) => return Err("INFRA_NETWORK_MTU_INVALID".into()),
    };
    let dhcp = match object.get("dhcp") {
        None => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err("INFRA_NETWORK_DHCP_INVALID".into()),
    };
    let default_route = match object.get("default_route") {
        None => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err("INFRA_NETWORK_DEFAULT_ROUTE_INVALID".into()),
    };
    let mut cidr_value = object
        .get("cidr")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if cidr_value.is_empty() {
        if let Some(derived) = cidr_from_pools(object.get("ip_pools")) {
            cidr_value = derived;
        }
    }
    let cidr = if cidr_value.is_empty() {
        None
    } else {
        let parsed =
            parse_cidr(&cidr_value).ok_or_else(|| "INFRA_NETWORK_CIDR_INVALID".to_string())?;
        Some((cidr_value.clone(), parsed))
    };
    let gateway = match object.get("gateway_ipv4") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) if value.is_empty() => None,
        Some(Value::String(value)) => {
            let address: Ipv4Addr = value
                .parse()
                .map_err(|_| "INFRA_NETWORK_GATEWAY_INVALID".to_string())?;
            if let Some((_, cidr)) = cidr {
                if !ip_in_cidr(address, cidr) {
                    return Err("INFRA_NETWORK_GATEWAY_OUTSIDE_CIDR".into());
                }
            }
            Some(address.to_string())
        }
        Some(_) => return Err("INFRA_NETWORK_GATEWAY_INVALID".into()),
    };
    if cidr.is_none() && !dhcp && role != "sriov" {
        return Err("INFRA_NETWORK_CIDR_REQUIRED".into());
    }
    let ip_pools = if let Some((_, network)) = cidr {
        parse_pools(object.get("ip_pools"), network)?
    } else {
        Vec::new()
    };
    if cidr.is_some() && !dhcp && ip_pools.is_empty() && role != "sriov" {
        return Err("INFRA_NETWORK_IP_POOL_REQUIRED".into());
    }
    let pci_addresses = match object.get("pci_addresses") {
        None => Vec::new(),
        Some(Value::Array(items)) if items.len() <= 16 => {
            let mut values = Vec::new();
            for item in items {
                let Some(text) = item.as_str() else {
                    return Err("INFRA_NETWORK_PCI_ADDRESS_INVALID".into());
                };
                let lower = text.to_lowercase();
                if !is_pci(&lower) {
                    return Err("INFRA_NETWORK_PCI_ADDRESS_INVALID".into());
                }
                values.push(lower);
            }
            values
        }
        Some(_) => return Err("INFRA_NETWORK_PCI_ADDRESSES_INVALID".into()),
    };
    let bond = match object.get("bond") {
        None | Some(Value::Null) => None,
        Some(Value::Object(bond)) => {
            let bond_name = bond.get("name").and_then(Value::as_str).unwrap_or("");
            if !is_interface(bond_name) {
                return Err("INFRA_NETWORK_BOND_NAME_INVALID".into());
            }
            let mut interfaces: Vec<String> = match bond.get("interfaces") {
                Some(Value::Array(items)) => items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
                None => Vec::new(),
                _ => return Err("INFRA_NETWORK_BOND_INTERFACES_INVALID".into()),
            };
            if interfaces.is_empty() && !pci_addresses.is_empty() {
                interfaces = pci_addresses
                    .iter()
                    .map(|address| format!("pci@{address}"))
                    .collect();
            }
            let unique: HashSet<&String> = interfaces.iter().collect();
            if interfaces.is_empty() || interfaces.len() > 8 || unique.len() != interfaces.len() {
                return Err("INFRA_NETWORK_BOND_INTERFACES_INVALID".into());
            }
            if interfaces.iter().any(|item| !is_interface(item)) {
                return Err("INFRA_NETWORK_BOND_INTERFACE_INVALID".into());
            }
            let mode = bond
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or("active-backup");
            if !["active-backup", "802.3ad", "balance-rr", "balance-xor"].contains(&mode) {
                return Err("INFRA_NETWORK_BOND_MODE_INVALID".into());
            }
            Some(json!({"name": bond_name, "interfaces": interfaces, "mode": mode}))
        }
        Some(_) => return Err("INFRA_NETWORK_BOND_INVALID".into()),
    };
    let mut direct_interface = None;
    if bond.is_none() {
        let mut declared = object
            .get("interface")
            .and_then(Value::as_str)
            .map(str::to_string);
        if let (Some(text), Some(vlan)) = (declared.as_mut(), vlan) {
            let suffix = format!(".{vlan}");
            if text.ends_with(&suffix) {
                let trimmed = text.trim_end_matches(&suffix).to_string();
                *text = trimmed;
            }
        }
        if declared.is_some() || vlan.is_none() {
            let value = declared.unwrap_or_default();
            if !is_interface(&value) {
                return Err("INFRA_NETWORK_INTERFACE_INVALID".into());
            }
            direct_interface = Some(value);
        }
    }
    if role == "bmc" && vlan.is_some() && bond.is_none() && direct_interface.is_none() {
        return Err("INFRA_NETWORK_BMC_INTERFACE_REQUIRED".into());
    }
    let data_plane = match object
        .get("data_plane")
        .and_then(Value::as_str)
        .unwrap_or("netdevice")
    {
        "netdevice" => "netdevice".to_string(),
        "dpdk" | "vfio-pci" if role == "sriov" => "vfio-pci".to_string(),
        _ => return Err("INFRA_NETWORK_DATA_PLANE_INVALID".into()),
    };
    if role != "sriov" && data_plane != "netdevice" {
        return Err("INFRA_NETWORK_DATA_PLANE_REQUIRES_SRIOV".into());
    }
    let num_vfs = match object.get("num_vfs") {
        None => 8,
        Some(Value::Number(value))
            if value
                .as_i64()
                .map(|number| (1..=128).contains(&number))
                .unwrap_or(false) =>
        {
            value.as_i64().unwrap_or(8)
        }
        Some(_) => return Err("INFRA_NETWORK_NUM_VFS_INVALID".into()),
    };
    let host_roles: Vec<String> = match object.get("host_roles") {
        None => default_host_roles(role),
        Some(Value::Array(items)) if !items.is_empty() || role == "bmc" => {
            let mut roles = Vec::new();
            for item in items {
                let Some(text) = item.as_str() else {
                    return Err("INFRA_NETWORK_HOST_ROLES_INVALID".into());
                };
                if !HOST_ROLES.contains(&text) || roles.iter().any(|existing| existing == text) {
                    return Err("INFRA_NETWORK_HOST_ROLES_INVALID".into());
                }
                roles.push(text.to_string());
            }
            if role == "bmc" && !roles.is_empty() {
                return Err("INFRA_NETWORK_HOST_ROLES_INVALID".into());
            }
            roles
        }
        _ => return Err("INFRA_NETWORK_HOST_ROLES_INVALID".into()),
    };
    let allocations = match object.get("allocations") {
        None => BTreeMap::new(),
        Some(Value::Object(items)) => {
            let mut map = BTreeMap::new();
            for (host, address) in items {
                let Some(text) = address.as_str() else {
                    return Err("INFRA_NETWORK_ALLOCATIONS_INVALID".into());
                };
                map.insert(host.clone(), text.to_string());
            }
            map
        }
        Some(_) => return Err("INFRA_NETWORK_ALLOCATIONS_INVALID".into()),
    };
    Ok(Network {
        index,
        name: name.into(),
        role: role.into(),
        enabled,
        vlan,
        mtu,
        dhcp,
        default_route,
        cidr: cidr.map(|(text, _)| text),
        gateway,
        ip_pools,
        bond,
        interface: direct_interface,
        pci_addresses,
        num_vfs,
        data_plane,
        host_roles,
        allocations,
    })
}

fn parse_pools(value: Option<&Value>, network: (Ipv4Addr, u8)) -> Result<Vec<Value>, String> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let Some(items) = value.as_array() else {
        return Err("INFRA_NETWORK_IP_POOL_INVALID".into());
    };
    if items.is_empty() || items.len() > 8 {
        return Err("INFRA_NETWORK_IP_POOL_INVALID".into());
    }
    let mut pools = Vec::new();
    let mut ranges: Vec<(Ipv4Addr, Ipv4Addr)> = Vec::new();
    for item in items {
        let Some(object) = item.as_object() else {
            return Err("INFRA_NETWORK_IP_POOL_INVALID".into());
        };
        let start: Ipv4Addr = object
            .get("start")
            .and_then(Value::as_str)
            .unwrap_or("")
            .parse()
            .map_err(|_| "INFRA_NETWORK_IP_POOL_INVALID".to_string())?;
        let end: Ipv4Addr = object
            .get("end")
            .and_then(Value::as_str)
            .unwrap_or("")
            .parse()
            .map_err(|_| "INFRA_NETWORK_IP_POOL_INVALID".to_string())?;
        let prefix = match object.get("prefix") {
            None => network.1,
            Some(Value::Number(value)) => value
                .as_i64()
                .filter(|number| (1..=32).contains(number))
                .ok_or_else(|| "INFRA_NETWORK_IP_POOL_INVALID".to_string())?
                as u8,
            _ => return Err("INFRA_NETWORK_IP_POOL_INVALID".into()),
        };
        if start > end || !ip_in_cidr(start, network) || !ip_in_cidr(end, network) {
            return Err("INFRA_NETWORK_IP_POOL_INVALID".into());
        }
        if !(start.is_private() && end.is_private()) {
            return Err("INFRA_NETWORK_IP_POOL_INVALID".into());
        }
        for (left, right) in &ranges {
            if start <= *right && *left <= end {
                return Err("INFRA_NETWORK_IP_POOL_INVALID_OVERLAP".into());
            }
        }
        ranges.push((start, end));
        pools.push(json!({"start": start.to_string(), "end": end.to_string(), "prefix": prefix}));
    }
    Ok(pools)
}

pub(crate) fn plan(value: &Value) -> Result<Value, String> {
    let Some(object) = value.as_object() else {
        return Err("INFRA_NETWORK_PROFILE_INVALID".into());
    };
    let networks_value = object
        .get("networks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if networks_value.is_empty() || networks_value.len() > 64 {
        return Err("INFRA_NETWORK_PROFILE_NETWORKS_REQUIRED".into());
    }
    let dns: Vec<String> = match object.get("dns_servers") {
        None => Vec::new(),
        Some(Value::Array(items)) if items.len() <= 8 => {
            let mut values = Vec::new();
            for item in items {
                let Some(text) = item.as_str() else {
                    return Err("INFRA_NETWORK_DNS_INVALID".into());
                };
                if text.is_empty() {
                    return Err("INFRA_NETWORK_DNS_INVALID".into());
                }
                values.push(text.to_string());
            }
            values
        }
        _ => return Err("INFRA_NETWORK_DNS_INVALID".into()),
    };
    let mut names = HashSet::new();
    let mut parsed = Vec::new();
    for (index, item) in networks_value.iter().enumerate() {
        let network = parse_network(item, index as i64)?;
        if !network.enabled {
            continue;
        }
        if !names.insert(network.name.clone()) {
            return Err("INFRA_NETWORK_NAME_DUPLICATE".into());
        }
        parsed.push(network);
    }
    if parsed.is_empty() {
        return Err("INFRA_NETWORK_PROFILE_EMPTY".into());
    }
    let roles: BTreeSet<String> = parsed.iter().map(|network| network.role.clone()).collect();
    if !roles.contains("control") {
        return Err("INFRA_NETWORK_CONTROL_REQUIRED".into());
    }
    if !roles.contains("data") {
        return Err("INFRA_NETWORK_DATA_REQUIRED".into());
    }
    for role in [
        "control",
        "data",
        "storage-internal",
        "storage-external",
        "sriov",
        "roce",
        "bmc",
    ] {
        if parsed.iter().filter(|network| network.role == role).count() > 1 {
            return Err("INFRA_NETWORK_ROLE_DUPLICATE".into());
        }
    }
    let mut bond_members: BTreeMap<String, String> = BTreeMap::new();
    for network in &parsed {
        let Some(bond) = network.bond.as_ref() else {
            if network.role == "roce" {
                return Err("INFRA_NETWORK_ROCE_BOND_REQUIRED".into());
            }
            if network.role == "sriov" && network.data_plane == "vfio-pci" {
                return Err("INFRA_NETWORK_DPDK_BOND_REQUIRED".into());
            }
            continue;
        };
        let bond_name = bond.get("name").and_then(Value::as_str).unwrap_or("");
        let expected_name = match network.role.as_str() {
            "control" => Some("bond-control"),
            "data" => Some("bond-data"),
            "roce" => Some("bond-roce"),
            "sriov" if network.data_plane == "vfio-pci" => Some("bond-dpdk"),
            _ => None,
        };
        if expected_name.is_some_and(|expected| expected != bond_name) {
            return Err("INFRA_NETWORK_STANDARD_BOND_NAME_MISMATCH".into());
        }
        let members = bond
            .get("interfaces")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for member in members.iter().filter_map(Value::as_str) {
            if bond_members
                .get(member)
                .is_some_and(|owner| owner.as_str() != bond_name)
            {
                return Err("INFRA_NETWORK_BOND_MEMBER_REUSED".into());
            }
            bond_members.insert(member.to_string(), bond_name.to_string());
        }
    }
    let cidrs: Vec<(Ipv4Addr, u8)> = parsed
        .iter()
        .filter_map(|network| {
            if network.role == "sriov" || network.role == "provisioning" {
                None
            } else {
                network.cidr.as_deref().and_then(parse_cidr)
            }
        })
        .collect();
    for left in 0..cidrs.len() {
        for right in left + 1..cidrs.len() {
            if overlaps(cidrs[left], cidrs[right]) {
                return Err("INFRA_NETWORK_CIDR_OVERLAP".into());
            }
        }
    }
    for host_role in ["control_plane", "worker"] {
        if !parsed
            .iter()
            .any(|network| network.host_roles.iter().any(|role| role == host_role))
        {
            return Err(format!(
                "INFRA_NETWORK_{}_ROLE_UNBOUND",
                host_role.to_uppercase()
            ));
        }
    }
    // Storage is optional: a site LLD may intentionally deploy without Ceph.
    // Bind the storage role only when the profile actually declares a storage
    // network, so a control/data-only LLD is deployable instead of failing on
    // a role that no network uses.
    let storage_declared = parsed
        .iter()
        .any(|network| network.role.starts_with("storage-"));
    if storage_declared
        && !parsed
            .iter()
            .any(|network| network.host_roles.iter().any(|role| role == "storage"))
    {
        return Err("INFRA_NETWORK_STORAGE_ROLE_UNBOUND".into());
    }
    if !parsed.iter().any(|network| {
        network.role == "control"
            && network
                .host_roles
                .iter()
                .any(|role| role == "control_plane")
    }) {
        return Err("INFRA_NETWORK_CONTROL_PLANE_BINDING_REQUIRED".into());
    }
    let defaults: Vec<&Network> = parsed
        .iter()
        .filter(|network| network.default_route)
        .collect();
    if defaults.len() > 1 {
        return Err("INFRA_NETWORK_DEFAULT_ROUTE_DUPLICATE".into());
    }
    if let Some(default) = defaults.first() {
        if default.gateway.is_none() {
            return Err("INFRA_NETWORK_DEFAULT_ROUTE_GATEWAY_REQUIRED".into());
        }
        if default.role == "sriov" {
            return Err("INFRA_NETWORK_DEFAULT_ROUTE_ROLE_INVALID".into());
        }
    }
    let mut network_values = Vec::new();
    for network in &parsed {
        network_values.push(json!({
            "index": network.index,
            "name": network.name,
            "role": network.role,
            "enabled": network.enabled,
            "vlan": network.vlan,
            "mtu": network.mtu,
            "dhcp": network.dhcp,
            "default_route": network.default_route,
            "cidr": network.cidr,
            "gateway_ipv4": network.gateway,
            "ip_pools": network.ip_pools,
            "bond": network.bond,
            "interface": network.interface,
            "pci_addresses": network.pci_addresses,
            "num_vfs": network.num_vfs,
            "data_plane": network.data_plane,
            "host_roles": network.host_roles,
            "allocations": network.allocations,
        }));
    }
    Ok(json!({"networks": network_values, "dns_servers": dns}))
}

fn by_role<'a>(plan: &'a Value, role: &str) -> Option<&'a Value> {
    plan.get("networks")?
        .as_array()?
        .iter()
        .find(|network| network.get("role").and_then(Value::as_str) == Some(role))
}

pub(crate) fn vlan_base(plan: &Value, network: &Value) -> Result<String, String> {
    let role = network.get("role").and_then(Value::as_str).unwrap_or("");
    if role == "bmc" {
        return Err("INFRA_NETWORK_BMC_INTERFACE_REQUIRED".into());
    }
    let preferred = if ["data", "storage-internal", "storage-external", "sriov"].contains(&role) {
        ["data", "control"]
    } else {
        ["control", "data"]
    };
    for candidate in preferred {
        let Some(base) = by_role(plan, candidate) else {
            continue;
        };
        if std::ptr::eq(base, network) || base.get("vlan").and_then(Value::as_i64).is_some() {
            continue;
        }
        if let Some(name) = base
            .get("bond")
            .and_then(|bond| bond.get("name"))
            .and_then(Value::as_str)
        {
            return Ok(name.into());
        }
        if let Some(name) = base.get("interface").and_then(Value::as_str) {
            return Ok(name.into());
        }
    }
    Err("INFRA_NETWORK_BASE_INTERFACE_REQUIRED".into())
}

pub(crate) fn link_id(plan: &Value, network: &Value) -> Result<String, String> {
    if let Some(vlan) = network.get("vlan").and_then(Value::as_i64) {
        let base = if let Some(name) = network
            .get("bond")
            .and_then(|bond| bond.get("name"))
            .and_then(Value::as_str)
        {
            name.to_string()
        } else if let Some(name) = network.get("interface").and_then(Value::as_str) {
            name.to_string()
        } else {
            vlan_base(plan, network)?
        };
        Ok(format!("{base}.{vlan}"))
    } else if let Some(name) = network
        .get("bond")
        .and_then(|bond| bond.get("name"))
        .and_then(Value::as_str)
    {
        Ok(name.into())
    } else {
        network
            .get("interface")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| "INFRA_NETWORK_INTERFACE_INVALID".into())
    }
}

fn base_link(plan: &Value, base: &str) -> Option<Value> {
    for network in plan.get("networks")?.as_array()? {
        if let Some(bond) = network.get("bond") {
            if bond.get("name").and_then(Value::as_str) == Some(base) {
                return Some(bond.clone());
            }
        }
        if network.get("interface").and_then(Value::as_str) == Some(base) {
            return Some(json!({"name": base, "interfaces": [base], "mode": ""}));
        }
    }
    None
}

fn role_links(plan: &Value, host_role: &str) -> Result<Value, String> {
    let mut ethernets = Vec::new();
    let mut bonds = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for network in plan
        .get("networks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        if !network
            .get("host_roles")
            .and_then(Value::as_array)
            .map(|items| items.iter().any(|item| item.as_str() == Some(host_role)))
            .unwrap_or(false)
        {
            continue;
        }
        if let Some(bond) = network.get("bond") {
            let name = bond
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if seen.contains(&name) {
                continue;
            }
            for interface in bond
                .get("interfaces")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
            {
                let text = interface.as_str().unwrap_or("").to_string();
                if seen.insert(text.clone()) {
                    ethernets.push(json!({"type": "phy", "id": text}));
                }
            }
            bonds.push(json!({"type": "bond", "id": name, "bondMode": bond.get("mode").cloned().unwrap_or(json!("active-backup")), "interfaces": bond.get("interfaces").cloned().unwrap_or(json!([]))}));
            seen.insert(name);
        } else if let Some(interface) = network.get("interface").and_then(Value::as_str) {
            if seen.insert(interface.to_string()) {
                ethernets.push(json!({"type": "phy", "id": interface}));
            }
        }
    }
    let mut vlans = Vec::new();
    for network in plan
        .get("networks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let Some(vlan) = network.get("vlan").and_then(Value::as_i64) else {
            continue;
        };
        if !network
            .get("host_roles")
            .and_then(Value::as_array)
            .map(|items| items.iter().any(|item| item.as_str() == Some(host_role)))
            .unwrap_or(false)
        {
            continue;
        }
        let base = if let Some(name) = network
            .get("bond")
            .and_then(|bond| bond.get("name"))
            .and_then(Value::as_str)
        {
            name.to_string()
        } else if let Some(name) = network.get("interface").and_then(Value::as_str) {
            name.to_string()
        } else {
            vlan_base(plan, &network)?
        };
        let link = link_id(plan, &network)?;
        if seen.contains(&link) {
            continue;
        }
        if !seen.contains(&base) {
            let Some(definition) = base_link(plan, &base) else {
                return Err("INFRA_NETWORK_BASE_INTERFACE_UNDEFINED".into());
            };
            for interface in definition
                .get("interfaces")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
            {
                let text = interface.as_str().unwrap_or("").to_string();
                if seen.insert(text.clone()) {
                    ethernets.push(json!({"type": "phy", "id": text}));
                }
            }
            if definition
                .get("mode")
                .and_then(Value::as_str)
                .map(|mode| !mode.is_empty())
                .unwrap_or(false)
            {
                bonds.push(json!({"type": "bond", "id": base, "bondMode": definition.get("mode").cloned().unwrap_or(json!("")), "interfaces": definition.get("interfaces").cloned().unwrap_or(json!([]))}));
            }
            seen.insert(base.clone());
        }
        vlans.push(json!({"type": "vlan", "id": link, "vlanId": vlan, "links": [base]}));
        seen.insert(link);
    }
    Ok(json!({"ethernets": ethernets, "bonds": bonds, "vlans": vlans}))
}

fn role_network_data(plan: &Value, host_role: &str) -> Result<Value, String> {
    if !HOST_ROLES.contains(&host_role) {
        return Err("INFRA_NETWORK_HOST_ROLE_INVALID".into());
    }
    let links = role_links(plan, host_role)?;
    let declared_default = plan
        .get("networks")
        .and_then(Value::as_array)
        .map(|networks| {
            networks.iter().any(|network| {
                network
                    .get("default_route")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false);
    let mut ipv4 = Vec::new();
    let mut ipv4_dhcp = Vec::new();
    for network in plan
        .get("networks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        if !network
            .get("host_roles")
            .and_then(Value::as_array)
            .map(|items| items.iter().any(|item| item.as_str() == Some(host_role)))
            .unwrap_or(false)
        {
            continue;
        }
        if network.get("cidr").and_then(Value::as_str).is_none() {
            continue;
        }
        let link = link_id(plan, &network)?;
        let segment = dns_name(network.get("name").and_then(Value::as_str).unwrap_or(""))?;
        if network
            .get("dhcp")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            ipv4_dhcp.push(json!({"id": segment, "link": link}));
            continue;
        }
        let mut address = json!({"id": segment, "link": link, "ipAddressFromIPPool": segment});
        if let Some(gateway) = network.get("gateway_ipv4").and_then(Value::as_str) {
            let owns_default = network
                .get("default_route")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || (!declared_default
                    && network.get("role").and_then(Value::as_str) == Some("control"));
            if owns_default {
                address["routes"] = json!([{"destination": "0.0.0.0/0", "gateway": gateway}]);
            } else if network.get("role").and_then(Value::as_str) != Some("control") {
                address["routes"] = json!([{"destination": network.get("cidr").cloned().unwrap_or(json!("")), "gateway": gateway}]);
            }
        }
        ipv4.push(address);
    }
    if ipv4.is_empty() && ipv4_dhcp.is_empty() {
        return Err("INFRA_NETWORK_NO_ADDRESSED_SEGMENT".into());
    }
    let mut networks = Map::new();
    if !ipv4.is_empty() {
        networks.insert("ipv4".into(), Value::Array(ipv4));
    }
    if !ipv4_dhcp.is_empty() {
        networks.insert("ipv4DHCP".into(), Value::Array(ipv4_dhcp));
    }
    let mut data = json!({"links": links, "networks": networks});
    if !plan
        .get("dns_servers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .is_empty()
    {
        data["services"] = json!({"dns": plan.get("dns_servers").cloned().unwrap_or(json!([]))});
    }
    Ok(data)
}

pub(crate) fn render(plan: &Value) -> Result<Value, String> {
    let mut role_data = Map::new();
    for role in HOST_ROLES {
        let bound = plan
            .get("networks")
            .and_then(Value::as_array)
            .map(|networks| {
                networks.iter().any(|network| {
                    network
                        .get("host_roles")
                        .and_then(Value::as_array)
                        .map(|items| items.iter().any(|item| item.as_str() == Some(role)))
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false);
        if !bound {
            continue;
        }
        role_data.insert(role.into(), role_network_data(plan, role)?);
    }
    let mut pools = Vec::new();
    for network in plan
        .get("networks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let entries = network
            .get("ip_pools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if entries.is_empty() {
            continue;
        }
        let name = dns_name(network.get("name").and_then(Value::as_str).unwrap_or(""))?;
        let mut spec = json!({
            "clusterName": "network-preview",
            "namePrefix": format!("{name}-"),
            "pools": entries,
        });
        if let Some(gateway) = network.get("gateway_ipv4").and_then(Value::as_str) {
            spec["gateway"] = json!(gateway);
        }
        pools.push(json!({
            "apiVersion": "ipam.metal3.io/v1alpha1",
            "kind": "IPPool",
            "metadata": {"name": name, "namespace": "metal3"},
            "spec": spec,
        }));
    }
    Ok(json!({
        "networks": plan.get("networks").cloned().unwrap_or(json!([])),
        "dns_servers": plan.get("dns_servers").cloned().unwrap_or(json!([])),
        "role_network_data": role_data,
        "ip_pools": pools,
    }))
}

fn port_findings(plan: &Value, hosts: &[Value]) -> Value {
    let mut ports: Vec<String> = Vec::new();
    for network in plan
        .get("networks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        if let Some(bond) = network.get("bond") {
            for port in bond
                .get("interfaces")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
            {
                let text = port.as_str().unwrap_or("").to_string();
                if !text.is_empty() && !ports.contains(&text) {
                    ports.push(text);
                }
            }
        } else if let Some(text) = network.get("interface").and_then(Value::as_str) {
            if !ports.contains(&text.to_string()) {
                ports.push(text.to_string());
            }
        }
    }
    if ports.is_empty() {
        return json!({"ok": true, "ports": [], "warnings": [], "hosts": 0});
    }
    let mut collected = Vec::new();
    for host in hosts {
        let Some(name) = host.get("bmh_name").and_then(Value::as_str) else {
            continue;
        };
        let mut keys = BTreeSet::new();
        for nic in host
            .get("nics")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            for field in ["name", "pci_address", "mac"] {
                if let Some(value) = nic.get(field).and_then(Value::as_str) {
                    let lower = value.to_lowercase();
                    keys.insert(lower.clone());
                    keys.insert(if let Some(stripped) = lower.strip_prefix("pci@") {
                        stripped.into()
                    } else {
                        format!("pci@{lower}")
                    });
                }
            }
        }
        if let Some(boot) = host.get("boot_mac").and_then(Value::as_str) {
            keys.insert(boot.to_lowercase());
        }
        collected.push((name.to_string(), keys));
    }
    if collected.is_empty() {
        return json!({"ok": true, "ports": [], "warnings": [], "hosts": 0});
    }
    let mut findings = Vec::new();
    let mut warnings = Vec::new();
    for port in &ports {
        let lower = port.to_lowercase();
        let keys: BTreeSet<String> = [
            lower.clone(),
            lower
                .strip_prefix("pci@")
                .map(str::to_string)
                .unwrap_or_else(|| format!("pci@{lower}")),
        ]
        .into_iter()
        .collect();
        let matched: Vec<String> = collected
            .iter()
            .filter(|(_, host)| !keys.is_disjoint(host))
            .map(|(name, _)| name.clone())
            .collect();
        let missing: Vec<String> = collected
            .iter()
            .filter(|(name, _)| !matched.contains(name))
            .map(|(name, _)| name.clone())
            .collect();
        let ok = !matched.is_empty();
        let detail = if ok {
            format!(
                "{port} is bound by the profile and reported by {} host(s)",
                matched.len()
            )
        } else {
            format!("{port} is bound by the profile but no collected host reports it")
        };
        if !ok {
            warnings.push(format!("INFRA_NETWORK_PORT_NOT_COLLECTED: {detail}"));
        }
        findings.push(json!({"port": port, "matched": ok, "hosts": matched, "missing_on": missing, "code": if ok { "" } else { "INFRA_NETWORK_PORT_NOT_COLLECTED" }, "detail": detail}));
    }
    json!({"ok": findings.iter().all(|finding| finding.get("matched").and_then(Value::as_bool).unwrap_or(false)), "ports": findings, "warnings": warnings, "hosts": collected.len()})
}

async fn collected_hosts(pool: &sqlx::AnyPool, tenant_id: &str, project_id: &str) -> Vec<Value> {
    let rows = sqlx::query(
        "SELECT bmh_name, hardware_inventory, (SELECT name FROM core_agentnode node WHERE CAST(node.id AS TEXT) = CAST(machine.agent_node_id AS TEXT)) AS node_name FROM core_agentmachine machine WHERE CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ?",
    )
    .bind(tenant_id)
    .bind(project_id)
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    let mut hosts = Vec::new();
    for row in rows {
        let bmh: String = row.try_get("bmh_name").unwrap_or_default();
        let node: String = row.try_get("node_name").unwrap_or_default();
        let name = if bmh.is_empty() { node } else { bmh };
        if name.is_empty() {
            continue;
        }
        let inventory: Value = row
            .try_get::<Option<String>, _>("hardware_inventory")
            .ok()
            .flatten()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_else(|| json!({}));
        hosts.push(json!({"bmh_name": name, "nics": inventory.get("nics").cloned().unwrap_or(json!([])), "boot_mac": inventory.get("boot_mac").cloned().unwrap_or(json!(""))}));
    }
    hosts
}

fn get_response(profile: Value, generated: Option<Value>, port_inventory: Option<Value>) -> Value {
    if port_inventory.is_some() {
        json!({"profile": profile, "generated": generated, "port_inventory": port_inventory})
    } else {
        json!({"profile": profile, "generated": generated})
    }
}

fn parse_request_profile(body: &Bytes) -> Result<Value, Response> {
    let payload: Value =
        serde_json::from_slice(body).map_err(|_| fail("profile must be a JSON object."))?;
    let profile = payload.get("profile").cloned().unwrap_or(payload);
    if !profile.is_object() {
        return Err(fail("profile must be a JSON object."));
    }
    Ok(profile)
}

async fn scope(
    state: &AppState,
    headers: &HeaderMap,
    tenant_id: &str,
    project_id: &str,
) -> Result<(i64, String), Response> {
    let user = crate::billing_api::require_user(state, headers).await?;
    let pool = state.identity_pool.as_ref().ok_or_else(unavailable)?;
    if !project_access(pool, tenant_id, project_id, user.id)
        .await
        .map_err(db_error)?
    {
        return Err(not_found());
    }
    let role = crate::tenancy::tenant_role(pool, tenant_id, user.id)
        .await
        .map_err(db_error)?
        .unwrap_or_default();
    Ok((user.id, role))
}

async fn editable(
    state: &AppState,
    headers: &HeaderMap,
    tenant_id: &str,
    project_id: &str,
) -> Result<sqlx::AnyPool, Response> {
    let (user_id, role) = scope(state, headers, tenant_id, project_id).await?;
    let pool = state.identity_pool.as_ref().ok_or_else(unavailable)?;
    if !crate::workflows::editor(&role, pool, project_id, user_id).await {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({"detail": "Project editor permission required."})),
        )
            .into_response());
    }
    Ok(pool.clone())
}

/// `GET|PUT|DELETE /api/v1/tenants/{t}/projects/{p}/infrastructure-networks/`
/// `POST /api/v1/tenants/{t}/projects/{p}/infrastructure-networks/lld/`
///
/// Parse a site LLD into the infrastructure network profile contract. The
/// endpoint is read-only: the operator reviews the normalized profile and then
/// saves it through the normal profile endpoint. `mode=default` returns the
/// built-in VLAN profile used when no LLD exists.
pub async fn lld_import(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let pool = match editable(&state, &headers, &tenant_id, &project_id).await {
        Ok(pool) => pool,
        Err(response) => return response,
    };
    let _ = pool;
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return fail("LLD_REQUEST_INVALID"),
    };
    let mode = payload
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("lld")
        .trim()
        .to_lowercase();
    let mut warnings = Vec::new();
    let source = if mode == "default" {
        warnings.push("DEFAULT_LINKS_ENO1_ENO2_ENS1F0_ENS1F1");
        default_network_profile()
    } else {
        let content = payload
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let content_base64 = payload
            .get("content_base64")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if content.is_empty() && content_base64.is_empty() {
            return fail("LLD_CONTENT_REQUIRED");
        }
        let format = payload
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("auto")
            .trim()
            .to_lowercase();
        let format = if format == "auto" && content.is_empty() && !content_base64.is_empty() {
            "xlsx".to_string()
        } else {
            format
        };
        let parsed = if format == "xlsx" {
            match parse_lld_xlsx(content_base64) {
                Ok(value) => value,
                Err(code) => return fail(&code),
            }
        } else {
            match parse_lld(content, &format) {
                Ok(value) => value,
                Err(code) => return fail(&code),
            }
        };
        match normalize_lld(&parsed) {
            Ok(value) => value,
            Err(code) => return fail(&code),
        }
    };
    let planned = match plan(&source) {
        Ok(value) => value,
        Err(code) => return fail(&code),
    };
    let generated = match render(&planned) {
        Ok(value) => value,
        Err(code) => return fail(&code),
    };
    Json(json!({
        "profile": planned,
        "generated": generated,
        "source": if mode == "default" { "default" } else { "lld" },
        "warnings": warnings,
    }))
    .into_response()
}

fn parse_lld(content: &str, format: &str) -> Result<Value, String> {
    let selected = if format == "auto" || format.is_empty() {
        let first = content
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("");
        if first.trim_start().starts_with('{') || first.trim_start().starts_with('[') {
            "json"
        } else if first.contains(',') {
            "csv"
        } else {
            "yaml"
        }
    } else {
        format
    };
    match selected {
        "json" => serde_json::from_str(content).map_err(|_| "LLD_JSON_INVALID".to_string()),
        "yaml" | "yml" => {
            serde_yaml::from_str::<Value>(content).map_err(|_| "LLD_YAML_INVALID".to_string())
        }
        "csv" => parse_lld_csv(content),
        _ => Err("LLD_FORMAT_INVALID".into()),
    }
}

fn parse_lld_xlsx(encoded: &str) -> Result<Value, String> {
    if encoded.is_empty() {
        return Err("LLD_XLSX_CONTENT_REQUIRED".into());
    }
    if encoded.len() > 6 * 1024 * 1024 {
        return Err("LLD_XLSX_TOO_LARGE".into());
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| "LLD_XLSX_BASE64_INVALID".to_string())?;
    if bytes.len() > 4 * 1024 * 1024 {
        return Err("LLD_XLSX_TOO_LARGE".into());
    }
    let mut workbook: Xlsx<_> =
        open_workbook_from_rs(Cursor::new(bytes)).map_err(|_| "LLD_XLSX_INVALID".to_string())?;
    if workbook.sheet_names().is_empty() {
        return Err("LLD_XLSX_WORKSHEET_REQUIRED".into());
    }

    // Site workbooks routinely start with a cover sheet or a title row, so
    // inspect every sheet for a recognizable network header instead of
    // assuming the first worksheet and its first row.
    let mut saw_header = false;
    for index in 0..workbook.sheet_names().len() {
        let Some(range) = workbook.worksheet_range_at(index) else {
            continue;
        };
        let range = match range {
            Ok(range) => range,
            Err(_) => return Err("LLD_XLSX_INVALID".into()),
        };
        let (header_seen, networks) = parse_lld_xlsx_sheet(&range)?;
        saw_header |= header_seen;
        if let Some(networks) = networks {
            return Ok(json!({ "networks": networks }));
        }
    }
    if saw_header {
        return Err("LLD_XLSX_ROWS_REQUIRED".into());
    }
    Err("LLD_XLSX_HEADER_REQUIRED".into())
}

fn parse_lld_xlsx_sheet(
    range: &calamine::Range<Data>,
) -> Result<(bool, Option<Vec<Value>>), String> {
    let mut header: Option<Vec<String>> = None;
    let mut rows = Vec::new();
    for row in range.rows() {
        let mut values: Vec<String> = row.iter().map(lld_xlsx_cell).collect();
        while values.last().is_some_and(|value| value.is_empty()) {
            values.pop();
        }
        if values.is_empty() {
            continue;
        }
        if header.is_none() {
            if lld_xlsx_header_score(&values) >= 2 {
                if values.len() > 128 {
                    return Err("LLD_XLSX_COLUMNS_INVALID".into());
                }
                header = Some(values);
            }
            continue;
        }
        let columns = header.as_ref().expect("header");
        if rows.len() >= 256 {
            return Err("LLD_XLSX_ROWS_INVALID".into());
        }
        let mut object = Map::new();
        for (index, column) in columns.iter().enumerate() {
            if column.is_empty() {
                continue;
            }
            if let Some(value) = values.get(index) {
                if !value.is_empty() {
                    object.insert(column.clone(), json!(value));
                }
            }
        }
        if !object.is_empty() {
            rows.push(Value::Object(object));
        }
    }
    let header_seen = header.is_some();
    if rows.is_empty() {
        return Ok((header_seen, None));
    }
    Ok((header_seen, Some(rows)))
}

fn lld_xlsx_header_score(values: &[String]) -> usize {
    const ROLE_HEADERS: &[&str] = &["role", "type", "network_role", "purpose"];
    const NAME_HEADERS: &[&str] = &["name", "network", "segment", "vlan_name", "network_name"];
    const CIDR_HEADERS: &[&str] = &["cidr", "network_cidr", "ipv4_cidr", "subnet"];
    const OTHER_HEADERS: &[&str] = &[
        "vlan",
        "vlan_id",
        "vlanid",
        "gateway",
        "gateway_ipv4",
        "gw",
        "interface",
        "nic",
        "physical_interface",
        "ifname",
        "mtu",
        "host_roles",
    ];
    let normalized: Vec<String> = values
        .iter()
        .map(|value| value.trim().to_ascii_lowercase())
        .collect();
    let mut score = 0;
    if normalized
        .iter()
        .any(|value| ROLE_HEADERS.contains(&value.as_str()))
    {
        score += 2;
    }
    if normalized
        .iter()
        .any(|value| NAME_HEADERS.contains(&value.as_str()))
    {
        score += 1;
    }
    if normalized
        .iter()
        .any(|value| CIDR_HEADERS.contains(&value.as_str()))
    {
        score += 1;
    }
    score
        + usize::from(
            normalized
                .iter()
                .any(|value| OTHER_HEADERS.contains(&value.as_str())),
        )
}

fn lld_xlsx_cell(cell: &Data) -> String {
    match cell {
        Data::Empty => String::new(),
        Data::String(value) => value.trim().to_string(),
        Data::Float(value) => {
            if value.fract() == 0.0 {
                format!("{value:.0}")
            } else {
                value.to_string()
            }
        }
        Data::Int(value) => value.to_string(),
        Data::Bool(value) => value.to_string(),
        _ => String::new(),
    }
}

fn parse_lld_csv(content: &str) -> Result<Value, String> {
    let mut lines = content.lines().filter(|line| !line.trim().is_empty());
    let header = lines
        .next()
        .ok_or_else(|| "LLD_CSV_HEADER_REQUIRED".to_string())?;
    let columns = csv_fields(header);
    if columns.is_empty() {
        return Err("LLD_CSV_HEADER_REQUIRED".into());
    }
    let mut rows = Vec::new();
    for line in lines {
        let values = csv_fields(line);
        let mut row = Map::new();
        for (index, column) in columns.iter().enumerate() {
            if let Some(value) = values.get(index) {
                if !value.trim().is_empty() {
                    row.insert(column.clone(), json!(value.trim()));
                }
            }
        }
        if !row.is_empty() {
            rows.push(Value::Object(row));
        }
    }
    if rows.is_empty() {
        return Err("LLD_CSV_ROWS_REQUIRED".into());
    }
    Ok(json!({ "networks": rows }))
}

fn csv_fields(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' if quoted && chars.peek() == Some(&'"') => {
                current.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => fields.push(current.trim().to_string()),
            _ => current.push(ch),
        }
    }
    fields.push(current.trim().to_string());
    fields
}

fn lld_key(value: &str) -> String {
    value
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn lld_lookup<'a>(map: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    map.iter()
        .find(|(key, _)| {
            keys.iter()
                .any(|candidate| lld_key(key) == lld_key(candidate))
        })
        .map(|(_, value)| value)
}

fn lld_text(map: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    lld_lookup(map, keys).and_then(|value| match value {
        Value::String(text) => Some(text.trim().to_string()).filter(|text| !text.is_empty()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    })
}

fn lld_i64(map: &Map<String, Value>, keys: &[&str]) -> Option<i64> {
    lld_lookup(map, keys).and_then(|value| match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    })
}

fn lld_bool(map: &Map<String, Value>, keys: &[&str]) -> Option<bool> {
    lld_lookup(map, keys).and_then(|value| match value {
        Value::Bool(flag) => Some(*flag),
        Value::String(text) => match text.trim().to_lowercase().as_str() {
            "true" | "yes" | "1" | "enabled" => Some(true),
            "false" | "no" | "0" | "disabled" => Some(false),
            _ => None,
        },
        _ => None,
    })
}

fn lld_role(value: Option<String>) -> String {
    let text = value.unwrap_or_default().trim().to_lowercase();
    match text.as_str() {
        "management" | "mgmt" | "admin" | "control-plane" => "control".into(),
        "tenant" | "business" | "data-plane" => "data".into(),
        "storage" | "ceph" | "storageinternal" => "storage-internal".into(),
        "storageexternal" | "storage-external" => "storage-external".into(),
        "pxe" | "provision" | "provisioning" | "boot" => "provisioning".into(),
        "sriov" | "vf" => "sriov".into(),
        "roce" | "rocev2" | "rdma" => "roce".into(),
        "bmc" | "oob" | "out-of-band" => "bmc".into(),
        _ => text,
    }
}

fn lld_host_roles(role: &str) -> Vec<&'static str> {
    match role {
        "control" => vec!["control_plane"],
        "data" => vec!["worker"],
        "provisioning" => vec!["control_plane", "worker"],
        "storage-internal" | "storage-external" => vec!["storage", "worker"],
        "sriov" | "roce" => vec!["worker"],
        "bmc" => vec![],
        _ => vec!["worker"],
    }
}

fn lld_auto_pool(cidr: &str, gateway: Option<&str>) -> Option<Value> {
    let (address, prefix) = cidr.split_once('/')?;
    let address: Ipv4Addr = address.parse().ok()?;
    let prefix: u32 = prefix.parse().ok()?;
    if prefix > 30 {
        return None;
    }
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    let base = u32::from(address);
    let broadcast = base | !mask;
    let mut start = base.saturating_add(10).max(base + 1);
    let mut end = base.saturating_add(250).min(broadcast.saturating_sub(1));
    if let Some(gateway) = gateway.and_then(|value| value.parse::<Ipv4Addr>().ok()) {
        let gateway = u32::from(gateway);
        if start == gateway {
            start += 1;
        }
        if end == gateway {
            end = end.saturating_sub(1);
        }
    }
    if start > end {
        return None;
    }
    let start = Ipv4Addr::from(start);
    let end = Ipv4Addr::from(end);
    Some(json!([{"start": start.to_string(), "end": end.to_string(), "prefix": prefix}]))
}

fn normalize_lld(value: &Value) -> Result<Value, String> {
    let object = value.as_object();
    let networks = if let Some(items) = value.as_array() {
        items.clone()
    } else {
        let map = object.ok_or_else(|| "LLD_NETWORKS_REQUIRED".to_string())?;
        lld_lookup(map, &["networks", "network_design", "segments", "vlans"])
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| "LLD_NETWORKS_REQUIRED".to_string())?
    };
    if networks.is_empty() || networks.len() > 64 {
        return Err("LLD_NETWORKS_INVALID".into());
    }
    let dns: Vec<Value> = object
        .and_then(|map| lld_lookup(map, &["dns_servers", "dns", "nameservers"]))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(|item| json!(item))
                .collect()
        })
        .unwrap_or_default();
    let mut output = Vec::new();
    for (index, item) in networks.iter().enumerate() {
        let map = item
            .as_object()
            .ok_or_else(|| "LLD_NETWORK_INVALID".to_string())?;
        let role = lld_role(lld_text(map, &["role", "type", "network_role", "purpose"]));
        if !ROLES.contains(&role.as_str()) {
            return Err("LLD_NETWORK_ROLE_INVALID".into());
        }
        let vlan = lld_i64(map, &["vlan", "vlan_id", "vlanid"]).filter(|value| *value > 0);
        let name = lld_text(
            map,
            &["name", "network", "segment", "vlan_name", "network_name"],
        )
        .unwrap_or_else(|| match (role.as_str(), vlan) {
            ("control", _) => "control".into(),
            ("data", _) => "data".into(),
            ("provisioning", Some(vlan)) => format!("provisioning-{vlan}"),
            ("provisioning", None) => "provisioning".into(),
            (other, _) => other.into(),
        });
        let cidr = lld_text(map, &["cidr", "network_cidr", "ipv4_cidr", "subnet"]);
        let gateway = lld_text(map, &["gateway", "gateway_ipv4", "gw"]);
        let enabled = lld_bool(map, &["enabled", "enable", "active"]).unwrap_or(true);
        let dhcp = lld_bool(map, &["dhcp"]).unwrap_or(false);
        let mtu = lld_i64(map, &["mtu"]).unwrap_or(1500);
        let default_route = lld_bool(map, &["default_route", "default", "default_gateway"])
            .unwrap_or(role == "control");
        let interface = lld_text(map, &["interface", "nic", "physical_interface", "ifname"]);
        let bond_name = lld_text(map, &["bond_name", "bond", "bondname"]);
        let bond_members = lld_lookup(map, &["bond_interfaces", "bond_members", "members"])
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|item| json!(item.trim()))
                    .filter(|item| item.as_str().is_some_and(|text| !text.is_empty()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let bond_mode =
            lld_text(map, &["bond_mode", "mode"]).unwrap_or_else(|| "active-backup".into());
        let pci: Vec<Value> = lld_lookup(map, &["pci_addresses", "pci", "bdf"])
            .and_then(Value::as_array)
            .cloned()
            .or_else(|| {
                lld_text(map, &["pci_addresses", "pci", "bdf"]).map(|text| {
                    text.split(',')
                        .map(str::trim)
                        .filter(|item| !item.is_empty())
                        .map(|item| json!(item))
                        .collect::<Vec<Value>>()
                })
            })
            .unwrap_or_default();
        let num_vfs = lld_i64(map, &["num_vfs", "vfs"]).unwrap_or(8);
        let host_roles: Vec<Value> =
            match lld_lookup(map, &["host_roles", "hosts", "nodes"]).and_then(Value::as_array) {
                Some(items) if !items.is_empty() => items.clone(),
                _ => lld_host_roles(&role)
                    .into_iter()
                    .map(|item| json!(item))
                    .collect(),
            };
        let explicit_pools = lld_lookup(map, &["ip_pools", "ippools"]).cloned();
        let pool_start = lld_text(
            map,
            &["ip_pool_start", "pool_start", "start_ip", "ip_start"],
        );
        let pool_end = lld_text(map, &["ip_pool_end", "pool_end", "end_ip", "ip_end"]);
        let ip_pools = if let Some(Value::Array(items)) = explicit_pools {
            json!(items)
        } else if let (Some(start), Some(end)) = (pool_start, pool_end) {
            let prefix = lld_i64(map, &["prefix", "pool_prefix"]).unwrap_or_else(|| {
                cidr.as_deref()
                    .and_then(|value| value.split_once('/'))
                    .and_then(|(_, prefix)| prefix.parse().ok())
                    .unwrap_or(24)
            });
            json!([{"start": start, "end": end, "prefix": prefix}])
        } else {
            cidr.as_deref()
                .and_then(|value| lld_auto_pool(value, gateway.as_deref()))
                .unwrap_or_else(|| json!([]))
        };
        let bond = if let Some(name) = bond_name.filter(|name| !name.is_empty()) {
            json!({"name": name, "interfaces": bond_members, "mode": bond_mode})
        } else {
            Value::Null
        };
        output.push(json!({
            "index": index,
            "name": name,
            "role": role,
            "enabled": enabled,
            "vlan": vlan,
            "mtu": mtu,
            "dhcp": dhcp,
            "default_route": default_route,
            "cidr": cidr,
            "gateway_ipv4": gateway,
            "ip_pools": ip_pools,
            "bond": bond,
            "interface": interface,
            "pci_addresses": pci,
            "num_vfs": num_vfs,
            "host_roles": host_roles,
        }));
    }
    Ok(json!({"networks": output, "dns_servers": dns}))
}

fn default_network_profile() -> Value {
    json!({
        "dns_servers": [],
        "networks": [
            {
                "index": 0, "name": "control", "role": "control", "enabled": true,
                "vlan": null, "mtu": 1500, "dhcp": false, "default_route": true,
                "cidr": "172.18.0.0/24", "gateway_ipv4": "172.18.0.1",
                "ip_pools": [{"start": "172.18.0.10", "end": "172.18.0.250", "prefix": 24}],
                "bond": {"name": "bond-control", "interfaces": ["eno1", "eno2"], "mode": "active-backup"},
                "interface": null, "pci_addresses": [], "num_vfs": 8,
                "host_roles": ["control_plane"]
            },
            {
                "index": 1, "name": "provisioning", "role": "provisioning", "enabled": true,
                "vlan": 70, "mtu": 1500, "dhcp": false, "default_route": false,
                "cidr": "172.18.37.0/24", "gateway_ipv4": "172.18.37.1",
                "ip_pools": [{"start": "172.18.37.10", "end": "172.18.37.250", "prefix": 24}],
                "bond": null, "interface": null, "pci_addresses": [], "num_vfs": 8,
                "host_roles": ["control_plane", "worker"]
            },
            {
                "index": 2, "name": "data", "role": "data", "enabled": true,
                "vlan": null, "mtu": 1500, "dhcp": false, "default_route": false,
                "cidr": "10.0.10.0/24", "gateway_ipv4": null,
                "ip_pools": [{"start": "10.0.10.10", "end": "10.0.10.250", "prefix": 24}],
                "bond": {"name": "bond-data", "interfaces": ["ens1f0", "ens1f1"], "mode": "802.3ad"},
                "interface": null, "pci_addresses": [], "num_vfs": 8,
                "host_roles": ["worker"]
            },
            {
                "index": 3, "name": "storage-internal", "role": "storage-internal", "enabled": true,
                "vlan": 3200, "mtu": 1500, "dhcp": false, "default_route": false,
                "cidr": "10.130.60.0/24", "gateway_ipv4": null,
                "ip_pools": [{"start": "10.130.60.10", "end": "10.130.60.250", "prefix": 24}],
                "bond": null, "interface": null, "pci_addresses": [], "num_vfs": 8,
                "host_roles": ["storage", "worker"]
            }
        ]
    })
}

pub async fn profile(
    State(state): State<AppState>,
    method: axum::http::Method,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    if method == axum::http::Method::GET {
        let (_, _) = match scope(&state, &headers, &tenant_id, &project_id).await {
            Ok(value) => value,
            Err(response) => return response,
        };
        let pool = match state.identity_pool.as_ref() {
            Some(pool) => pool,
            None => return unavailable(),
        };
        let stored: Option<String> = sqlx::query_scalar(
            "SELECT profile FROM core_infrastructurenetworkprofile WHERE CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ? LIMIT 1",
        ).bind(&tenant_id).bind(&project_id).fetch_optional(pool).await.unwrap_or(None);
        let profile: Value = stored
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_else(|| json!({}));
        if profile
            .get("networks")
            .and_then(Value::as_array)
            .map(Vec::is_empty)
            .unwrap_or(true)
        {
            return Json(get_response(profile, None, None)).into_response();
        }
        let planned = match plan(&profile) {
            Ok(value) => value,
            Err(code) => {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({"profile": profile, "generated": null, "detail": code})),
                )
                    .into_response()
            }
        };
        let generated = match render(&planned) {
            Ok(value) => value,
            Err(code) => {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({"profile": profile, "generated": null, "detail": code})),
                )
                    .into_response()
            }
        };
        let hosts = collected_hosts(pool, &tenant_id, &project_id).await;
        let findings = port_findings(&planned, &hosts);
        return Json(get_response(profile, Some(generated), Some(findings))).into_response();
    }
    let pool = match editable(&state, &headers, &tenant_id, &project_id).await {
        Ok(pool) => pool,
        Err(response) => return response,
    };
    if method == axum::http::Method::DELETE {
        if let Err(error) = sqlx::query("DELETE FROM core_infrastructurenetworkprofile WHERE CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ?")
            .bind(&tenant_id).bind(&project_id).execute(&pool).await
        {
            return db_error(&error);
        }
        let _ = crate::audit::record_event(
            &pool,
            state.config.database_url.as_deref().unwrap_or_default(),
            crate::audit::AuditEvent {
                tenant_id: Some(&tenant_id),
                project_id: Some(&project_id),
                event_type: "infrastructure_network_profile.deleted",
                resource_type: "infrastructure_network_profile",
                resource_id: "",
                outcome: "success",
                actor_id: None,
                request_id: "",
                remote_addr: None,
                user_agent: "",
                metadata: json!({}),
            },
        )
        .await;
        return StatusCode::NO_CONTENT.into_response();
    }
    let profile = match parse_request_profile(&body) {
        Ok(profile) => profile,
        Err(response) => return response,
    };
    let planned = match plan(&profile) {
        Ok(plan) => plan,
        Err(code) => return fail(&code),
    };
    let generated = match render(&planned) {
        Ok(value) => value,
        Err(code) => return fail(&code),
    };
    let stored = json!({"networks": planned.get("networks").cloned().unwrap_or(json!([])), "dns_servers": planned.get("dns_servers").cloned().unwrap_or(json!([]))});
    let existing: Option<String> = sqlx::query_scalar("SELECT CAST(id AS TEXT) FROM core_infrastructurenetworkprofile WHERE CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ? LIMIT 1").bind(&tenant_id).bind(&project_id).fetch_optional(&pool).await.unwrap_or(None);
    let written = if let Some(id) = existing {
        sqlx::query("UPDATE core_infrastructurenetworkprofile SET profile = ?, updated_at = CURRENT_TIMESTAMP WHERE CAST(id AS TEXT) = ?")
            .bind(stored.to_string()).bind(&id).execute(&pool).await.map(|_| ())
    } else {
        sqlx::query("INSERT INTO core_infrastructurenetworkprofile (id, tenant_id, project_id, profile, created_at, updated_at) VALUES (?, ?, ?, ?, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)")
            .bind(uuid::Uuid::new_v4().to_string()).bind(&tenant_id).bind(&project_id).bind(stored.to_string()).execute(&pool).await.map(|_| ())
    };
    if let Err(error) = written {
        return db_error(&error);
    }
    let hosts = collected_hosts(&pool, &tenant_id, &project_id).await;
    let findings = port_findings(&planned, &hosts);
    let _ = crate::audit::record_event(&pool, state.config.database_url.as_deref().unwrap_or_default(), crate::audit::AuditEvent {
        tenant_id: Some(&tenant_id), project_id: Some(&project_id), event_type: "infrastructure_network_profile.updated",
        resource_type: "infrastructure_network_profile", resource_id: "", outcome: "success", actor_id: None,
        request_id: "", remote_addr: None, user_agent: "", metadata: json!({"network_count": planned.get("networks").and_then(Value::as_array).map(Vec::len).unwrap_or(0)}),
    }).await;
    Json(json!({
        "profile": stored,
        "generated": generated,
        "port_inventory": findings,
        "warnings": findings.get("warnings").cloned().unwrap_or(json!([])),
    }))
    .into_response()
}

#[cfg(test)]
mod lld_tests {
    use base64::Engine;
    use serde_json::json;

    use super::{default_network_profile, normalize_lld, parse_lld, parse_lld_xlsx, plan, render};

    #[test]
    fn parses_yaml_lld_with_aliases_and_infers_pools() {
        let yaml = r#"
networks:
  - network: management
    type: control
    vlan: 0
    cidr: 192.168.10.0/24
    gateway: 192.168.10.1
    bond: bond0
    members: [eno1, eno2]
  - name: tenant
    role: tenant
    vlan: 3220
    cidr: 10.20.30.0/24
    bond_name: bond1
    bond_interfaces: [ens1f0, ens1f1]
    bond_mode: 802.3ad
  - name: storage-internal
    role: storage-internal
    vlan: 3200
    cidr: 10.130.60.0/24
    host_roles: [storage, worker]
"#;
        let parsed = parse_lld(yaml, "auto").expect("yaml");
        let profile = normalize_lld(&parsed).expect("normalize");
        let planned = plan(&profile).expect("plan");
        render(&planned).expect("render");
        assert_eq!(planned["networks"][0]["name"], "management");
        assert_eq!(planned["networks"][0]["host_roles"][0], "control_plane");
        assert_eq!(planned["networks"][1]["role"], "data");
        assert!(!planned["networks"][0]["ip_pools"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn bmc_oob_network_is_not_rendered_into_target_network_data() {
        let profile = json!({"networks": [
            {"name": "control", "role": "control", "cidr": "10.0.0.0/24", "interface": "eno1", "ip_pools": [{"start": "10.0.0.100", "end": "10.0.0.120"}], "host_roles": ["control_plane", "worker"]},
            {"name": "data", "role": "data", "cidr": "10.20.0.0/24", "interface": "eno2", "ip_pools": [{"start": "10.20.0.100", "end": "10.20.0.120"}], "host_roles": ["worker"]},
            {"name": "bmc-oob", "role": "bmc", "cidr": "192.168.50.0/24", "interface": "eno3", "ip_pools": [{"start": "192.168.50.100", "end": "192.168.50.120"}], "host_roles": []}
        ]});
        let planned = plan(&profile).expect("BMC OOB profile");
        let rendered = render(&planned).expect("target network data");
        let links = rendered["role_network_data"]["worker"]["links"].to_string();
        assert!(!links.contains("eno3"));
        assert_eq!(planned["networks"][2]["role"], "bmc");
    }

    #[test]
    fn control_and_data_only_lld_is_deployable_without_storage() {
        let yaml = r#"
networks:
  - name: control
    role: control
    cidr: 192.168.20.0/24
    gateway: 192.168.20.1
    bond: bond-control
    members: [eno1, eno2]
    host_roles: [control_plane]
  - name: data
    role: data
    cidr: 10.40.0.0/24
    bond: bond-data
    members: [ens1f0, ens1f1]
    host_roles: [worker]
"#;
        let parsed = parse_lld(yaml, "auto").expect("yaml");
        let profile = normalize_lld(&parsed).expect("normalize");
        let planned = plan(&profile).expect("plan without storage");
        render(&planned).expect("render without storage");
        let roles: Vec<&str> = planned["networks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["role"].as_str())
            .collect();
        assert!(roles.contains(&"control"));
        assert!(roles.contains(&"data"));
        assert!(!roles.iter().any(|role| role.starts_with("storage-")));
    }

    #[test]
    fn parses_xlsx_lld_into_the_same_network_contract() {
        let encoded = base64::engine::general_purpose::STANDARD
            .encode(include_bytes!("../tests/fixtures/lld-networks.xlsx"));
        let parsed = parse_lld_xlsx(&encoded).expect("xlsx");
        assert_eq!(parsed["networks"].as_array().unwrap().len(), 3);
        let profile = normalize_lld(&parsed).expect("normalize xlsx");
        assert_eq!(profile["networks"][0]["name"], "management");
        assert_eq!(profile["networks"][1]["role"], "data");
        assert_eq!(profile["networks"][2]["role"], "storage-internal");
        render(&plan(&profile).expect("plan xlsx")).expect("render xlsx");
    }

    #[test]
    fn parses_xlsx_lld_after_a_cover_sheet_and_a_title_row() {
        let encoded = base64::engine::general_purpose::STANDARD
            .encode(include_bytes!("../tests/fixtures/lld-networks-cover.xlsx"));
        let parsed = parse_lld_xlsx(&encoded).expect("xlsx");
        assert_eq!(parsed["networks"].as_array().unwrap().len(), 3);
        let profile = normalize_lld(&parsed).expect("normalize xlsx");
        assert_eq!(profile["networks"][0]["name"], "management");
        assert_eq!(profile["networks"][1]["role"], "data");
        assert_eq!(profile["networks"][2]["role"], "storage-internal");
    }

    #[test]
    fn rejects_corrupt_xlsx_and_missing_header() {
        assert_eq!(parse_lld_xlsx("").unwrap_err(), "LLD_XLSX_CONTENT_REQUIRED");
        assert_eq!(
            parse_lld_xlsx("not-base64").unwrap_err(),
            "LLD_XLSX_BASE64_INVALID"
        );
    }

    #[test]
    fn default_profile_is_deployable() {
        let profile = default_network_profile();
        let planned = plan(&profile).expect("default plan");
        render(&planned).expect("default render");
        let roles: Vec<&str> = planned["networks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["role"].as_str())
            .collect();
        assert!(roles.contains(&"control"));
        assert!(roles.contains(&"provisioning"));
        assert!(roles.contains(&"data"));
    }
}
