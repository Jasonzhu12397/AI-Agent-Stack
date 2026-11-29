//! Render the EPH host's own network configuration (nmstate document).
//!
//! The EPH runs Ironic, so its OS networking has to exist before any control
//! stack work starts. Host addresses come from the request, never from guesses;
//! a missing primary address fails closed.

use serde_json::{json, Value};

const BOND_OPTIONS: [(&str, &str); 3] = [
    ("miimon", "100"),
    ("lacp_rate", "1"),
    ("xmit_hash_policy", "layer3+4"),
];

fn by_role<'a>(plan: &'a Value, role: &str) -> Option<&'a Value> {
    plan.get("networks")?.as_array()?.iter().find(|network| {
        network.get("role").and_then(Value::as_str) == Some(role)
            && network
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true)
    })
}

fn parse_address(value: &str) -> Result<(String, i64), String> {
    let (address, prefix) = value
        .split_once('/')
        .ok_or_else(|| "EPH_NETWORK_ADDRESS_INVALID".to_string())?;
    let ip: std::net::Ipv4Addr = address
        .trim()
        .parse()
        .map_err(|_| "EPH_NETWORK_ADDRESS_INVALID".to_string())?;
    let prefix: i64 = prefix
        .trim()
        .parse()
        .map_err(|_| "EPH_NETWORK_ADDRESS_INVALID".to_string())?;
    if !(1..=32).contains(&prefix) {
        return Err("EPH_NETWORK_ADDRESS_INVALID".into());
    }
    Ok((ip.to_string(), prefix))
}

fn link_documents(network: &Value) -> Result<(Value, Vec<Value>), String> {
    let mtu = network.get("mtu").cloned().unwrap_or(json!(1500));
    if let Some(bond) = network.get("bond").filter(|bond| bond.is_object()) {
        let name = bond
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let ports: Vec<String> = bond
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
        let mut options = serde_json::Map::new();
        for (key, value) in BOND_OPTIONS {
            options.insert(key.into(), json!(value));
        }
        let port_documents: Vec<Value> = ports
            .iter()
            .map(|port| json!({"name": port, "type": "ethernet", "state": "up", "mtu": mtu}))
            .collect();
        let document = json!({
            "name": name,
            "type": "bond",
            "state": "up",
            "mtu": mtu,
            "link-aggregation": {
                "mode": bond.get("mode").and_then(Value::as_str).unwrap_or("802.3ad"),
                "options": Value::Object(options),
                "port": ports.iter().map(|port| json!({"interface-name": port})).collect::<Vec<Value>>(),
            },
        });
        return Ok((document, port_documents));
    }
    let Some(name) = network.get("interface").and_then(Value::as_str) else {
        return Err("EPH_NETWORK_INTERFACE_REQUIRED".into());
    };
    Ok((
        json!({"name": name, "type": "ethernet", "state": "up", "mtu": mtu}),
        Vec::new(),
    ))
}

struct Builder {
    interfaces: Vec<Value>,
    seen: std::collections::HashSet<String>,
}

impl Builder {
    fn add(&mut self, document: Value) -> bool {
        let name = document
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if !self.seen.insert(name) {
            return false;
        }
        self.interfaces.push(document);
        true
    }

    fn bind_link(
        &mut self,
        plan: &Value,
        network: &Value,
    ) -> Result<(String, Value, bool), String> {
        if network.get("vlan").and_then(Value::as_i64).is_none() {
            let (document, ports) = link_documents(network)?;
            for port in ports {
                self.add(port);
            }
            let name = document
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let created = self.add(document);
            return Ok((name, json!({}), created));
        }
        let base_name = if network
            .get("bond")
            .or_else(|| network.get("interface"))
            .is_some()
        {
            let (document, ports) = link_documents(network)?;
            for port in ports {
                self.add(port);
            }
            let name = document
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            self.add(document);
            name
        } else {
            crate::infra_api::vlan_base(plan, network)?
        };
        if !self.seen.contains(&base_name) {
            return Err("EPH_NETWORK_BASE_INTERFACE_REQUIRED".into());
        }
        let link = crate::infra_api::link_id(plan, network)?;
        let document = json!({
            "name": link,
            "type": "vlan",
            "state": "up",
            "mtu": network.get("mtu").cloned().unwrap_or(json!(1500)),
            "vlan": {"base-iface": base_name, "id": network.get("vlan").cloned().unwrap_or(json!(0))},
        });
        let created = self.add(document);
        Ok((link, json!({}), created))
    }
}

fn find_interface<'a>(interfaces: &'a mut [Value], name: &str) -> Option<&'a mut Value> {
    interfaces
        .iter_mut()
        .find(|document| document.get("name").and_then(Value::as_str) == Some(name))
}

