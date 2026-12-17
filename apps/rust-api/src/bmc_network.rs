//! Judge each BMC endpoint against the dedicated out-of-band network.
//!
//! BMC Redfish/IPMI traffic is separate from Kubernetes control and PXE
//! provisioning. The EPH must have an explicitly addressed BMC/OOB interface
//! or route, and this contract checks endpoints against only the bmc segment.

use serde_json::{json, Value};
use std::net::Ipv4Addr;

const CONTROL_ROLES: [&str; 1] = ["bmc"];

fn endpoint_host(address: &str) -> String {
    let value = address.trim();
    if value.is_empty() {
        return String::new();
    }
    if !value.contains("://") {
        return value.split('/').next().unwrap_or("").to_string();
    }
    let rest = value.split_once("://").map(|(_, rest)| rest).unwrap_or("");
    let authority = rest.split('/').next().unwrap_or("");
    let host = if let Some(stripped) = authority.strip_prefix('[') {
        stripped.split(']').next().unwrap_or("")
    } else {
        authority
            .rsplit_once(':')
            .map(|(host, _)| host)
            .unwrap_or(authority)
    };
    host.to_string()
}

fn endpoint_port(address: &str) -> Option<i64> {
    if !address.contains("://") {
        return None;
    }
    let authority = address
        .split_once("://")
        .map(|(_, rest)| rest)?
        .split('/')
        .next()?;
    let (_, port) = authority.rsplit_once(':')?;
    port.parse::<i64>().ok()
}

fn parse_cidr(value: &str) -> Option<(Ipv4Addr, u8)> {
    let (address, prefix) = value.trim().split_once('/')?;
    let address: Ipv4Addr = address.parse().ok()?;
    let prefix: u8 = prefix.parse().ok()?;
    (prefix <= 32).then_some((address, prefix))
}

fn in_subnet(address: Ipv4Addr, (network, prefix): (Ipv4Addr, u8)) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix as u32)
    };
    (u32::from(address) & mask) == (u32::from(network) & mask)
}

