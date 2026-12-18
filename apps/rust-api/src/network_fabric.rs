//! Network Fabric addon contract: MetalLB + FRR + DC Gateway BGP peering.
//!
//! This is the Rust-side gate in front of the Python Target Agent installer.
//! It fails closed on ambiguous planes, VIP pools overlapping plane subnets,
//! DPDK service interfaces that reuse a VFIO NIC, RoCE VIP advertisement, and
//! any two-sided BGP mismatch between Kubernetes and the DC Gateway.

use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr};

#[derive(Debug, PartialEq, Eq)]
pub struct NetworkFabricError(pub String);

impl NetworkFabricError {
    fn new(code: &str) -> Self {
        Self(code.to_string())
    }
}

type Result<T> = std::result::Result<T, NetworkFabricError>;

#[derive(Clone, Copy, Debug)]
struct Cidr {
    bits: u32,
    prefix: u8,
}

fn parse_cidr(value: &Value, code: &str) -> Result<Cidr> {
    let text = value
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or_else(|| NetworkFabricError::new(code))?;
    let (address, prefix) = text
        .split_once('/')
        .ok_or_else(|| NetworkFabricError::new(code))?;
    let address: Ipv4Addr = address.parse().map_err(|_| NetworkFabricError::new(code))?;
    let prefix: u8 = prefix.parse().map_err(|_| NetworkFabricError::new(code))?;
    if !(8..=32).contains(&prefix) {
        return Err(NetworkFabricError::new(code));
    }
    let bits = u32::from(address);
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix as u32)
    };
    if bits & !mask != 0 {
        return Err(NetworkFabricError::new(code));
    }
    Ok(Cidr { bits, prefix })
}

fn contains(cidr: Cidr, ip: Ipv4Addr) -> bool {
    let bits = u32::from(ip);
    let mask = if cidr.prefix == 0 {
        0
    } else {
        u32::MAX << (32 - cidr.prefix as u32)
    };
    bits & mask == cidr.bits
}

fn overlaps(a: Cidr, b: Cidr) -> bool {
    let prefix = a.prefix.min(b.prefix);
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix as u32)
    };
    a.bits & mask == b.bits & mask
}

fn valid_interface(value: &Value, code: &str) -> Result<String> {
    let text = value
        .as_str()
        .ok_or_else(|| NetworkFabricError::new(code))?;
    if text.is_empty() || text.len() > 15 {
        return Err(NetworkFabricError::new(code));
    }
    if !text
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
    {
        return Err(NetworkFabricError::new(code));
    }
    Ok(text.to_string())
}

fn valid_vrf(value: &Value) -> Result<String> {
    let text = value
        .as_str()
        .filter(|text| !text.is_empty() && text.len() <= 15)
        .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_PLANE_VRF_INVALID"))?;
    if !text
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(NetworkFabricError::new("NETWORK_FABRIC_PLANE_VRF_INVALID"));
    }
    Ok(text.to_string())
}

fn asn(value: &Value, code: &str) -> Result<u32> {
    let number = value
        .as_u64()
        .ok_or_else(|| NetworkFabricError::new(code))?;
    if number == 0 || number > u32::MAX as u64 {
        return Err(NetworkFabricError::new(code));
    }
    Ok(number as u32)
}

fn router_id(value: &Value, code: &str) -> Result<Ipv4Addr> {
    let text = value
        .as_str()
        .ok_or_else(|| NetworkFabricError::new(code))?;
    text.parse().map_err(|_| NetworkFabricError::new(code))
}

fn bool_field(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}