/// Build the nmstate document for the EPH host from the network plan and the
/// addresses the request owns.
pub fn render(plan: &Value, addresses: &serde_json::Map<String, Value>) -> Result<Value, String> {
    let networks = plan
        .get("networks")
        .and_then(Value::as_array)
        .ok_or_else(|| "EPH_NETWORK_PROFILE_INVALID".to_string())?;
    for key in addresses.keys() {
        if !networks
            .iter()
            .any(|network| network.get("role").and_then(Value::as_str) == Some(key.as_str()))
        {
            return Err("EPH_NETWORK_ADDRESS_ROLE_INVALID".into());
        }
    }
    let control = by_role(plan, "control");
    let provisioning = by_role(plan, "provisioning");
    let primary = control
        .or(provisioning)
        .cloned()
        .ok_or_else(|| "EPH_NETWORK_PRIMARY_ROLE_REQUIRED".to_string())?;
    let primary_role = primary
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let declared_default = networks.iter().find(|network| {
        network
            .get("default_route")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            && network
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true)
    });
    let default_role = declared_default
        .and_then(|network| network.get("role").and_then(Value::as_str))
        .unwrap_or(&primary_role)
        .to_string();
    let mut builder = Builder {
        interfaces: Vec::new(),
        seen: std::collections::HashSet::new(),
    };
    let mut routes: Vec<Value> = Vec::new();
    let (primary_link, _, _) = builder.bind_link(plan, &primary)?;
    let primary_address = addresses
        .get(&primary_role)
        .and_then(Value::as_str)
        .map(str::to_string);
    {
        let document = find_interface(&mut builder.interfaces, &primary_link)
            .ok_or_else(|| "EPH_NETWORK_INTERFACE_REQUIRED".to_string())?;
        if primary
            .get("dhcp")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            document["ipv4"] = json!({"enabled": true, "dhcp": true});
        } else if let Some(address) = primary_address {
            let (ip, prefix) = parse_address(&address)?;
            document["ipv4"] = json!({
                "enabled": true,
                "dhcp": false,
                "address": [{"ip": ip, "prefix-length": prefix}],
            });
        } else {
            return Err(format!("EPH_NETWORK_ADDRESS_REQUIRED:{primary_role}"));
        }
        document["ipv6"] = json!({"enabled": false, "dhcp": false});
    }
    if primary.get("role").and_then(Value::as_str) == Some(&default_role) {
        if let Some(gateway) = primary.get("gateway_ipv4").and_then(Value::as_str) {
            routes.push(json!({
                "destination": "0.0.0.0/0",
                "next-hop-address": gateway,
                "next-hop-interface": primary_link,
                "table-id": 254,
            }));
        }
    }
    if let Some(data) = by_role(plan, "data").cloned() {
        builder.bind_link(plan, &data)?;
    }
    for network in networks {
        let role = network.get("role").and_then(Value::as_str).unwrap_or("");
        if ["control", "data", "sriov"].contains(&role) || role == primary_role {
            continue;
        }
        if !network
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true)
        {
            continue;
        }
        let (link, _, created) = builder.bind_link(plan, network)?;
        if !created {
            if network.get("vlan").and_then(Value::as_i64).is_none() && link == primary_link {
                return Err("EPH_NETWORK_PRIMARY_SEGMENT_CONFLICT".into());
            }
            return Err("EPH_NETWORK_SEGMENT_NAME_DUPLICATE".into());
        }
        let segment_address = addresses
            .get(role)
            .and_then(Value::as_str)
            .map(str::to_string);
        if role == default_role && segment_address.is_none() {
            return Err("EPH_NETWORK_DEFAULT_ROUTE_ADDRESS_REQUIRED".into());
        }
        let document = find_interface(&mut builder.interfaces, &link)
            .ok_or_else(|| "EPH_NETWORK_INTERFACE_REQUIRED".to_string())?;
        if let Some(address) = segment_address {
            let (ip, prefix) = parse_address(&address)?;
            document["ipv4"] = json!({
                "enabled": true,
                "dhcp": false,
                "address": [{"ip": ip, "prefix-length": prefix}],
            });
            if let (Some(gateway), Some(cidr)) = (
                network.get("gateway_ipv4").and_then(Value::as_str),
                network.get("cidr").and_then(Value::as_str),
            ) {
                routes.push(json!({
                    "destination": cidr,
                    "next-hop-address": gateway,
                    "next-hop-interface": link,
                    "table-id": 254,
                }));
            }
            if role == default_role {
                if let Some(gateway) = network.get("gateway_ipv4").and_then(Value::as_str) {
                    routes.push(json!({
                        "destination": "0.0.0.0/0",
                        "next-hop-address": gateway,
                        "next-hop-interface": link,
                        "table-id": 254,
                    }));
                }
            }
        } else if network
            .get("dhcp")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            document["ipv4"] = json!({"enabled": true, "dhcp": true});
        } else {
            document["ipv4"] = json!({"enabled": false});
        }
        document["ipv6"] = json!({"enabled": false, "dhcp": false});
    }
    for document in &mut builder.interfaces {
        if ["bond", "ethernet"]
            .contains(&document.get("type").and_then(Value::as_str).unwrap_or(""))
        {
            if document.get("ipv4").is_none() {
                document["ipv4"] = json!({"enabled": false});
            }
            if document.get("ipv6").is_none() {
                document["ipv6"] = json!({"enabled": false, "dhcp": false});
            }
        }
    }
    routes.sort_by_key(|route| {
        (
            route.get("destination").and_then(Value::as_str) != Some("0.0.0.0/0"),
            route
                .get("destination")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            route
                .get("next-hop-interface")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        )
    });
    let mut state = json!({"interfaces": builder.interfaces});
    if !routes.is_empty() {
        state["routes"] = json!({"config": routes});
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(vlan: bool) -> Value {
        let mut data = json!({
            "name": "data", "role": "data", "interface": "eno2", "mtu": 1500,
            "cidr": "10.20.0.0/24", "gateway_ipv4": "10.20.0.1", "ip_pools": [{"start": "10.20.0.10", "end": "10.20.0.50"}],
            "host_roles": ["control_plane", "worker", "storage"],
        });
        if vlan {
            data["vlan"] = json!(100);
        }
        json!({
            "networks": [
                {"name": "control", "role": "control", "interface": "eno1", "mtu": 9000,
                 "cidr": "10.10.0.0/24", "gateway_ipv4": "10.10.0.1", "default_route": true, "ip_pools": [{"start": "10.10.0.10", "end": "10.10.0.50"}],
                 "host_roles": ["control_plane", "worker", "storage"]},
                data,
                {"name": "storage", "role": "storage-internal", "interface": "eno3", "mtu": 9000,
                 "cidr": "10.30.0.0/24", "ip_pools": [{"start": "10.30.0.10", "end": "10.30.0.50"}],
                 "host_roles": ["storage"]},
                {"name": "storage-ext", "role": "storage-external", "interface": "eno4", "mtu": 9000,
                 "cidr": "10.40.0.0/24", "ip_pools": [{"start": "10.40.0.10", "end": "10.40.0.50"}],
                 "host_roles": ["storage"]},
            ],
            "dns_servers": ["10.10.0.53"],
        })
    }

    fn addresses() -> serde_json::Map<String, Value> {
        let mut map = serde_json::Map::new();
        map.insert("control".into(), json!("10.10.0.5/24"));
        map.insert("storage-internal".into(), json!("10.30.0.5/24"));
        map
    }

    #[test]
    fn renders_primary_and_secondary_addresses() {
        let plan = crate::infra_api::plan(&profile(false)).unwrap();
        let state = render(&plan, &addresses()).unwrap();
        let interfaces = state["interfaces"].as_array().unwrap();
        let control = interfaces
            .iter()
            .find(|i| i["name"] == json!("eno1"))
            .unwrap();
        assert_eq!(control["ipv4"]["address"][0]["ip"], json!("10.10.0.5"));
        let routes = state["routes"]["config"].as_array().unwrap();
        assert_eq!(routes[0]["destination"], json!("0.0.0.0/0"));
        assert_eq!(routes[0]["next-hop-interface"], json!("eno1"));
    }

    #[test]
    fn a_vlan_segment_stacks_on_its_base() {
        let plan = crate::infra_api::plan(&profile(true)).unwrap();
        let state = render(&plan, &addresses()).unwrap();
        let interfaces = state["interfaces"].as_array().unwrap();
        let vlan = interfaces
            .iter()
            .find(|i| i["name"] == json!("eno2.100"))
            .unwrap();
        assert_eq!(vlan["vlan"]["base-iface"], json!("eno2"));
        assert_eq!(vlan["vlan"]["id"], json!(100));
    }

    #[test]
    fn a_missing_primary_address_fails_closed() {
        let plan = crate::infra_api::plan(&profile(false)).unwrap();
        let mut empty = serde_json::Map::new();
        empty.insert("storage-internal".into(), json!("10.30.0.5/24"));
        assert_eq!(
            render(&plan, &empty).unwrap_err(),
            "EPH_NETWORK_ADDRESS_REQUIRED:control"
        );
    }

    #[test]
    fn an_unknown_address_role_is_refused() {
        let plan = crate::infra_api::plan(&profile(false)).unwrap();
        let mut map = addresses();
        map.insert("management".into(), json!("10.50.0.5/24"));
        assert_eq!(
            render(&plan, &map).unwrap_err(),
            "EPH_NETWORK_ADDRESS_ROLE_INVALID"
        );
    }
}