/// Dedicated BMC/OOB subnets a BMC may live on.
pub fn control_subnets(plan: &Value) -> Vec<String> {
    plan.get("networks")
        .and_then(Value::as_array)
        .map(|networks| {
            networks
                .iter()
                .filter(|network| {
                    network
                        .get("role")
                        .and_then(Value::as_str)
                        .map(|role| CONTROL_ROLES.contains(&role))
                        .unwrap_or(false)
                })
                .filter_map(|network| network.get("cidr").and_then(Value::as_str))
                .filter(|cidr| parse_cidr(cidr).is_some())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Emulated BMC ports published by the bootstrap (vbmc / sushy-tools).
pub fn emulated_ports(spec: &Value) -> Vec<i64> {
    let Some(services) = spec
        .get("local_registry")
        .and_then(|registry| registry.get("services"))
        .and_then(Value::as_object)
    else {
        return Vec::new();
    };
    let mut ports = Vec::new();
    for name in ["vbmc", "sushy-tools"] {
        let Some(entries) = services
            .get(name)
            .and_then(|service| service.get("container"))
            .and_then(|container| container.get("ports"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        for entry in entries {
            if let Some(port) = entry.get("containerPort").and_then(Value::as_i64) {
                if (1..=65535).contains(&port) && !ports.contains(&port) {
                    ports.push(port);
                }
            }
        }
    }
    ports
}

fn declares_emulated_bmc(spec: &Value) -> bool {
    spec.get("local_registry")
        .and_then(|registry| registry.get("services"))
        .and_then(Value::as_object)
        .map(|services| services.contains_key("vbmc"))
        .unwrap_or(false)
}

/// Build the per-machine verdicts stored in preflight.
pub fn findings(fleet: &[Value], plan: &Value, spec: &Value, node_ip: Option<&str>) -> Value {
    let subnets: Vec<(Ipv4Addr, u8)> = control_subnets(plan)
        .iter()
        .filter_map(|cidr| parse_cidr(cidr))
        .collect();
    let emulated = declares_emulated_bmc(spec);
    let published = emulated_ports(spec);
    let mut machines = Vec::new();
    let mut warnings = Vec::new();
    if subnets.is_empty() && !emulated {
        warnings.push(json!("BMC_ADDRESS_UNAVAILABLE"));
    }
    for item in fleet {
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let address = item
            .get("bmc_address")
            .and_then(Value::as_str)
            .unwrap_or("");
        let host = endpoint_host(address);
        let mut code = "";
        let mut detail = String::new();
        if host.is_empty() {
            code = "BMC_ADDRESS_UNAVAILABLE";
            detail = "the BMC endpoint carries no host".into();
        } else if emulated {
            let port = endpoint_port(address);
            if let Some(node_ip) = node_ip {
                if host != node_ip {
                    code = "BMC_EMULATOR_NOT_ON_CONTROL_NODE";
                    detail = format!("the emulator answers on {node_ip}, not {host}");
                } else if !published.is_empty()
                    && port.map(|p| !published.contains(&p)).unwrap_or(false)
                {
                    code = "BMC_EMULATOR_PORT_NOT_PUBLISHED";
                    detail = format!(
                        "nothing publishes {host}:{}; the emulators serve {}",
                        port.unwrap_or(0),
                        published
                            .iter()
                            .map(i64::to_string)
                            .collect::<Vec<String>>()
                            .join(", ")
                    );
                }
            }
        } else if let Ok(parsed) = host.parse::<Ipv4Addr>() {
            if !subnets.is_empty() && !subnets.iter().any(|subnet| in_subnet(parsed, *subnet)) {
                code = "BMC_OFF_OOB_NETWORK";
                detail = format!(
                    "{host} is outside the BMC/OOB subnets {}",
                    control_subnets(plan).join(", ")
                );
            }
        } else {
            code = "BMC_ADDRESS_UNVERIFIABLE";
            detail = "a BMC hostname cannot be checked without DNS".into();
        }
        if !code.is_empty() {
            warnings.push(json!(format!(
                "{}: {code}",
                if name.is_empty() { "machine" } else { &name }
            )));
        }
        machines.push(json!({"name": name, "bmc_host": host, "code": code, "detail": detail}));
    }
    json!({
        "subnets": control_subnets(plan),
        "machines": machines,
        "warnings": warnings,
        "ok": warnings.is_empty(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> Value {
        json!({"networks": [
            {"name": "control", "role": "control", "cidr": "10.0.0.0/24"},
            {"name": "data", "role": "data", "cidr": "10.20.0.0/24"},
            {"name": "bmc-oob", "role": "bmc", "cidr": "192.168.50.0/24"},
        ]})
    }

    #[test]
    fn a_bmc_inside_the_oob_subnet_passes() {
        let fleet = vec![json!({"name": "node-1", "bmc_address": "192.168.50.12"})];
        let result = findings(&fleet, &plan(), &json!({}), None);
        assert_eq!(result["ok"], json!(true));
        assert_eq!(result["machines"][0]["bmc_host"], json!("192.168.50.12"));
    }

    #[test]
    fn a_bmc_outside_the_subnet_is_reported() {
        let fleet = vec![json!({"name": "node-1", "bmc_address": "redfish+https://192.168.1.5/x"})];
        let result = findings(&fleet, &plan(), &json!({}), None);
        assert_eq!(
            result["machines"][0]["code"],
            json!("BMC_OFF_OOB_NETWORK")
        );
        assert_eq!(
            result["warnings"][0],
            json!("node-1: BMC_OFF_OOB_NETWORK")
        );
    }

    #[test]
    fn a_bmc_hostname_is_unverifiable_not_assumed() {
        let fleet = vec![json!({"name": "node-1", "bmc_address": "bmc-1.internal"})];
        let result = findings(&fleet, &plan(), &json!({}), None);
        assert_eq!(
            result["machines"][0]["code"],
            json!("BMC_ADDRESS_UNVERIFIABLE")
        );
    }

    #[test]
    fn an_emulator_port_nothing_publishes_is_reported() {
        let fleet = vec![
            json!({"name": "node-1", "bmc_address": "redfish+https://10.0.0.5:6234/redfish/v1"}),
        ];
        let spec = json!({"local_registry": {"services": {
            "vbmc": {"container": {"ports": [{"containerPort": 6230}]}},
        }}});
        let result = findings(&fleet, &plan(), &spec, Some("10.0.0.5"));
        assert_eq!(
            result["machines"][0]["code"],
            json!("BMC_EMULATOR_PORT_NOT_PUBLISHED")
        );
    }
}