fn validate_reserved_fabric_domains(spec: &Value) -> Result<()> {
    if let Some(topology) = spec.get("fabric_topology").filter(|v| !v.is_null()) {
        if !bool_field(topology, "enabled") {
            return Err(NetworkFabricError::new("NETWORK_FABRIC_TOPOLOGY_INVALID"));
        }
        if topology.get("underlay_cidr").and_then(Value::as_str) != Some("10.254.0.0/16") {
            return Err(NetworkFabricError::new("NETWORK_FABRIC_UNDERLAY_CIDR_RESERVED"));
        }
        if topology.get("loopback_cidr").and_then(Value::as_str) != Some("10.255.0.0/16") {
            return Err(NetworkFabricError::new("NETWORK_FABRIC_LOOPBACK_CIDR_RESERVED"));
        }
        if topology.get("ibgp_mode").and_then(Value::as_str).unwrap_or("spine_route_reflector") != "spine_route_reflector" {
            return Err(NetworkFabricError::new("NETWORK_FABRIC_IBGP_MODE_UNSUPPORTED"));
        }
        let devices = topology.get("devices").and_then(Value::as_array)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_TOPOLOGY_DEVICES_REQUIRED"))?;
        let links = topology.get("links").and_then(Value::as_array)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_TOPOLOGY_LINKS_REQUIRED"))?;
        let underlay = parse_cidr(&json!("10.254.0.0/16"), "NETWORK_FABRIC_UNDERLAY_CIDR_RESERVED")?;
        let loopbacks = parse_cidr(&json!("10.255.0.0/16"), "NETWORK_FABRIC_LOOPBACK_CIDR_RESERVED")?;
        let mut ids = BTreeSet::new();
        let mut device_roles = BTreeMap::new();
        let mut adjacency: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut loopback_ips = BTreeSet::new();
        let mut spine_count = 0usize;
        for device in devices {
            let id = device.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())
                .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_TOPOLOGY_DEVICE_INVALID"))?;
            let role = device.get("role").and_then(Value::as_str).unwrap_or("");
            if !matches!(role, "spine" | "leaf" | "border_leaf") {
                return Err(NetworkFabricError::new("NETWORK_FABRIC_TOPOLOGY_DEVICE_ROLE_INVALID"));
            }
            if role.as_str() == "spine" { spine_count += 1; }
            device_roles.insert(id.to_string(), role.to_string());
            adjacency.insert(id.to_string(), BTreeSet::new());
            if !ids.insert(id.to_string()) {
                return Err(NetworkFabricError::new("NETWORK_FABRIC_TOPOLOGY_DEVICE_ID_DUPLICATE"));
            }
            let raw = device.get("loopback").and_then(Value::as_str).unwrap_or("");
            let (ip_text, prefix_text) = raw.split_once('/')
                .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_LOOPBACK_INVALID"))?;
            let ip: Ipv4Addr = ip_text.parse()
                .map_err(|_| NetworkFabricError::new("NETWORK_FABRIC_LOOPBACK_INVALID"))?;
            if prefix_text != "32" || !contains(loopbacks, ip) {
                return Err(NetworkFabricError::new("NETWORK_FABRIC_LOOPBACK_OUTSIDE_RESERVED_RANGE"));
            }
            if !loopback_ips.insert(ip) {
                return Err(NetworkFabricError::new("NETWORK_FABRIC_LOOPBACK_DUPLICATE"));
            }
        }
        if spine_count == 0 {
            return Err(NetworkFabricError::new("NETWORK_FABRIC_SPINE_ROUTE_REFLECTOR_REQUIRED"));
        }
        let mut link_ids = BTreeSet::new();
        let mut networks: Vec<Cidr> = Vec::new();
        let mut endpoint_ips = BTreeSet::new();
        for link in links {
            let id = link.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())
                .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_UNDERLAY_LINK_ID_INVALID"))?;
            if !link_ids.insert(id.to_string()) {
                return Err(NetworkFabricError::new("NETWORK_FABRIC_UNDERLAY_LINK_ID_DUPLICATE"));
            }
            let network = parse_cidr(link.get("cidr").unwrap_or(&Value::Null), "NETWORK_FABRIC_UNDERLAY_LINK_CIDR_INVALID")?;
            if network.prefix != 31 || !contains(underlay, Ipv4Addr::from(network.bits)) {
                return Err(NetworkFabricError::new("NETWORK_FABRIC_UNDERLAY_LINK_OUTSIDE_RESERVED_RANGE"));
            }
            if networks.iter().any(|other| overlaps(*other, network)) {
                return Err(NetworkFabricError::new("NETWORK_FABRIC_UNDERLAY_LINK_OVERLAP"));
            }
            let endpoints = link.get("endpoints").and_then(Value::as_array)
                .filter(|v| v.len() == 2)
                .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_UNDERLAY_LINK_ENDPOINTS_INVALID"))?;
            let mut endpoint_devices = BTreeSet::new();
            for endpoint in endpoints {
                let device_id = endpoint.get("device_id").and_then(Value::as_str).unwrap_or("");
                if !ids.contains(device_id) || !endpoint_devices.insert(device_id.to_string()) {
                    return Err(NetworkFabricError::new("NETWORK_FABRIC_UNDERLAY_DEVICE_UNKNOWN"));
                }
                let ip: Ipv4Addr = endpoint.get("ip").and_then(Value::as_str).unwrap_or("")
                    .parse().map_err(|_| NetworkFabricError::new("NETWORK_FABRIC_UNDERLAY_ENDPOINT_IP_INVALID"))?;
                if !contains(network, ip) {
                    return Err(NetworkFabricError::new("NETWORK_FABRIC_UNDERLAY_ENDPOINT_OUTSIDE_LINK"));
                }
                let interface = endpoint.get("interface").and_then(Value::as_str).unwrap_or("");
                if interface.is_empty()
                    || interface.len() > 64
                    || !interface.chars().enumerate().all(|(index, ch)| {
                        if index == 0 { ch.is_ascii_alphabetic() }
                        else { ch.is_ascii_alphanumeric() || "_.:/-".contains(ch) }
                    })
                {
                    return Err(NetworkFabricError::new("NETWORK_FABRIC_UNDERLAY_INTERFACE_INVALID"));
                }
                if !endpoint_ips.insert(ip) {
                    return Err(NetworkFabricError::new("NETWORK_FABRIC_UNDERLAY_ENDPOINT_DUPLICATE"));
                }
            }
            let endpoints: Vec<String> = endpoint_devices.into_iter().collect();
            if endpoints.len() != 2 {
                return Err(NetworkFabricError::new("NETWORK_FABRIC_UNDERLAY_LINK_ENDPOINTS_INVALID"));
            }
            let left_role = device_roles.get(&endpoints[0]).map(String::as_str).unwrap_or("");
            let right_role = device_roles.get(&endpoints[1]).map(String::as_str).unwrap_or("");
            let valid_pair = (left_role == "spine" && matches!(right_role, "leaf" | "border_leaf"))
                || (right_role == "spine" && matches!(left_role, "leaf" | "border_leaf"));
            if !valid_pair {
                return Err(NetworkFabricError::new("NETWORK_FABRIC_UNDERLAY_LINK_ROLE_INVALID"));
            }
            adjacency.get_mut(&endpoints[0]).unwrap().insert(endpoints[1].clone());
            adjacency.get_mut(&endpoints[1]).unwrap().insert(endpoints[0].clone());
            networks.push(network);
        }
        for (device_id, role) in &device_roles {
            let has_required_adjacency = adjacency.get(device_id).is_some_and(|neighbors| {
                neighbors.iter().any(|neighbor| {
                    device_roles.get(neighbor).is_some_and(|peer_role| {
                        if role == "spine" {
                            matches!(peer_role.as_str(), "leaf" | "border_leaf")
                        } else {
                            peer_role.as_str() == "spine"
                        }
                    })
                })
            });
            if matches!(role.as_str(), "leaf" | "border_leaf" | "spine") && !has_required_adjacency {
                return Err(NetworkFabricError::new("NETWORK_FABRIC_SPINE_UNDERLAY_ADJACENCY_REQUIRED"));
            }
        }
    }
    if let Some(calico) = spec.get("calico_bgp").filter(|v| !v.is_null()) {
        let local_asn = asn(calico.get("local_asn").unwrap_or(&Value::Null), "NETWORK_FABRIC_CALICO_ASN_INVALID")?;
        let mode = calico.get("mode").and_then(Value::as_str).unwrap_or("");
        if !matches!(mode, "node_mesh" | "route_reflector") {
            return Err(NetworkFabricError::new("NETWORK_FABRIC_CALICO_MODE_INVALID"));
        }
        let expected = calico.get("expected_node_names").and_then(Value::as_array)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_CALICO_NODE_INVENTORY_REQUIRED"))?;
        let nodes = calico.get("nodes").and_then(Value::as_array)
            .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_CALICO_NODE_INVENTORY_REQUIRED"))?;
        let expected_names: BTreeSet<String> = expected.iter().filter_map(Value::as_str).map(str::to_string).collect();
        if expected_names.len() != expected.len() {
            return Err(NetworkFabricError::new("NETWORK_FABRIC_CALICO_NODE_INVENTORY_REQUIRED"));
        }
        let mut actual_names = BTreeSet::new();
        let mut router_ids = BTreeSet::new();
        let mut transport_ips = BTreeSet::new();
        let mut control_plane_names = BTreeSet::new();
        for node in nodes {
            let name = node.get("name").and_then(Value::as_str).unwrap_or("");
            let role = node.get("role").and_then(Value::as_str).unwrap_or("");
            if name.is_empty() || !matches!(role, "control_plane" | "worker") || !actual_names.insert(name.to_string()) {
                return Err(NetworkFabricError::new("NETWORK_FABRIC_CALICO_NODE_INVALID"));
            }
            if role == "control_plane" { control_plane_names.insert(name.to_string()); }
            let router: Ipv4Addr = node.get("router_id").and_then(Value::as_str).unwrap_or("")
                .parse().map_err(|_| NetworkFabricError::new("NETWORK_FABRIC_CALICO_NODE_ADDRESS_INVALID"))?;
            let transport: Ipv4Addr = node.get("transport_ip").and_then(Value::as_str).unwrap_or("")
                .parse().map_err(|_| NetworkFabricError::new("NETWORK_FABRIC_CALICO_NODE_ADDRESS_INVALID"))?;
            if !router_ids.insert(router) || !transport_ips.insert(transport) || router.is_unspecified() || transport.is_unspecified() {
                return Err(NetworkFabricError::new("NETWORK_FABRIC_CALICO_NODE_IDENTITY_DUPLICATE"));
            }
        }
        if actual_names != expected_names {
            return Err(NetworkFabricError::new("NETWORK_FABRIC_CALICO_NODE_COVERAGE_MISMATCH"));
        }
        let reflectors: Vec<String> = calico.get("route_reflectors").and_then(Value::as_array)
            .map(|v| v.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
        let reflector_set: BTreeSet<String> = reflectors.iter().cloned().collect();
        if reflector_set.len() != reflectors.len()
            || reflectors.iter().any(|name| !actual_names.contains(name))
        {
            return Err(NetworkFabricError::new("NETWORK_FABRIC_CALICO_ROUTE_REFLECTOR_INVALID"));
        }
        if mode == "route_reflector" && (reflectors.is_empty() || !reflectors.iter().any(|name| control_plane_names.contains(name))) {
            return Err(NetworkFabricError::new("NETWORK_FABRIC_CALICO_ROUTE_REFLECTOR_REQUIRED"));
        }
        if mode == "node_mesh" && !reflectors.is_empty() {
            return Err(NetworkFabricError::new("NETWORK_FABRIC_CALICO_ROUTE_REFLECTOR_UNEXPECTED"));
        }
        let _ = local_asn;
    }
    Ok(())
}

/// Validate a `NetworkFabric` document (`apiVersion/kind/spec` or a bare spec).
pub fn validate(value: &Value) -> Result<Value> {
    let spec = match value.get("spec") {
        Some(spec) if spec.is_object() => spec,
        _ => value,
    };
    if !spec.is_object() {
        return Err(NetworkFabricError::new("NETWORK_FABRIC_SPEC_INVALID"));
    }
    if !bool_field(spec, "enabled") {
        return Ok(json!({"enabled": false}));
    }

    let metallb = spec.get("addons").and_then(|a| a.get("metallb"));
    let metallb_mode = metallb
        .and_then(|m| m.get("mode"))
        .and_then(Value::as_str)
        .unwrap_or("bgp");
    if !matches!(metallb_mode, "bgp" | "layer2") {
        return Err(NetworkFabricError::new(
            "NETWORK_FABRIC_METALLB_MODE_INVALID",
        ));
    }
    let frr = spec.get("addons").and_then(|a| a.get("frr_k8s"));
    let frr_enabled = frr.map(|f| bool_field(f, "enabled")).unwrap_or(false);
    if metallb_mode == "bgp" && !frr_enabled {
        return Err(NetworkFabricError::new(
            "NETWORK_FABRIC_BGP_MODE_REQUIRES_FRR",
        ));
    }

    let planes_value = spec
        .get("planes")
        .and_then(Value::as_object)
        .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_PLANES_REQUIRED"))?;
    let mut enabled_planes = BTreeSet::new();
    let mut plane_cidrs: Vec<(String, Cidr)> = Vec::new();
    let mut pool_cidrs: Vec<(String, Cidr)> = Vec::new();
    let mut data_interfaces = BTreeSet::new();
    for name in ["external_data", "ovs_dpdk", "roce_v2"] {
        let Some(plane) = planes_value.get(name) else {
            continue;
        };
        if !bool_field(plane, "enabled") {
            continue;
        }
        enabled_planes.insert(name.to_string());
        let advertise = bool_field(plane, "advertise");
        let has_service_pool = plane
            .get("service_pool")
            .map(|pool| !pool.is_null())
            .unwrap_or(false);
        if plane
            .get("auto_assign")
            .is_some_and(|value| !value.is_boolean())
        {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_PLANE_AUTO_ASSIGN_INVALID",
            ));
        }
        let auto_assign = plane
            .get("auto_assign")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if name == "roce_v2" && advertise {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_ROCE_SERVICE_ADVERTISEMENT_FORBIDDEN",
            ));
        }
        if name != "external_data" && advertise {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_METALLB_ADVERTISEMENT_REQUIRES_BOND_DATA",
            ));
        }
        if name != "external_data" && has_service_pool {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_METALLB_POOL_REQUIRES_BOND_DATA",
            ));
        }
        if auto_assign && !has_service_pool {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_PLANE_AUTO_ASSIGN_REQUIRES_POOL",
            ));
        }
        let interface = valid_interface(
            plane.get("interface").unwrap_or(&Value::Null),
            "NETWORK_FABRIC_PLANE_INTERFACE_INVALID",
        )?;
        if !data_interfaces.insert(interface.clone()) {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_PLANE_INTERFACE_DUPLICATED",
            ));
        }
        if let Some(vrf) = plane.get("vrf") {
            valid_vrf(vrf)?;
        }
        let cidr = parse_cidr(
            plane.get("cidr").unwrap_or(&Value::Null),
            "NETWORK_FABRIC_PLANE_CIDR_INVALID",
        )?;
        plane_cidrs.push((name.to_string(), cidr));
        if name == "ovs_dpdk" {
            let service = plane.get("service_interface").ok_or_else(|| {
                NetworkFabricError::new("NETWORK_FABRIC_DPDK_SERVICE_INTERFACE_REQUIRED")
            })?;
            let service =
                valid_interface(service, "NETWORK_FABRIC_DPDK_SERVICE_INTERFACE_REQUIRED")?;
            let roce_interface = planes_value
                .get("roce_v2")
                .filter(|roce| bool_field(roce, "enabled"))
                .and_then(|roce| roce.get("interface"))
                .and_then(Value::as_str);
            if service == interface {
                return Err(NetworkFabricError::new(
                    "NETWORK_FABRIC_DPDK_SERVICE_INTERFACE_SHARES_VFIO_NIC",
                ));
            }
            if roce_interface == Some(service.as_str()) {
                return Err(NetworkFabricError::new(
                    "NETWORK_FABRIC_DPDK_SERVICE_INTERFACE_SHARES_DATA_NIC",
                ));
            }
        }
        let advertise = bool_field(plane, "advertise");
        if let Some(pool) = plane.get("service_pool").filter(|p| p.is_object()) {
            let pool_cidr = parse_cidr(
                pool.get("cidr").unwrap_or(&Value::Null),
                "NETWORK_FABRIC_SERVICE_POOL_CIDR_INVALID",
            )?;
            if overlaps(pool_cidr, cidr) {
                return Err(NetworkFabricError::new(
                    "NETWORK_FABRIC_SERVICE_POOL_OVERLAPS_PLANE",
                ));
            }
            for (other, existing) in &pool_cidrs {
                if overlaps(pool_cidr, *existing) {
                    return Err(NetworkFabricError::new(&format!(
                        "NETWORK_FABRIC_SERVICE_POOL_OVERLAPS_{}",
                        other.to_uppercase()
                    )));
                }
            }
            pool_cidrs.push((name.to_string(), pool_cidr));
        }
    }
    if enabled_planes.is_empty() {
        return Err(NetworkFabricError::new("NETWORK_FABRIC_NO_ENABLED_PLANE"));
    }

    let bgp = spec
        .get("routing")
        .and_then(|r| r.get("bgp"))
        .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_BGP_REQUIRED"))?;
    let local_asn = asn(
        bgp.get("local_asn").unwrap_or(&Value::Null),
        "NETWORK_FABRIC_BGP_LOCAL_ASN_INVALID",
    )?;
    let k8s_router_id = router_id(
        bgp.get("router_id").unwrap_or(&Value::Null),
        "NETWORK_FABRIC_BGP_ROUTER_ID_INVALID",
    )?;
    let peers = bgp
        .get("peers")
        .and_then(Value::as_array)
        .filter(|peers| !peers.is_empty())
        .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_BGP_PEERS_REQUIRED"))?;
    let mut peer_map: Vec<(String, Ipv4Addr, Ipv4Addr, u32, String, Ipv4Addr)> = Vec::new();
    let mut peer_names = BTreeSet::new();
    let mut peer_endpoints = BTreeSet::new();
    let mut node_router_ids = BTreeMap::new();
    let mut router_id_owners = BTreeMap::new();
    for peer in peers {
        let name = peer
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty() && name.len() <= 63)
            .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_BGP_PEER_NAME_INVALID"))?
            .to_string();
        if !peer_names.insert(name.clone()) {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_BGP_PEER_NAME_DUPLICATE",
            ));
        }
        let node_name = peer
            .get("node_name")
            .and_then(Value::as_str)
            .filter(|node| {
                let bytes = node.as_bytes();
                !bytes.is_empty()
                    && bytes.len() <= 63
                    && bytes
                        .first()
                        .is_some_and(|byte| byte.is_ascii_alphanumeric())
                    && bytes
                        .last()
                        .is_some_and(|byte| byte.is_ascii_alphanumeric())
                    && bytes.iter().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b'.')
                    })
            })
            .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_BGP_PEER_NODE_NAME_INVALID"))?
            .to_string();
        let plane = peer
            .get("plane")
            .and_then(Value::as_str)
            .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_BGP_PEER_PLANE_INVALID"))?
            .to_string();
        if plane != "external_data" {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_METALLB_BGP_REQUIRES_BOND_DATA",
            ));
        }
        if !enabled_planes.contains(&plane) {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_BGP_PEER_ON_DISABLED_PLANE",
            ));
        }
        let local_ip: Ipv4Addr = peer
            .get("local_ip")
            .and_then(Value::as_str)
            .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_BGP_PEER_LOCAL_IP_INVALID"))?
            .parse()
            .map_err(|_| NetworkFabricError::new("NETWORK_FABRIC_BGP_PEER_LOCAL_IP_INVALID"))?;
        let peer_ip: Ipv4Addr = peer
            .get("peer_ip")
            .and_then(Value::as_str)
            .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_BGP_PEER_REMOTE_IP_INVALID"))?
            .parse()
            .map_err(|_| NetworkFabricError::new("NETWORK_FABRIC_BGP_PEER_REMOTE_IP_INVALID"))?;
        let router_id: Ipv4Addr = peer
            .get("router_id")
            .and_then(Value::as_str)
            .map(|value| value.parse::<Ipv4Addr>())
            .transpose()
            .map_err(|_| NetworkFabricError::new("NETWORK_FABRIC_BGP_PEER_ROUTER_ID_INVALID"))?
            .unwrap_or(local_ip);
        if router_id.is_unspecified() || router_id.is_multicast() || router_id.is_loopback() {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_BGP_PEER_ROUTER_ID_INVALID",
            ));
        }
        if local_ip == peer_ip {
            return Err(NetworkFabricError::new("NETWORK_FABRIC_BGP_PEER_IP_SAME"));
        }
        if !peer_endpoints.insert((node_name.clone(), peer_ip)) {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_BGP_PEER_NODE_ENDPOINT_DUPLICATE",
            ));
        }
        if let Some(existing) = node_router_ids.insert(node_name.clone(), router_id) {
            if existing != router_id {
                return Err(NetworkFabricError::new(
                    "NETWORK_FABRIC_BGP_PEER_NODE_ROUTER_ID_CONFLICT",
                ));
            }
        }
        if let Some(existing_node) = router_id_owners.insert(router_id, node_name.clone()) {
            if existing_node != node_name {
                return Err(NetworkFabricError::new(
                    "NETWORK_FABRIC_BGP_PEER_ROUTER_ID_DUPLICATE",
                ));
            }
        }
        let peer_asn = asn(
            peer.get("peer_asn").unwrap_or(&Value::Null),
            "NETWORK_FABRIC_BGP_PEER_ASN_INVALID",
        )?;
        let bfd_enabled = peer
            .get("bfd")
            .and_then(|bfd| bfd.get("enabled"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if bfd_enabled && name.len() > 59 {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_BGP_PEER_BFD_NAME_TOO_LONG",
            ));
        }
        let peer_type = peer
            .get("peer_type")
            .and_then(Value::as_str)
            .unwrap_or("external");
        if peer_type == "external" && peer_asn == local_asn {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_BGP_EXTERNAL_ASN_EQUALS_LOCAL",
            ));
        }
        if peer_type == "internal" && peer_asn != local_asn {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_BGP_INTERNAL_ASN_MISMATCH",
            ));
        }
        let plane_cidr = plane_cidrs
            .iter()
            .find(|(n, _)| n == &plane)
            .map(|(_, c)| *c)
            .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_BGP_PEER_ON_DISABLED_PLANE"))?;
        if !contains(plane_cidr, local_ip) {
            return Err(NetworkFabricError::new(&format!(
                "NETWORK_FABRIC_BGP_PEER_{}_LOCAL_IP_OUTSIDE_PLANE",
                name.to_uppercase()
            )));
        }
        if !contains(plane_cidr, peer_ip) {
            return Err(NetworkFabricError::new(&format!(
                "NETWORK_FABRIC_BGP_PEER_{}_PEER_IP_OUTSIDE_PLANE",
                name.to_uppercase()
            )));
        }
        peer_map.push((name, local_ip, peer_ip, peer_asn, plane, router_id));
    }

    let switch = spec
        .get("switch_bgp")
        .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_SWITCH_BGP_REQUIRED"))?;
    let switch_asn = asn(
        switch.get("local_asn").unwrap_or(&Value::Null),
        "NETWORK_FABRIC_SWITCH_BGP_LOCAL_ASN_INVALID",
    )?;
    let switch_router_id = router_id(
        switch.get("router_id").unwrap_or(&Value::Null),
        "NETWORK_FABRIC_SWITCH_BGP_ROUTER_ID_INVALID",
    )?;
    if switch_asn == local_asn {
        return Err(NetworkFabricError::new(
            "NETWORK_FABRIC_BGP_LOCAL_ASN_CONFLICT",
        ));
    }
    if switch_router_id == k8s_router_id {
        return Err(NetworkFabricError::new("NETWORK_FABRIC_ROUTER_ID_CONFLICT"));
    }
    if peer_map
        .iter()
        .any(|(_, _, _, _, _, peer_router_id)| *peer_router_id == switch_router_id)
    {
        return Err(NetworkFabricError::new("NETWORK_FABRIC_ROUTER_ID_CONFLICT"));
    }
    let neighbors = switch
        .get("neighbors")
        .and_then(Value::as_array)
        .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_SWITCH_NEIGHBORS_REQUIRED"))?;
    if neighbors.len() != peer_map.len() {
        return Err(NetworkFabricError::new(
            "NETWORK_FABRIC_SWITCH_NEIGHBOR_SET_MISMATCH",
        ));
    }
    let vendor = switch
        .get("vendor")
        .and_then(Value::as_str)
        .unwrap_or("sonic");
    if switch
        .get("peer_groups")
        .is_some_and(|value| !value.is_array())
    {
        return Err(NetworkFabricError::new(
            "NETWORK_FABRIC_SWITCH_PEER_GROUPS_INVALID",
        ));
    }
    let groups = switch
        .get("peer_groups")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut group_names = BTreeSet::new();
    for group in &groups {
        let name = group.get("name").and_then(Value::as_str).unwrap_or("");
        if name.is_empty()
            || name.len() > 63
            || !name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            || !name.as_bytes()[0].is_ascii_alphanumeric()
            || !name.as_bytes()[name.len() - 1].is_ascii_alphanumeric()
        {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_SWITCH_PEER_GROUP_NAME_INVALID",
            ));
        }
        if !group_names.insert(name.to_string()) {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_SWITCH_PEER_GROUP_NAME_DUPLICATE",
            ));
        }
        let group_asn = asn(
            group.get("peer_asn").unwrap_or(&Value::Null),
            "NETWORK_FABRIC_SWITCH_PEER_GROUP_ASN_INVALID",
        )?;
        if group
            .get("keepalive_seconds")
            .is_some_and(|value| !value.is_u64())
            || group
                .get("hold_seconds")
                .is_some_and(|value| !value.is_u64())
        {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_SWITCH_PEER_GROUP_TIMERS_INVALID",
            ));
        }
        let keepalive = group
            .get("keepalive_seconds")
            .and_then(Value::as_u64)
            .unwrap_or(3);
        let hold = group
            .get("hold_seconds")
            .and_then(Value::as_u64)
            .unwrap_or(9);
        if keepalive == 0 || keepalive > 65535 || hold < keepalive * 3 || hold > 65535 {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_SWITCH_PEER_GROUP_TIMERS_INVALID",
            ));
        }
        if group
            .get("bfd_enabled")
            .is_some_and(|value| !value.is_boolean())
        {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_SWITCH_PEER_GROUP_BFD_INVALID",
            ));
        }
        if group
            .get("address_families")
            .is_some_and(|value| !value.is_array())
        {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_SWITCH_PEER_GROUP_ADDRESS_FAMILY_UNSUPPORTED",
            ));
        }
        let families = group.get("address_families").and_then(Value::as_array);
        if families.is_some_and(|items| items.len() != 1 || items[0].as_str() != Some("ipv4")) {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_SWITCH_PEER_GROUP_ADDRESS_FAMILY_UNSUPPORTED",
            ));
        }
        if vendor == "cisco_ios_xr" {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_SWITCH_PEER_GROUP_VENDOR_UNSUPPORTED",
            ));
        }
        let _ = group_asn;
    }
    for (name, local_ip, peer_ip, peer_asn, plane, _router_id) in &peer_map {
        let upper = name.to_uppercase();
        let Some(neighbor) = neighbors
            .iter()
            .find(|n| n.get("name").and_then(Value::as_str) == Some(name.as_str()))
        else {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_SWITCH_NEIGHBOR_SET_MISMATCH",
            ));
        };
        let neighbor_local: Ipv4Addr = neighbor
            .get("local_ip")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                NetworkFabricError::new("NETWORK_FABRIC_SWITCH_NEIGHBOR_LOCAL_IP_INVALID")
            })?
            .parse()
            .map_err(|_| {
                NetworkFabricError::new("NETWORK_FABRIC_SWITCH_NEIGHBOR_LOCAL_IP_INVALID")
            })?;
        let neighbor_peer: Ipv4Addr = neighbor
            .get("peer_ip")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                NetworkFabricError::new("NETWORK_FABRIC_SWITCH_NEIGHBOR_PEER_IP_INVALID")
            })?
            .parse()
            .map_err(|_| {
                NetworkFabricError::new("NETWORK_FABRIC_SWITCH_NEIGHBOR_PEER_IP_INVALID")
            })?;
        let neighbor_asn = asn(
            neighbor.get("peer_asn").unwrap_or(&Value::Null),
            "NETWORK_FABRIC_SWITCH_NEIGHBOR_ASN_INVALID",
        )?;
        if neighbor_local != *peer_ip {
            return Err(NetworkFabricError::new(&format!(
                "NETWORK_FABRIC_BGP_PEER_{upper}_SWITCH_LOCAL_IP_MISMATCH"
            )));
        }
        if neighbor_peer != *local_ip {
            return Err(NetworkFabricError::new(&format!(
                "NETWORK_FABRIC_BGP_PEER_{upper}_K8S_LOCAL_IP_MISMATCH"
            )));
        }
        if neighbor_asn != local_asn || switch_asn != *peer_asn {
            return Err(NetworkFabricError::new(&format!(
                "NETWORK_FABRIC_BGP_PEER_{upper}_K8S_ASN_MISMATCH"
            )));
        }
        if neighbor
            .get("peer_group")
            .is_some_and(|value| !value.is_string())
        {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_SWITCH_PEER_GROUP_REFERENCE_INVALID",
            ));
        }
        if let Some(group_name) = neighbor.get("peer_group").and_then(Value::as_str) {
            if vendor == "cisco_ios_xr" {
                return Err(NetworkFabricError::new(
                    "NETWORK_FABRIC_SWITCH_PEER_GROUP_VENDOR_UNSUPPORTED",
                ));
            }
            if group_name.is_empty()
                || group_name.len() > 63
                || !group_name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                || !group_name.as_bytes()[0].is_ascii_alphanumeric()
                || !group_name.as_bytes()[group_name.len() - 1].is_ascii_alphanumeric()
            {
                return Err(NetworkFabricError::new(
                    "NETWORK_FABRIC_SWITCH_PEER_GROUP_REFERENCE_INVALID",
                ));
            }
            let group = groups
                .iter()
                .find(|group| group.get("name").and_then(Value::as_str) == Some(group_name))
                .ok_or_else(|| {
                    NetworkFabricError::new("NETWORK_FABRIC_SWITCH_PEER_GROUP_REFERENCE_MISSING")
                })?;
            let group_asn = asn(
                group.get("peer_asn").unwrap_or(&Value::Null),
                "NETWORK_FABRIC_SWITCH_PEER_GROUP_ASN_INVALID",
            )?;
            if group_asn != neighbor_asn {
                return Err(NetworkFabricError::new(
                    "NETWORK_FABRIC_SWITCH_PEER_GROUP_ASN_MISMATCH",
                ));
            }
        }
    }

    if let Some(management) = switch.get("management") {
        let management = management
            .as_object()
            .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_SWITCH_MANAGEMENT_INVALID"))?;
        let transport = management
            .get("transport")
            .and_then(Value::as_str)
            .unwrap_or("ssh");
        if !matches!(transport, "ssh" | "netconf" | "rest") {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_SWITCH_MANAGEMENT_TRANSPORT_UNSUPPORTED",
            ));
        }
        let host = management
            .get("host")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if host.is_empty()
            || !host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_SWITCH_MANAGEMENT_HOST_INVALID",
            ));
        }
        let username = management
            .get("username")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if username.is_empty()
            || username.len() > 32
            || !username
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_SWITCH_MANAGEMENT_USERNAME_INVALID",
            ));
        }
        let reference = management
            .get("credential_ref")
            .and_then(Value::as_str)
            .unwrap_or("");
        let plugin_id = reference.strip_prefix("plugin://").unwrap_or("");
        let valid_plugin_reference = !plugin_id.is_empty()
            && plugin_id.len() <= 64
            && plugin_id
                .chars()
                .all(|c| c.is_ascii_hexdigit() || c == '-');
        let valid_reference = (reference.starts_with("env:") && reference.len() > 4)
            || (reference.starts_with("file:/") && reference.len() > 6)
            || valid_plugin_reference;
        if !valid_reference || reference.contains("..") {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_SWITCH_MANAGEMENT_CREDENTIAL_REF_INVALID",
            ));
        }
        if let Some(key_ref) = management.get("private_key_ref") {
            let key_ref = key_ref.as_str().unwrap_or("");
            if !((key_ref.starts_with("env:") && key_ref.len() > 4)
                || (key_ref.starts_with("file:/") && key_ref.len() > 6))
                || key_ref.contains("..")
            {
                return Err(NetworkFabricError::new(
                    "NETWORK_FABRIC_SWITCH_MANAGEMENT_KEY_REF_INVALID",
                ));
            }
        }
        let fingerprint = management
            .get("host_key_sha256")
            .and_then(Value::as_str)
            .unwrap_or("")
            .replace(':', "")
            .to_ascii_lowercase();
        if transport == "rest" {
            if !fingerprint.is_empty()
                && (fingerprint.len() != 64 || !fingerprint.chars().all(|c| c.is_ascii_hexdigit()))
            {
                return Err(NetworkFabricError::new(
                    "NETWORK_FABRIC_SWITCH_MANAGEMENT_HOST_KEY_INVALID",
                ));
            }
        } else if fingerprint.len() != 64 || !fingerprint.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_SWITCH_MANAGEMENT_HOST_KEY_INVALID",
            ));
        }
        let default_port = match transport {
            "netconf" => 830,
            "rest" => 443,
            _ => 22,
        };
        let port = management
            .get("port")
            .and_then(Value::as_u64)
            .unwrap_or(default_port);
        if !(1..=65535).contains(&port) {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_SWITCH_MANAGEMENT_PORT_INVALID",
            ));
        }
        let default_privilege = if transport == "ssh" { "sudo" } else { "direct" };
        let privilege = management
            .get("privilege")
            .and_then(Value::as_str)
            .unwrap_or(default_privilege);
        if !matches!(privilege, "sudo" | "direct") {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_SWITCH_MANAGEMENT_PRIVILEGE_INVALID",
            ));
        }
        if transport != "ssh" && privilege != "direct" {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_SWITCH_MANAGEMENT_PRIVILEGE_INVALID",
            ));
        }
        if let Some(ca_ref) = management.get("ca_ref") {
            let ca_ref = ca_ref.as_str().unwrap_or("");
            if !((ca_ref.starts_with("env:") && ca_ref.len() > 4)
                || (ca_ref.starts_with("file:/") && ca_ref.len() > 6))
                || ca_ref.contains("..")
            {
                return Err(NetworkFabricError::new(
                    "NETWORK_FABRIC_SWITCH_MANAGEMENT_CA_REF_INVALID",
                ));
            }
        }
        if let Some(verify_tls) = management.get("verify_tls") {
            if !verify_tls.is_boolean() {
                return Err(NetworkFabricError::new(
                    "NETWORK_FABRIC_SWITCH_MANAGEMENT_TLS_VERIFY_INVALID",
                ));
            }
        }
        let rest_path = management
            .get("rest_path")
            .and_then(Value::as_str)
            .unwrap_or("/ins");
        if !rest_path.starts_with('/')
            || rest_path.len() > 253
            || rest_path.contains("..")
            || rest_path.chars().any(char::is_whitespace)
        {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_SWITCH_MANAGEMENT_REST_PATH_INVALID",
            ));
        }
    }

    if let Some(devices_value) = switch.get("devices") {
        let devices = devices_value
            .as_array()
            .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_SWITCH_FLEET_DEVICES_INVALID"))?;
        if devices.is_empty() || devices.len() > 128 {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_SWITCH_FLEET_DEVICE_LIMIT_INVALID",
            ));
        }
        let routing_peer_names: BTreeSet<String> =
            peer_map.iter().map(|peer| peer.0.clone()).collect();
        let routing_peers = spec
            .get("routing")
            .and_then(|routing| routing.get("bgp"))
            .and_then(|bgp| bgp.get("peers"))
            .and_then(Value::as_array)
            .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_BGP_PEERS_REQUIRED"))?;
        let mut device_ids = BTreeSet::new();
        let mut covered_peer_names = BTreeSet::new();
        for device in devices {
            let device = device
                .as_object()
                .ok_or_else(|| {
                    NetworkFabricError::new("NETWORK_FABRIC_SWITCH_FLEET_DEVICE_INVALID")
                })?;
            let device_id = device
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("");
            if device_id.is_empty()
                || device_id.len() > 63
                || !device_id
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric())
                || !device_id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                || !device_ids.insert(device_id.to_string())
            {
                return Err(NetworkFabricError::new(
                    "NETWORK_FABRIC_SWITCH_FLEET_DEVICE_ID_INVALID",
                ));
            }
            let role = device.get("role").and_then(Value::as_str).unwrap_or("");
            if !matches!(role, "spine" | "border_leaf" | "leaf" | "gateway") {
                return Err(NetworkFabricError::new(
                    "NETWORK_FABRIC_SWITCH_FLEET_DEVICE_ROLE_INVALID",
                ));
            }
            let deployment_order = device.get("deployment_order");
            if deployment_order.is_some_and(|value| {
                value.as_u64().is_none_or(|order| order > 65535)
            }) {
                return Err(NetworkFabricError::new(
                    "NETWORK_FABRIC_SWITCH_FLEET_DEPLOYMENT_ORDER_INVALID",
                ));
            }
            let neighbors = device
                .get("neighbors")
                .and_then(Value::as_array)
                .filter(|neighbors| !neighbors.is_empty())
                .ok_or_else(|| {
                    NetworkFabricError::new("NETWORK_FABRIC_SWITCH_FLEET_NEIGHBORS_REQUIRED")
                })?;
            let mut selected_names = BTreeSet::new();
            for neighbor in neighbors {
                let name = neighbor
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if name.is_empty()
                    || !routing_peer_names.contains(name)
                    || !selected_names.insert(name.to_string())
                {
                    return Err(NetworkFabricError::new(
                        "NETWORK_FABRIC_SWITCH_FLEET_NEIGHBOR_REFERENCE_INVALID",
                    ));
                }
            }
            covered_peer_names.extend(selected_names.iter().cloned());
            let management = device
                .get("management")
                .filter(|management| management.is_object())
                .cloned()
                .ok_or_else(|| {
                    NetworkFabricError::new("NETWORK_FABRIC_SWITCH_MANAGEMENT_REQUIRED")
                })?;
            let device_switch = json!({
                "enabled": true,
                "vendor": device.get("vendor").cloned().unwrap_or_else(|| {
                    switch.get("vendor").cloned().unwrap_or(json!("sonic"))
                }),
                "local_asn": device.get("local_asn").cloned().unwrap_or_else(|| {
                    switch.get("local_asn").cloned().unwrap_or(Value::Null)
                }),
                "router_id": device.get("router_id").cloned().unwrap_or(Value::Null),
                "peer_groups": device.get("peer_groups").cloned().unwrap_or_else(|| {
                    switch.get("peer_groups").cloned().unwrap_or(json!([]))
                }),
                "neighbors": neighbors,
                "management": management,
            });
            let selected_peers: Vec<Value> = routing_peers
                .iter()
                .filter(|peer| {
                    peer.get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|name| selected_names.contains(name))
                })
                .cloned()
                .collect();
            let mut device_spec = spec.clone();
            device_spec["routing"]["bgp"]["peers"] = json!(selected_peers);
            device_spec["switch_bgp"] = device_switch;
            validate(&device_spec)?;
        }
        if covered_peer_names != routing_peer_names {
            return Err(NetworkFabricError::new(
                "NETWORK_FABRIC_SWITCH_FLEET_PEER_COVERAGE_INCOMPLETE",
            ));
        }
    }

    let api = spec.get("services").and_then(|s| s.get("kubernetes_api"));
    let managed_by = api
        .and_then(|a| a.get("managed_by"))
        .and_then(Value::as_str)
        .unwrap_or("external_ha");
    if matches!(managed_by, "metallb" | "bgp") {
        return Err(NetworkFabricError::new(
            "NETWORK_FABRIC_API_VIP_MUST_NOT_USE_METALLB",
        ));
    }
    if !matches!(managed_by, "external_ha" | "control_plane") {
        return Err(NetworkFabricError::new(
            "NETWORK_FABRIC_API_VIP_MANAGER_INVALID",
        ));
    }

    // Customer PE eBGP is an independent routing domain and must terminate
    // on an explicitly managed Border Leaf, never on a Spine or ordinary Leaf.
    if let Some(customer_edge) = spec.get("customer_edge").filter(|value| !value.is_null()) {
        let border_leaf_id = customer_edge
            .get("border_leaf_id")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty() && value.len() <= 63)
            .ok_or_else(|| NetworkFabricError::new("CUSTOMER_EDGE_BORDER_LEAF_ID_INVALID"))?;
        let devices = switch
            .get("devices")
            .and_then(Value::as_array)
            .ok_or_else(|| NetworkFabricError::new("NETWORK_FABRIC_SWITCH_INVENTORY_REQUIRED"))?;
        let is_border_leaf = devices.iter().any(|device| {
            device.get("id").and_then(Value::as_str) == Some(border_leaf_id)
                && device.get("role").and_then(Value::as_str) == Some("border_leaf")
        });
        if !is_border_leaf {
            return Err(NetworkFabricError::new(
                "CUSTOMER_EDGE_TARGET_MUST_BE_BORDER_LEAF",
            ));
        }
        let customer_asn = asn(
            customer_edge.get("local_asn").unwrap_or(&Value::Null),
            "CUSTOMER_EDGE_LOCAL_ASN_INVALID",
        )?;
        let customer_router_id = router_id(
            customer_edge.get("router_id").unwrap_or(&Value::Null),
            "CUSTOMER_EDGE_ROUTER_ID_INVALID",
        )?;
        let vrf = customer_edge
            .get("vrf")
            .and_then(Value::as_str)
            .filter(|value| {
                !value.is_empty()
                    && value.len() <= 15
                    && value.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
            })
            .ok_or_else(|| NetworkFabricError::new("CUSTOMER_EDGE_VRF_INVALID"))?;
        let peers = customer_edge
            .get("peers")
            .and_then(Value::as_array)
            .filter(|peers| !peers.is_empty())
            .ok_or_else(|| NetworkFabricError::new("CUSTOMER_EDGE_PEERS_REQUIRED"))?;
        let workload_peer_ips: BTreeSet<String> = peer_map
            .iter()
            .map(|(_, _, peer_ip, _, _, _)| peer_ip.to_string())
            .collect();
        let mut peer_names = BTreeSet::new();
        let mut peer_endpoints = BTreeSet::new();
        for peer in peers {
            let name = peer.get("name").and_then(Value::as_str).unwrap_or("");
            if name.is_empty()
                || name.len() > 63
                || !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                || !peer_names.insert(name.to_string())
            {
                return Err(NetworkFabricError::new("CUSTOMER_EDGE_PEER_NAME_INVALID_OR_DUPLICATE"));
            }
            let local_ip: IpAddr = peer
                .get("local_ip")
                .and_then(Value::as_str)
                .ok_or_else(|| NetworkFabricError::new("CUSTOMER_EDGE_LOCAL_IP_INVALID"))?
                .parse()
                .map_err(|_| NetworkFabricError::new("CUSTOMER_EDGE_LOCAL_IP_INVALID"))?;
            let peer_ip: IpAddr = peer
                .get("peer_ip")
                .and_then(Value::as_str)
                .ok_or_else(|| NetworkFabricError::new("CUSTOMER_EDGE_PEER_IP_INVALID"))?
                .parse()
                .map_err(|_| NetworkFabricError::new("CUSTOMER_EDGE_PEER_IP_INVALID"))?;
            if local_ip.is_unspecified()
                || local_ip.is_multicast()
                || peer_ip.is_unspecified()
                || peer_ip.is_multicast()
                || local_ip.is_loopback()
                || peer_ip.is_loopback()
                || local_ip.is_ipv4() != peer_ip.is_ipv4()
                || local_ip == peer_ip
            {
                return Err(NetworkFabricError::new("CUSTOMER_EDGE_ADDRESS_FAMILY_OR_ENDPOINT_INVALID"));
            }
            if workload_peer_ips.contains(&peer_ip.to_string()) {
                return Err(NetworkFabricError::new(
                    "NETWORK_FABRIC_CUSTOMER_EDGE_PEER_CONFLICTS_WITH_WORKLOAD_BGP",
                ));
            }
            let endpoint = format!("{vrf}:{peer_ip}");
            if !peer_endpoints.insert(endpoint) {
                return Err(NetworkFabricError::new("CUSTOMER_EDGE_PEER_ENDPOINT_DUPLICATE"));
            }
            let peer_asn = asn(
                peer.get("peer_asn").unwrap_or(&Value::Null),
                "CUSTOMER_EDGE_PEER_ASN_INVALID",
            )?;
            if peer_asn == customer_asn {
                return Err(NetworkFabricError::new("CUSTOMER_EDGE_EBGP_ASN_MUST_DIFFER"));
            }
            for policy_key in ["import_policy", "export_policy"] {
                let policy = peer.get(policy_key).and_then(Value::as_str).unwrap_or("");
                if policy.is_empty()
                    || policy.len() > 63
                    || !policy.chars().all(|c| c.is_ascii_alphanumeric() || "_.:-".contains(c))
                {
                    return Err(NetworkFabricError::new(if policy_key == "import_policy" {
                        "CUSTOMER_EDGE_IMPORT_POLICY_REQUIRED_OR_INVALID"
                    } else {
                        "CUSTOMER_EDGE_EXPORT_POLICY_REQUIRED_OR_INVALID"
                    }));
                }
            }
            let max_prefix = peer.get("max_prefix").and_then(Value::as_u64).unwrap_or(0);
            if max_prefix == 0 || max_prefix > 10_000_000 {
                return Err(NetworkFabricError::new("CUSTOMER_EDGE_MAX_PREFIX_REQUIRED"));
            }
            let families = peer.get("address_families").and_then(Value::as_array);
            if families.is_some_and(|families| {
                families.is_empty()
                    || families.iter().any(|family| {
                        !matches!(family.as_str(), Some("ipv4") | Some("ipv6"))
                    })
            }) {
                return Err(NetworkFabricError::new("CUSTOMER_EDGE_ADDRESS_FAMILIES_INVALID"));
            }
        }
        let _ = customer_router_id;
    }

    validate_reserved_fabric_domains(spec)?;
    let mut normalized = spec.clone();
    normalized["enabled"] = json!(true);
    normalized["addons"]["metallb"]["mode"] = json!(metallb_mode);
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        json!({
            "enabled": true,
            "addons": {
                "metallb": {"enabled": true, "mode": "bgp", "version": "v0.14.9"},
                "frr_k8s": {"enabled": true, "version": "v0.0.21"},
                "ingress": {"enabled": true, "controller": "ingress-nginx"}
            },
            "routing": {"bgp": {
                "local_asn": 65010,
                "router_id": "10.10.10.11",
                "peers": [{"name": "dc-gateway-external", "node_name": "worker-1", "local_ip": "10.10.10.11",
                    "peer_ip": "10.10.10.1", "peer_asn": 65000, "peer_type": "external",
                    "plane": "external_data", "vrf": "vrf-external"}]
            }},
            "planes": {
                "external_data": {"enabled": true, "interface": "bond-data",
                    "vrf": "vrf-external", "cidr": "10.10.10.0/24", "advertise": true,
                    "service_pool": {"cidr": "10.10.20.0/24"}, "auto_assign": true},
                "ovs_dpdk": {"enabled": true, "interface": "bond-dpdk",
                    "service_interface": "bond-data", "vrf": "vrf-dpdk",
                    "cidr": "10.20.10.0/24", "advertise": false},
                "roce_v2": {"enabled": true, "interface": "bond-roce",
                    "vrf": "vrf-roce", "cidr": "10.30.10.0/24", "advertise": false}
            },
            "switch_bgp": {"local_asn": 65000, "router_id": "10.10.10.1",
                "neighbors": [{"name": "dc-gateway-external", "local_ip": "10.10.10.1",
                    "peer_ip": "10.10.10.11", "peer_asn": 65010, "plane": "external_data"}]},
            "services": {"kubernetes_api": {"managed_by": "external_ha"}}
        })
    }

    #[test]
    fn customer_peering_requires_a_managed_border_leaf() {
        let mut value = sample();
        let neighbors = value["switch_bgp"]["neighbors"].clone();
        value["switch_bgp"]["devices"] = json!([{
            "id": "border-leaf-01",
            "role": "border_leaf",
            "vendor": "frr",
            "local_asn": 65100,
            "router_id": "192.0.2.10",
            "management": {
                "transport": "ssh",
                "host": "192.0.2.20",
                "username": "automation",
                "credential_ref": "env:SWITCH_PASSWORD",
                "host_key_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "port": 22
            },
            "neighbors": neighbors
        }]);
        value["customer_edge"] = json!({
            "border_leaf_id": "border-leaf-01",
            "local_asn": 65100,
            "router_id": "192.0.2.10",
            "vrf": "customer-a",
            "peers": [{
                "name": "customer-a-pe-01",
                "local_ip": "192.0.2.10",
                "peer_ip": "192.0.2.11",
                "peer_asn": 65200,
                "import_policy": "CUSTOMER_A_IN",
                "export_policy": "CUSTOMER_A_OUT",
                "max_prefix": 5000,
                "address_families": ["ipv4"],
                "bfd": true
            }]
        });
        assert!(validate(&value).is_ok());

        value["switch_bgp"]["devices"][0]["role"] = json!("spine");
        assert_eq!(
            validate(&value).unwrap_err().0,
            "CUSTOMER_EDGE_TARGET_MUST_BE_BORDER_LEAF"
        );
    }

    #[test]
    fn accepts_two_sided_bgp() {
        let normalized = validate(&sample()).expect("valid fabric");
        assert_eq!(normalized["enabled"], json!(true));
    }

    #[test]
    fn rejects_switch_peer_asn_mismatch() {
        let mut value: Value = sample();
        value["switch_bgp"]["neighbors"][0]["peer_asn"] = json!(65001);
        assert_eq!(
            validate(&value).unwrap_err(),
            NetworkFabricError(
                "NETWORK_FABRIC_BGP_PEER_DC-GATEWAY-EXTERNAL_K8S_ASN_MISMATCH".into()
            )
        );
    }

    #[test]
    fn accepts_dpdk_service_interface_shared_with_external_business_data() {
        let mut value = sample();
        value["planes"]["external_data"]["interface"] = json!("bond-data");
        value["planes"]["ovs_dpdk"]["interface"] = json!("bond-dpdk");
        value["planes"]["ovs_dpdk"]["service_interface"] = json!("bond-data");
        value["planes"]["roce_v2"]["interface"] = json!("bond-roce");
        assert!(validate(&value).is_ok());
    }

    #[test]
    fn rejects_dpdk_service_interface_reusing_vfio_nic() {
        let mut value: Value = sample();
        value["planes"]["ovs_dpdk"]["service_interface"] = json!("bond_dpdk");
        assert_eq!(
            validate(&value).unwrap_err(),
            NetworkFabricError("NETWORK_FABRIC_DPDK_SERVICE_INTERFACE_SHARES_VFIO_NIC".into())
        );
    }

    #[test]
    fn accepts_multiple_node_scoped_business_peers() {
        let mut value = sample();
        value["routing"]["bgp"]["peers"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "name": "dc-gateway-worker-2",
                "node_name": "worker-2",
                "plane": "external_data",
                "local_ip": "10.10.10.12",
                "peer_ip": "10.10.10.1",
                "peer_asn": 65000,
                "peer_type": "external"
            }));
        value["switch_bgp"]["neighbors"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "name": "dc-gateway-worker-2",
                "plane": "external_data",
                "local_ip": "10.10.10.1",
                "peer_ip": "10.10.10.12",
                "peer_asn": 65010
            }));
        assert!(validate(&value).is_ok());
    }

    #[test]
    fn accepts_redundant_gateways_for_one_node() {
        let mut value = sample();
        value["routing"]["bgp"]["peers"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "name": "dc-gateway-secondary",
                "node_name": "worker-1",
                "plane": "external_data",
                "local_ip": "10.10.10.11",
                "peer_ip": "10.10.10.2",
                "peer_asn": 65000,
                "peer_type": "external"
            }));
        value["switch_bgp"]["neighbors"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "name": "dc-gateway-secondary",
                "plane": "external_data",
                "local_ip": "10.10.10.2",
                "peer_ip": "10.10.10.11",
                "peer_asn": 65010
            }));
        assert!(validate(&value).is_ok());
    }

    #[test]
    fn rejects_duplicate_node_peer_endpoint() {
        let mut value = sample();
        value["routing"]["bgp"]["peers"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "name": "dc-gateway-worker-1-duplicate",
                "node_name": "worker-1",
                "plane": "external_data",
                "local_ip": "10.10.10.11",
                "peer_ip": "10.10.10.1",
                "peer_asn": 65000,
                "peer_type": "external"
            }));
        value["switch_bgp"]["neighbors"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "name": "dc-gateway-worker-1-duplicate",
                "plane": "external_data",
                "local_ip": "10.10.10.1",
                "peer_ip": "10.10.10.11",
                "peer_asn": 65010
            }));
        assert_eq!(
            validate(&value).unwrap_err(),
            NetworkFabricError("NETWORK_FABRIC_BGP_PEER_NODE_ENDPOINT_DUPLICATE".into())
        );
    }

    #[test]
    fn rejects_metallb_pool_on_dpdk() {
        let mut value = sample();
        value["planes"]["ovs_dpdk"]["service_pool"] = json!({"cidr": "10.20.20.0/24"});
        assert_eq!(
            validate(&value).unwrap_err(),
            NetworkFabricError("NETWORK_FABRIC_METALLB_POOL_REQUIRES_BOND_DATA".into())
        );
    }

    #[test]
    fn rejects_bgp_peer_on_dpdk() {
        let mut value = sample();
        value["routing"]["bgp"]["peers"][0]["plane"] = json!("ovs_dpdk");
        assert_eq!(
            validate(&value).unwrap_err(),
            NetworkFabricError("NETWORK_FABRIC_METALLB_BGP_REQUIRES_BOND_DATA".into())
        );
    }

    #[test]
    fn rejects_roce_vip_advertisement() {
        let mut value = sample();
        value["planes"]["roce_v2"]["advertise"] = json!(true);
        value["planes"]["roce_v2"]["service_pool"] = json!({"cidr": "10.30.20.0/24"});
        assert_eq!(
            validate(&value).unwrap_err(),
            NetworkFabricError("NETWORK_FABRIC_ROCE_SERVICE_ADVERTISEMENT_FORBIDDEN".into())
        );
    }

    #[test]
    fn rejects_api_vip_on_metallb() {
        let mut value: Value = sample();
        value["services"]["kubernetes_api"]["managed_by"] = json!("metallb");
        assert_eq!(
            validate(&value).unwrap_err(),
            NetworkFabricError("NETWORK_FABRIC_API_VIP_MUST_NOT_USE_METALLB".into())
        );
    }

    #[test]
    fn rejects_overlapping_service_pool() {
        let mut value: Value = sample();
        value["planes"]["external_data"]["service_pool"]["cidr"] = json!("10.10.10.0/25");
        assert_eq!(
            validate(&value).unwrap_err(),
            NetworkFabricError("NETWORK_FABRIC_SERVICE_POOL_OVERLAPS_PLANE".into())
        );
    }

    #[test]
    fn switch_management_requires_a_pinned_host_key() {
        let mut value = sample();
        value["switch_bgp"]["management"] = json!({
            "transport": "ssh",
            "host": "10.10.10.1",
            "username": "automation",
            "credential_ref": "env:SWITCH_PASSWORD",
            "host_key_sha256": "not-a-fingerprint"
        });
        let error = validate(&value).unwrap_err();
        assert_eq!(error.0, "NETWORK_FABRIC_SWITCH_MANAGEMENT_HOST_KEY_INVALID");
    }

    #[test]
    fn switch_management_rejects_literal_secrets() {
        let mut value = sample();
        value["switch_bgp"]["management"] = json!({
            "host": "10.10.10.1",
            "username": "automation",
            "credential_ref": "secret-in-payload",
            "host_key_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        });
        let error = validate(&value).unwrap_err();
        assert_eq!(
            error.0,
            "NETWORK_FABRIC_SWITCH_MANAGEMENT_CREDENTIAL_REF_INVALID"
        );
        value["switch_bgp"]["management"]["credential_ref"] = json!("plugin://not-a-credential-id");
        assert_eq!(
            validate(&value).unwrap_err().0,
            "NETWORK_FABRIC_SWITCH_MANAGEMENT_CREDENTIAL_REF_INVALID"
        );
    }

    #[test]
    fn switch_management_accepts_netconf_and_nxapi_rest() {
        let mut value: Value = sample();
        value["switch_bgp"]["management"] = json!({
            "transport": "netconf",
            "host": "10.10.10.1",
            "username": "automation",
            "credential_ref": "env:SWITCH_PASSWORD",
            "host_key_sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "port": 830
        });
        assert!(validate(&value).is_ok());
        value["switch_bgp"]["management"] = json!({
            "transport": "rest",
            "host": "10.10.10.1",
            "username": "automation",
            "credential_ref": "env:SWITCH_PASSWORD",
            "rest_path": "/ins",
            "verify_tls": false,
            "port": 443
        });
        assert!(validate(&value).is_ok());
        value["switch_bgp"]["management"]["privilege"] = json!("sudo");
        assert_eq!(
            validate(&value).unwrap_err().0,
            "NETWORK_FABRIC_SWITCH_MANAGEMENT_PRIVILEGE_INVALID"
        );
    }

    #[test]
    fn switch_management_accepts_a_sealed_credential_reference() {
        let mut value = sample();
        value["switch_bgp"]["management"] = json!({
            "transport": "netconf",
            "host": "10.10.10.1",
            "username": "automation",
            "credential_ref": "plugin://6f3a2b1c9d8e4f70a1b2c3d4e5f60718",
            "host_key_sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "port": 830
        });
        assert!(validate(&value).is_ok());
    }

    #[test]
    fn switch_management_accepts_an_environment_reference() {
        let mut value = sample();
        value["switch_bgp"]["management"] = json!({
            "host": "10.10.10.1",
            "username": "automation",
            "credential_ref": "env:SWITCH_PASSWORD",
            "host_key_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "privilege": "sudo",
            "port": 22
        });
        assert!(validate(&value).is_ok());
    }

    #[test]
    fn validates_switch_bgp_peer_groups_and_member_asn() {
        let mut value = sample();
        value["switch_bgp"]["peer_groups"] = json!([{
            "name": "leaf-to-spine",
            "peer_asn": 65010,
            "keepalive_seconds": 3,
            "hold_seconds": 9,
            "bfd_enabled": true,
            "address_families": ["ipv4"]
        }]);
        value["switch_bgp"]["neighbors"][0]["peer_group"] = json!("leaf-to-spine");
        assert!(validate(&value).is_ok());
        value["switch_bgp"]["peer_groups"][0]["peer_asn"] = json!(65011);
        assert_eq!(
            validate(&value).unwrap_err().0,
            "NETWORK_FABRIC_SWITCH_PEER_GROUP_ASN_MISMATCH"
        );
    }

    #[test]
    fn validates_each_fabric_switch_against_its_assigned_bgp_peers() {
        let mut value = sample();
        let neighbors = value["switch_bgp"]["neighbors"].clone();
        let device = json!({
            "id": "spine-01",
            "role": "spine",
            "vendor": "frr",
            "local_asn": 65000,
            "router_id": "10.10.10.2",
            "management": {
                "transport": "ssh",
                "host": "192.0.2.1",
                "username": "automation",
                "credential_ref": "plugin://6f3a2b1c9d8e4f70a1b2c3d4e5f60718",
                "host_key_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "port": 22
            },
            "neighbors": neighbors
        });
        value["switch_bgp"]["devices"] = json!([device]);
        assert!(validate(&value).is_ok());

        value["switch_bgp"]["devices"][0]["local_asn"] = json!(65001);
        assert!(validate(&value).is_err());
    }

    #[test]
    fn rejects_duplicate_fabric_switch_ids_before_deployment() {
        let mut value = sample();
        let neighbors = value["switch_bgp"]["neighbors"].clone();
        let device = json!({
            "id": "spine-01",
            "role": "spine",
            "vendor": "frr",
            "local_asn": 65000,
            "router_id": "10.10.10.2",
            "management": {
                "transport": "ssh",
                "host": "192.0.2.1",
                "username": "automation",
                "credential_ref": "env:SWITCH_PASSWORD",
                "host_key_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "port": 22
            },
            "neighbors": neighbors
        });
        value["switch_bgp"]["devices"] = json!([device.clone(), device]);
        assert_eq!(
            validate(&value).unwrap_err().0,
            "NETWORK_FABRIC_SWITCH_FLEET_DEVICE_ID_INVALID"
        );
    }

    #[test]
    fn rejects_invalid_switch_bgp_peer_group_timers() {
        let mut value = sample();
        value["switch_bgp"]["peer_groups"] = json!([{
            "name": "leaf-to-spine",
            "peer_asn": 65010,
            "keepalive_seconds": 3,
            "hold_seconds": 8
        }]);
        assert_eq!(
            validate(&value).unwrap_err().0,
            "NETWORK_FABRIC_SWITCH_PEER_GROUP_TIMERS_INVALID"
        );
    }

    #[test]
    fn enforces_reserved_switch_fabric_subnets_and_point_to_point_links() {
        let mut value = sample();
        value["fabric_topology"] = json!({
            "enabled": true,
            "underlay_cidr": "10.254.0.0/16",
            "loopback_cidr": "10.255.0.0/16",
            "ibgp_mode": "spine_route_reflector",
            "devices": [
                {"id": "spine-01", "role": "spine", "loopback": "10.255.0.1/32"},
                {"id": "leaf-01", "role": "leaf", "loopback": "10.255.0.11/32"}
            ],
            "links": [{
                "id": "spine-leaf-01",
                "cidr": "10.254.0.0/31",
                "endpoints": [
                    {"device_id": "spine-01", "ip": "10.254.0.0", "interface": "Ethernet1/1"},
                    {"device_id": "leaf-01", "ip": "10.254.0.1", "interface": "Ethernet1/1"}
                ]
            }]
        });
        assert!(validate(&value).is_ok());
        value["fabric_topology"]["links"][0]["endpoints"][1]["device_id"] = json!("spine-01");
        assert_eq!(
            validate(&value).unwrap_err().0,
            "NETWORK_FABRIC_UNDERLAY_LINK_DEVICE_DUPLICATE"
        );
        value["fabric_topology"]["links"][0]["endpoints"][1]["device_id"] = json!("leaf-01");
        value["fabric_topology"]["links"][0]["endpoints"][0].as_object_mut().unwrap().remove("interface");
        assert_eq!(
            validate(&value).unwrap_err().0,
            "NETWORK_FABRIC_UNDERLAY_INTERFACE_INVALID"
        );
        value["fabric_topology"]["links"][0]["endpoints"][0]["interface"] = json!("Ethernet1/1");
        value["fabric_topology"]["underlay_cidr"] = json!("10.20.0.0/16");
        assert_eq!(
            validate(&value).unwrap_err().0,
            "NETWORK_FABRIC_UNDERLAY_CIDR_RESERVED"
        );
    }

    #[test]
    fn requires_calico_bgp_to_cover_every_control_plane_and_worker() {
        let mut value = sample();
        value["calico_bgp"] = json!({
            "local_asn": 64512,
            "mode": "node_mesh",
            "expected_node_names": ["control-1", "worker-1"],
            "nodes": [
                {"name": "control-1", "role": "control_plane", "router_id": "192.0.2.101", "transport_ip": "172.20.0.1"},
                {"name": "worker-1", "role": "worker", "router_id": "192.0.2.102", "transport_ip": "172.20.0.2"}
            ]
        });
        assert!(validate(&value).is_ok());
        value["calico_bgp"]["nodes"].as_array_mut().unwrap().pop();
        assert_eq!(
            validate(&value).unwrap_err().0,
            "NETWORK_FABRIC_CALICO_NODE_COVERAGE_MISMATCH"
        );
    }
}
