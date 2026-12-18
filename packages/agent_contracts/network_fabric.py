"""Network Fabric addon contract shared by the console and Target Agent.

MetalLB and FRR are platform infrastructure addons, not part of the Metal3
bootstrap path.  This module validates the two-sided BGP peering contract,
renders the Kubernetes addon objects and renders the DC Gateway configuration.

The contract is deliberately strict:

* Kubernetes side: local ASN, router ID, peer IP, peer ASN, plane, VRF.
* Switch side: local ASN, router ID and one neighbor per Kubernetes peer.
* Both sides are cross-checked before anything reaches a cluster.
* A DPDK NIC bound to ``vfio-pci`` cannot carry a Linux BGP session. Its
  ``service_interface`` may intentionally reuse ``external_data.interface``;
  it must not reuse the DPDK or RoCE data NIC.
* RoCEv2 never publishes ordinary Service VIPs.
* The Kubernetes API VIP and registry are never owned by MetalLB.
"""

from __future__ import annotations

import ipaddress
import re
from typing import Any

from packages.agent_contracts.customer_peering import (
    CustomerPeeringError,
    validate_customer_edge,
)
from packages.agent_contracts.fabric_routing import (
    FabricRoutingContractError,
    validate_fabric_routing,
)

PLANES = ("external_data", "ovs_dpdk", "roce_v2")
ADDONS = ("metallb", "frr_k8s", "ingress")
_VENDORS = ("sonic", "cumulus", "frr", "cisco_ios", "cisco_ios_xr", "cisco_nxos")
_TRANSPORTS = ("ssh", "netconf", "rest")
_NAME = re.compile(r"^[a-z0-9](?:[-a-z0-9]*[a-z0-9])?$")
_NODE_LABEL = re.compile(r"^[A-Za-z0-9](?:[-A-Za-z0-9_.]*[A-Za-z0-9])?$")
_POLICY = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.:-]{0,62}$")
_HOST = re.compile(r"^[A-Za-z0-9](?:[A-Za-z0-9.-]{0,251}[A-Za-z0-9])?$")
_USER = re.compile(r"^[A-Za-z0-9_][A-Za-z0-9_.-]{0,31}$")
_CREDENTIAL_REF = re.compile(
    r"^(?:env:[A-Za-z_][A-Za-z0-9_]*|file:/[A-Za-z0-9_./-]{1,240}|plugin://[0-9a-f-]{16,64})$"
)
_SHA256 = re.compile(r"^[0-9a-f]{64}$")
_INTERFACE = re.compile(r"^[A-Za-z0-9_.:@-]{1,15}$")
_VRF = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,14}$")
_VERSION = re.compile(r"^v?[0-9]+\.[0-9]+\.[0-9]+(?:[-.][A-Za-z0-9]+)*$")
_ASN_MAX = 4294967295


class NetworkFabricError(ValueError):
    def __init__(self, code: str) -> None:
        super().__init__(code)
        self.code = code


def _name(value: Any, code: str) -> str:
    if not isinstance(value, str) or not value or len(value) > 63 or not _NAME.fullmatch(value):
        raise NetworkFabricError(code)
    return value


def _node_label(value: Any, code: str) -> str:
    if (
        not isinstance(value, str)
        or not value
        or len(value) > 63
        or not _NODE_LABEL.fullmatch(value)
    ):
        raise NetworkFabricError(code)
    return value


def _policy(value: Any, code: str, default: str) -> str:
    if value is None:
        return default
    if not isinstance(value, str) or not _POLICY.fullmatch(value):
        raise NetworkFabricError(code)
    return value


def _interface(value: Any, code: str) -> str:
    if not isinstance(value, str) or not _INTERFACE.fullmatch(value):
        raise NetworkFabricError(code)
    return value


def _vrf(value: Any) -> str:
    if not isinstance(value, str) or not _VRF.fullmatch(value):
        raise NetworkFabricError("NETWORK_FABRIC_VRF_INVALID")
    return value


def _cidr(value: Any, code: str) -> ipaddress.IPv4Network:
    if not isinstance(value, str) or not value:
        raise NetworkFabricError(code)
    try:
        network = ipaddress.ip_network(value, strict=True)
    except ValueError as exc:
        raise NetworkFabricError(code) from exc
    if not isinstance(network, ipaddress.IPv4Network) or network.prefixlen < 8:
        raise NetworkFabricError(code)
    return network


def _ipv4(value: Any, code: str) -> str:
    if not isinstance(value, str):
        raise NetworkFabricError(code)
    try:
        address = ipaddress.IPv4Address(value)
    except ValueError as exc:
        raise NetworkFabricError(code) from exc
    if address.is_unspecified or address.is_multicast or address.is_loopback:
        raise NetworkFabricError(code)
    return str(address)


def _asn(value: Any, code: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int):
        raise NetworkFabricError(code)
    if value < 1 or value > _ASN_MAX or value == 23456:
        raise NetworkFabricError(code)
    return value


def _version(value: Any, code: str) -> str:
    if not isinstance(value, str) or not _VERSION.fullmatch(value):
        raise NetworkFabricError(code)
    return value


def _bool(value: Any, code: str, default: bool = False) -> bool:
    if value is None:
        return default
    if not isinstance(value, bool):
        raise NetworkFabricError(code)
    return value


def _overlaps(a: ipaddress.IPv4Network, b: ipaddress.IPv4Network) -> bool:
    return a.overlaps(b)


def _addon(value: Any, key: str, default_version: str, *, require: bool) -> dict[str, Any]:
    if not isinstance(value, dict):
        if require:
            raise NetworkFabricError(f"NETWORK_FABRIC_ADDON_{key.upper()}_REQUIRED")
        return {"enabled": False}
    enabled = _bool(value.get("enabled"), f"NETWORK_FABRIC_ADDON_{key.upper()}_ENABLED_INVALID")
    if not enabled:
        return {"enabled": False}
    version = _version(
        value.get("version", default_version),
        f"NETWORK_FABRIC_ADDON_{key.upper()}_VERSION_REQUIRED",
    )
    result: dict[str, Any] = {"enabled": True, "version": version}
    if key == "metallb":
        mode = value.get("mode", "bgp")
        if mode not in ("bgp", "layer2"):
            raise NetworkFabricError("NETWORK_FABRIC_METALLB_MODE_INVALID")
        result["mode"] = mode
        namespace = value.get("namespace", "metallb-system")
        result["namespace"] = _name(namespace, "NETWORK_FABRIC_METALLB_NAMESPACE_INVALID")
    if key == "frr_k8s":
        namespace = value.get("namespace", "frr-k8s-system")
        result["namespace"] = _name(namespace, "NETWORK_FABRIC_FRR_NAMESPACE_INVALID")
    if key == "ingress":
        controller = value.get("controller", "ingress-nginx")
        if controller not in ("ingress-nginx", "haproxy", "none"):
            raise NetworkFabricError("NETWORK_FABRIC_INGRESS_CONTROLLER_INVALID")
        result["controller"] = controller
    return result


def _plane(value: Any, key: str) -> dict[str, Any]:
    if not isinstance(value, dict):
        raise NetworkFabricError(f"NETWORK_FABRIC_PLANE_{key.upper()}_REQUIRED")
    enabled = _bool(
        value.get("enabled"), f"NETWORK_FABRIC_PLANE_{key.upper()}_ENABLED_INVALID", True
    )
    if not enabled:
        return {"enabled": False, "key": key}
    interface = _interface(
        value.get("interface"), f"NETWORK_FABRIC_PLANE_{key.upper()}_INTERFACE_INVALID"
    )
    service_interface: str | None = None
    if value.get("service_interface") is not None:
        service_interface = _interface(
            value.get("service_interface"),
            f"NETWORK_FABRIC_PLANE_{key.upper()}_SERVICE_INTERFACE_INVALID",
        )
    if key == "ovs_dpdk":
        if service_interface is None:
            raise NetworkFabricError("NETWORK_FABRIC_DPDK_SERVICE_INTERFACE_REQUIRED")
        if service_interface == interface:
            raise NetworkFabricError("NETWORK_FABRIC_DPDK_SERVICE_INTERFACE_SHARES_VFIO_NIC")
    vrf = _vrf(value.get("vrf", f"vrf-{key.replace('_', '-')}"))
    cidr = _cidr(value.get("cidr"), f"NETWORK_FABRIC_PLANE_{key.upper()}_CIDR_INVALID")
    advertise = _bool(
        value.get("advertise"), f"NETWORK_FABRIC_PLANE_{key.upper()}_ADVERTISE_INVALID"
    )
    if key == "roce_v2" and advertise:
        raise NetworkFabricError("NETWORK_FABRIC_ROCE_SERVICE_ADVERTISEMENT_FORBIDDEN")
    if key != "external_data" and advertise:
        raise NetworkFabricError("NETWORK_FABRIC_METALLB_ADVERTISEMENT_REQUIRES_BOND_DATA")
    auto_assign = _bool(
        value.get("auto_assign"),
        f"NETWORK_FABRIC_PLANE_{key.upper()}_AUTO_ASSIGN_INVALID",
        key == "external_data" and bool(value.get("service_pool")),
    )
    pool_text = value.get("service_pool")
    pool = None
    if pool_text is not None:
        if isinstance(pool_text, dict):
            pool_text = pool_text.get("cidr")
        pool = _cidr(pool_text, f"NETWORK_FABRIC_PLANE_{key.upper()}_SERVICE_POOL_INVALID")
    if advertise and pool is None:
        raise NetworkFabricError(f"NETWORK_FABRIC_PLANE_{key.upper()}_SERVICE_POOL_REQUIRED")
    if key != "external_data" and pool is not None:
        raise NetworkFabricError("NETWORK_FABRIC_METALLB_POOL_REQUIRES_BOND_DATA")
    if auto_assign and pool is None:
        raise NetworkFabricError(f"NETWORK_FABRIC_PLANE_{key.upper()}_AUTO_ASSIGN_REQUIRES_POOL")
    if pool is not None and _overlaps(pool, cidr):
        raise NetworkFabricError(f"NETWORK_FABRIC_PLANE_{key.upper()}_SERVICE_POOL_OVERLAPS_PLANE")
    return {
        "enabled": True,
        "key": key,
        "interface": interface,
        "service_interface": service_interface or interface,
        "vrf": vrf,
        "cidr": str(cidr),
        "gateway": _ipv4(value["gateway"], f"NETWORK_FABRIC_PLANE_{key.upper()}_GATEWAY_INVALID")
        if value.get("gateway") is not None
        else None,
        "mtu": _mtu(value.get("mtu", 9000), f"NETWORK_FABRIC_PLANE_{key.upper()}_MTU_INVALID"),
        "advertise": advertise,
        "auto_assign": auto_assign,
        "service_pool": str(pool) if pool is not None else None,
    }


def _mtu(value: Any, code: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or not 576 <= value <= 9216:
        raise NetworkFabricError(code)
    return value


def _peer(value: Any, local_asn: int, index: int) -> dict[str, Any]:
    if not isinstance(value, dict):
        raise NetworkFabricError("NETWORK_FABRIC_BGP_PEER_INVALID")
    name = _name(value.get("name"), "NETWORK_FABRIC_BGP_PEER_NAME_INVALID")
    plane = value.get("plane")
    if plane not in PLANES:
        raise NetworkFabricError("NETWORK_FABRIC_BGP_PEER_PLANE_INVALID")
    node_name = _node_label(value.get("node_name"), "NETWORK_FABRIC_BGP_PEER_NODE_NAME_INVALID")
    local_ip = _ipv4(
        value.get("local_ip"), f"NETWORK_FABRIC_BGP_PEER_{name.upper()}_LOCAL_IP_INVALID"
    )
    peer_ip = _ipv4(value.get("peer_ip"), f"NETWORK_FABRIC_BGP_PEER_{name.upper()}_PEER_IP_INVALID")
    router_id = _ipv4(
        value.get("router_id", local_ip),
        f"NETWORK_FABRIC_BGP_PEER_{name.upper()}_ROUTER_ID_INVALID",
    )
    peer_asn = _asn(
        value.get("peer_asn"), f"NETWORK_FABRIC_BGP_PEER_{name.upper()}_PEER_ASN_INVALID"
    )
    peer_type = value.get("peer_type", "external")
    if peer_type not in ("external", "internal"):
        raise NetworkFabricError("NETWORK_FABRIC_BGP_PEER_TYPE_INVALID")
    if peer_type == "external" and peer_asn == local_asn:
        raise NetworkFabricError("NETWORK_FABRIC_BGP_EXTERNAL_PEER_ASN_EQUALS_LOCAL")
    if peer_type == "internal" and peer_asn != local_asn:
        raise NetworkFabricError("NETWORK_FABRIC_BGP_INTERNAL_PEER_ASN_MISMATCH")
    bfd = value.get("bfd", {})
    if bfd is None:
        bfd = {}
    if not isinstance(bfd, dict):
        raise NetworkFabricError("NETWORK_FABRIC_BGP_BFD_INVALID")
    bfd_enabled = _bool(bfd.get("enabled"), "NETWORK_FABRIC_BGP_BFD_ENABLED_INVALID")
    if bfd_enabled and len(name) > 59:
        raise NetworkFabricError("NETWORK_FABRIC_BGP_PEER_BFD_NAME_TOO_LONG")
    families = value.get("address_families", ["ipv4"])
    if (
        not isinstance(families, list)
        or not families
        or any(item not in ("ipv4", "ipv6") for item in families)
    ):
        raise NetworkFabricError("NETWORK_FABRIC_BGP_ADDRESS_FAMILY_INVALID")
    return {
        "index": index,
        "name": name,
        "plane": plane,
        "node_name": node_name,
        "local_ip": local_ip,
        "peer_ip": peer_ip,
        "router_id": router_id,
        "peer_asn": peer_asn,
        "peer_type": peer_type,
        "vrf": _vrf(value.get("vrf", f"vrf-{plane.replace('_', '-')}")),
        "bfd_enabled": bfd_enabled,
        "address_families": list(dict.fromkeys(families)),
        "export_policy": _policy(
            value.get("export_policy"),
            "NETWORK_FABRIC_BGP_EXPORT_POLICY_INVALID",
            f"{plane.replace('_', '-')}-export",
        ),
        "import_policy": _policy(
            value.get("import_policy"),
            "NETWORK_FABRIC_BGP_IMPORT_POLICY_INVALID",
            f"{plane.replace('_', '-')}-import",
        ),
    }


def _switch_management(value: Any) -> dict[str, Any] | None:
    if value is None:
        return None
    if not isinstance(value, dict):
        raise NetworkFabricError("NETWORK_FABRIC_SWITCH_MANAGEMENT_INVALID")
    transport = value.get("transport", "ssh")
    if transport not in _TRANSPORTS:
        raise NetworkFabricError("NETWORK_FABRIC_SWITCH_MANAGEMENT_TRANSPORT_UNSUPPORTED")
    host = str(value.get("host") or "").strip()
    if not _HOST.fullmatch(host):
        raise NetworkFabricError("NETWORK_FABRIC_SWITCH_MANAGEMENT_HOST_INVALID")
    username = str(value.get("username") or "").strip()
    if not _USER.fullmatch(username):
        raise NetworkFabricError("NETWORK_FABRIC_SWITCH_MANAGEMENT_USERNAME_INVALID")
    credential_ref = str(value.get("credential_ref") or "").strip()
    if not _CREDENTIAL_REF.fullmatch(credential_ref):
        raise NetworkFabricError("NETWORK_FABRIC_SWITCH_MANAGEMENT_CREDENTIAL_REF_INVALID")
    if ".." in credential_ref:
        raise NetworkFabricError("NETWORK_FABRIC_SWITCH_MANAGEMENT_CREDENTIAL_REF_INVALID")
    password = value.get("password")
    if password is not None:
        if (
            not isinstance(password, str)
            or not password
            or len(password) > 4096
            or "\x00" in password
        ):
            raise NetworkFabricError("NETWORK_FABRIC_SWITCH_MANAGEMENT_PASSWORD_INVALID")
    private_key_ref = value.get("private_key_ref")
    if private_key_ref is not None:
        private_key_ref = str(private_key_ref).strip()
        if not _CREDENTIAL_REF.fullmatch(private_key_ref) or ".." in private_key_ref:
            raise NetworkFabricError("NETWORK_FABRIC_SWITCH_MANAGEMENT_KEY_REF_INVALID")
    host_key = str(value.get("host_key_sha256") or "").strip().lower().replace(":", "")
    if transport == "rest":
        # REST is authenticated over TLS. An optional pinned host key is still
        # accepted for deployments that terminate SSH management on the same
        # address, but it is not required to make an HTTP request.
        if host_key and not _SHA256.fullmatch(host_key):
            raise NetworkFabricError("NETWORK_FABRIC_SWITCH_MANAGEMENT_HOST_KEY_INVALID")
    elif not _SHA256.fullmatch(host_key):
        raise NetworkFabricError("NETWORK_FABRIC_SWITCH_MANAGEMENT_HOST_KEY_INVALID")
    default_port = {"ssh": 22, "netconf": 830, "rest": 443}[transport]
    port = value.get("port", default_port)
    if isinstance(port, bool) or not isinstance(port, int) or not 1 <= port <= 65535:
        raise NetworkFabricError("NETWORK_FABRIC_SWITCH_MANAGEMENT_PORT_INVALID")
    privilege = value.get("privilege", "sudo" if transport == "ssh" else "direct")
    if privilege not in ("sudo", "direct"):
        raise NetworkFabricError("NETWORK_FABRIC_SWITCH_MANAGEMENT_PRIVILEGE_INVALID")
    if transport != "ssh" and privilege != "direct":
        raise NetworkFabricError("NETWORK_FABRIC_SWITCH_MANAGEMENT_PRIVILEGE_INVALID")
    connect_timeout = value.get("connect_timeout", 10.0)
    command_timeout = value.get("command_timeout", 30.0)
    if (
        isinstance(connect_timeout, bool)
        or not isinstance(connect_timeout, (int, float))
        or not 1 <= connect_timeout <= 60
    ):
        raise NetworkFabricError("NETWORK_FABRIC_SWITCH_MANAGEMENT_TIMEOUT_INVALID")
    if (
        isinstance(command_timeout, bool)
        or not isinstance(command_timeout, (int, float))
        or not 5 <= command_timeout <= 300
    ):
        raise NetworkFabricError("NETWORK_FABRIC_SWITCH_MANAGEMENT_TIMEOUT_INVALID")
    ca_ref = value.get("ca_ref")
    if ca_ref is not None:
        ca_ref = str(ca_ref).strip()
        if not _CREDENTIAL_REF.fullmatch(ca_ref) or ".." in ca_ref:
            raise NetworkFabricError("NETWORK_FABRIC_SWITCH_MANAGEMENT_CA_REF_INVALID")
    verify_tls = value.get("verify_tls", True)
    if not isinstance(verify_tls, bool):
        raise NetworkFabricError("NETWORK_FABRIC_SWITCH_MANAGEMENT_TLS_VERIFY_INVALID")
    rest_path = value.get("rest_path", "/ins")
    if (
        not isinstance(rest_path, str)
        or not rest_path.startswith("/")
        or len(rest_path) > 253
        or ".." in rest_path
        or any(ch.isspace() for ch in rest_path)
    ):
        raise NetworkFabricError("NETWORK_FABRIC_SWITCH_MANAGEMENT_REST_PATH_INVALID")
    return {
        "transport": transport,
        "host": host,
        "port": port,
        "username": username,
        "credential_ref": credential_ref,
        "password": password,
        "private_key_ref": private_key_ref,
        "host_key_sha256": host_key or None,
        "privilege": privilege,
        "connect_timeout": float(connect_timeout),
        "command_timeout": float(command_timeout),
        "ca_ref": ca_ref,
        "verify_tls": verify_tls,
        "rest_path": rest_path,
    }


def _switch(value: Any, peers: list[dict[str, Any]]) -> dict[str, Any]:
    if not isinstance(value, dict):
        if peers:
            raise NetworkFabricError("NETWORK_FABRIC_SWITCH_BGP_REQUIRED")
        return {"enabled": False}
    local_asn = _asn(value.get("local_asn"), "NETWORK_FABRIC_SWITCH_LOCAL_ASN_INVALID")
    router_id = _ipv4(value.get("router_id"), "NETWORK_FABRIC_SWITCH_ROUTER_ID_INVALID")
    vendor = value.get("vendor", "sonic")
    if vendor not in _VENDORS:
        raise NetworkFabricError("NETWORK_FABRIC_SWITCH_VENDOR_UNSUPPORTED")
    groups_value = value.get("peer_groups", [])
    if not isinstance(groups_value, list):
        raise NetworkFabricError("NETWORK_FABRIC_SWITCH_PEER_GROUPS_INVALID")
    peer_groups: list[dict[str, Any]] = []
    groups_by_name: dict[str, dict[str, Any]] = {}
    for item in groups_value:
        if not isinstance(item, dict):
            raise NetworkFabricError("NETWORK_FABRIC_SWITCH_PEER_GROUP_INVALID")
        name = _name(item.get("name"), "NETWORK_FABRIC_SWITCH_PEER_GROUP_NAME_INVALID")
        if name in groups_by_name:
            raise NetworkFabricError("NETWORK_FABRIC_SWITCH_PEER_GROUP_NAME_DUPLICATE")
        peer_asn = _asn(item.get("peer_asn"), "NETWORK_FABRIC_SWITCH_PEER_GROUP_ASN_INVALID")
        keepalive = item.get("keepalive_seconds", 3)
        hold = item.get("hold_seconds", 9)
        if (
            isinstance(keepalive, bool)
            or not isinstance(keepalive, int)
            or not 1 <= keepalive <= 65535
            or isinstance(hold, bool)
            or not isinstance(hold, int)
            or hold < keepalive * 3
            or hold > 65535
        ):
            raise NetworkFabricError("NETWORK_FABRIC_SWITCH_PEER_GROUP_TIMERS_INVALID")
        address_families = item.get("address_families", ["ipv4"])
        if address_families != ["ipv4"]:
            raise NetworkFabricError("NETWORK_FABRIC_SWITCH_PEER_GROUP_ADDRESS_FAMILY_UNSUPPORTED")
        group = {
            "name": name,
            "peer_asn": peer_asn,
            "keepalive_seconds": keepalive,
            "hold_seconds": hold,
            "bfd_enabled": _bool(
                item.get("bfd_enabled"), "NETWORK_FABRIC_SWITCH_PEER_GROUP_BFD_INVALID", False
            ),
            "address_families": address_families,
        }
        groups_by_name[name] = group
        peer_groups.append(group)
    neighbors_value = value.get("neighbors", [])
    if not isinstance(neighbors_value, list):
        raise NetworkFabricError("NETWORK_FABRIC_SWITCH_NEIGHBORS_INVALID")
    neighbors: list[dict[str, Any]] = []
    by_name: dict[str, dict[str, Any]] = {}
    for item in neighbors_value:
        if not isinstance(item, dict):
            raise NetworkFabricError("NETWORK_FABRIC_SWITCH_NEIGHBOR_INVALID")
        name = _name(item.get("name"), "NETWORK_FABRIC_SWITCH_NEIGHBOR_NAME_INVALID")
        if name in by_name:
            raise NetworkFabricError("NETWORK_FABRIC_SWITCH_NEIGHBOR_NAME_DUPLICATE")
        plane = item.get("plane")
        if plane not in PLANES:
            raise NetworkFabricError("NETWORK_FABRIC_SWITCH_NEIGHBOR_PLANE_INVALID")
        local_ip = _ipv4(item.get("local_ip"), "NETWORK_FABRIC_SWITCH_NEIGHBOR_LOCAL_IP_INVALID")
        peer_ip = _ipv4(item.get("peer_ip"), "NETWORK_FABRIC_SWITCH_NEIGHBOR_PEER_IP_INVALID")
        peer_asn = _asn(item.get("peer_asn"), "NETWORK_FABRIC_SWITCH_NEIGHBOR_PEER_ASN_INVALID")
        group_name = item.get("peer_group")
        if group_name is not None:
            group_name = _name(group_name, "NETWORK_FABRIC_SWITCH_PEER_GROUP_REFERENCE_INVALID")
            group = groups_by_name.get(group_name)
            if group is None:
                raise NetworkFabricError("NETWORK_FABRIC_SWITCH_PEER_GROUP_REFERENCE_MISSING")
            if group["peer_asn"] != peer_asn:
                raise NetworkFabricError("NETWORK_FABRIC_SWITCH_PEER_GROUP_ASN_MISMATCH")
            if vendor == "cisco_ios_xr":
                raise NetworkFabricError("NETWORK_FABRIC_SWITCH_PEER_GROUP_VENDOR_UNSUPPORTED")
        neighbor = {
            "name": name,
            "plane": plane,
            "local_ip": local_ip,
            "peer_ip": peer_ip,
            "peer_asn": peer_asn,
            "peer_group": group_name,
            "description": str(item.get("description", f"kubernetes-{plane.replace('_', '-')}"))[
                :255
            ],
        }
        by_name[name] = neighbor
        neighbors.append(neighbor)
    device_id = value.get("device_id")
    if device_id is not None:
        device_id = _name(device_id, "NETWORK_FABRIC_SWITCH_DEVICE_ID_INVALID")
    device_role = value.get("device_role")
    if device_role is not None and device_role not in (
        "spine", "leaf", "border_leaf", "gateway"
    ):
        raise NetworkFabricError("NETWORK_FABRIC_SWITCH_DEVICE_ROLE_INVALID")
    return {
        "enabled": True,
        "device_id": device_id,
        "device_role": device_role,
        "local_asn": local_asn,
        "router_id": router_id,
        "vendor": vendor,
        "peer_groups": peer_groups,
        "neighbors": neighbors,
        "management": _switch_management(value.get("management")),
    }


def _cross_check_bgp(
    routing: dict[str, Any], switch: dict[str, Any], planes: dict[str, Any]
) -> None:
    if not switch.get("enabled"):
        if routing["peers"]:
            raise NetworkFabricError("NETWORK_FABRIC_SWITCH_BGP_REQUIRED")
        return
    if switch["router_id"] == routing["router_id"]:
        raise NetworkFabricError("NETWORK_FABRIC_ROUTER_ID_CONFLICT")
    for peer in routing["peers"]:
        plane = planes.get(peer["plane"], {"enabled": False})
        if not plane.get("enabled"):
            raise NetworkFabricError("NETWORK_FABRIC_BGP_PEER_ON_DISABLED_PLANE")
        plane_net = ipaddress.ip_network(plane["cidr"])
        if ipaddress.ip_address(peer["local_ip"]) not in plane_net:
            raise NetworkFabricError(
                f"NETWORK_FABRIC_BGP_PEER_{peer['name'].upper()}_LOCAL_IP_OUTSIDE_PLANE"
            )
        if ipaddress.ip_address(peer["peer_ip"]) not in plane_net:
            raise NetworkFabricError(
                f"NETWORK_FABRIC_BGP_PEER_{peer['name'].upper()}_PEER_IP_OUTSIDE_PLANE"
            )
        if peer["router_id"] == switch["router_id"]:
            raise NetworkFabricError("NETWORK_FABRIC_ROUTER_ID_CONFLICT")
        if peer["peer_asn"] != switch["local_asn"]:
            raise NetworkFabricError(
                f"NETWORK_FABRIC_BGP_PEER_{peer['name'].upper()}_PEER_ASN_MISMATCH"
            )
        neighbor = next(
            (item for item in switch["neighbors"] if item["name"] == peer["name"]), None
        )
        if neighbor is None:
            raise NetworkFabricError(
                f"NETWORK_FABRIC_SWITCH_NEIGHBOR_{peer['name'].upper()}_MISSING"
            )
        if neighbor["local_ip"] != peer["peer_ip"]:
            raise NetworkFabricError(
                f"NETWORK_FABRIC_BGP_PEER_{peer['name'].upper()}_SWITCH_LOCAL_IP_MISMATCH"
            )
        if neighbor["peer_ip"] != peer["local_ip"]:
            raise NetworkFabricError(
                f"NETWORK_FABRIC_BGP_PEER_{peer['name'].upper()}_K8S_LOCAL_IP_MISMATCH"
            )
        if neighbor["peer_asn"] != routing["local_asn"]:
            raise NetworkFabricError(
                f"NETWORK_FABRIC_BGP_PEER_{peer['name'].upper()}_K8S_ASN_MISMATCH"
            )
        if neighbor["plane"] != peer["plane"]:
            raise NetworkFabricError(
                f"NETWORK_FABRIC_BGP_PEER_{peer['name'].upper()}_PLANE_MISMATCH"
            )
    configured = {item["name"] for item in switch["neighbors"]}
    expected = {peer["name"] for peer in routing["peers"]}
    if configured != expected:
        raise NetworkFabricError("NETWORK_FABRIC_SWITCH_NEIGHBOR_SET_MISMATCH")


def _services(value: Any) -> dict[str, Any]:
    if not isinstance(value, dict):
        raise NetworkFabricError("NETWORK_FABRIC_SERVICES_REQUIRED")
    api = value.get("kubernetes_api")
    if not isinstance(api, dict):
        raise NetworkFabricError("NETWORK_FABRIC_API_SERVICE_REQUIRED")
    managed_by = api.get("managed_by")
    if managed_by in ("metallb", "bgp"):
        raise NetworkFabricError("NETWORK_FABRIC_API_VIP_MUST_NOT_USE_METALLB")
    if managed_by not in ("external_ha", "control_plane"):
        raise NetworkFabricError("NETWORK_FABRIC_API_VIP_MANAGER_INVALID")
    registry = value.get("registry")
    if not isinstance(registry, dict):
        raise NetworkFabricError("NETWORK_FABRIC_REGISTRY_REQUIRED")
    exposure = registry.get("exposure")
    if exposure not in ("internal", "internal_and_optional_external"):
        raise NetworkFabricError("NETWORK_FABRIC_REGISTRY_EXPOSURE_INVALID")
    cnf = value.get("cnf", {})
    if not isinstance(cnf, dict):
        raise NetworkFabricError("NETWORK_FABRIC_CNF_SERVICE_INVALID")
    return {
        "kubernetes_api": {
            "endpoint": str(api.get("endpoint", "control_plane_vip"))[:253],
            "managed_by": managed_by,
        },
        "registry": {
            "endpoint": str(registry.get("endpoint", "registry_vip"))[:253],
            "exposure": exposure,
        },
        "cnf": {
            "exposure": cnf.get("exposure", "metallb"),
            "ingress": _bool(cnf.get("ingress"), "NETWORK_FABRIC_CNF_INGRESS_INVALID", True),
        },
    }


def plan_network_fabric(value: Any) -> dict[str, Any]:
    """Validate and normalize a NetworkFabric document.

    ``None`` or ``{"enabled": false}`` returns an explicit disabled plan.
    """

    if value is None:
        return {"enabled": False, "side_effects": False}
    if not isinstance(value, dict):
        raise NetworkFabricError("NETWORK_FABRIC_SPEC_INVALID")
    spec = value.get("spec", value)
    if not isinstance(spec, dict):
        raise NetworkFabricError("NETWORK_FABRIC_SPEC_INVALID")
    enabled = _bool(spec.get("enabled"), "NETWORK_FABRIC_ENABLED_INVALID", True)
    if not enabled:
        return {"enabled": False, "side_effects": False}

    addons_value = spec.get("addons")
    if not isinstance(addons_value, dict):
        raise NetworkFabricError("NETWORK_FABRIC_ADDONS_REQUIRED")
    metallb = _addon(addons_value.get("metallb"), "metallb", "v0.14.9", require=True)
    frr = _addon(addons_value.get("frr_k8s"), "frr_k8s", "v0.0.21", require=True)
    ingress = _addon(addons_value.get("ingress"), "ingress", "v1.12.1", require=False)
    if not metallb.get("enabled"):
        raise NetworkFabricError("NETWORK_FABRIC_METALLB_REQUIRED")
    if metallb["mode"] == "bgp" and not frr.get("enabled"):
        raise NetworkFabricError("NETWORK_FABRIC_BGP_MODE_REQUIRES_FRR")
    if ingress.get("enabled") and ingress["controller"] == "none":
        raise NetworkFabricError("NETWORK_FABRIC_INGRESS_CONTROLLER_REQUIRED")

    routing_value = spec.get("routing")
    if not isinstance(routing_value, dict):
        raise NetworkFabricError("NETWORK_FABRIC_ROUTING_REQUIRED")
    bgp_value = routing_value.get("bgp")
    if not isinstance(bgp_value, dict):
        raise NetworkFabricError("NETWORK_FABRIC_BGP_REQUIRED")
    local_asn = _asn(bgp_value.get("local_asn"), "NETWORK_FABRIC_BGP_LOCAL_ASN_INVALID")
    router_id = _ipv4(bgp_value.get("router_id"), "NETWORK_FABRIC_BGP_ROUTER_ID_INVALID")
    peers_value = bgp_value.get("peers")
    if not isinstance(peers_value, list) or not peers_value:
        raise NetworkFabricError("NETWORK_FABRIC_BGP_PEERS_REQUIRED")
    routing = {
        "local_asn": local_asn,
        "router_id": router_id,
        "peers": [_peer(item, local_asn, index) for index, item in enumerate(peers_value)],
    }
    peer_names = [peer["name"] for peer in routing["peers"]]
    if len(peer_names) != len(set(peer_names)):
        raise NetworkFabricError("NETWORK_FABRIC_BGP_PEER_NAME_DUPLICATE")
    peer_endpoints = [(peer["node_name"], peer["peer_ip"]) for peer in routing["peers"]]
    if len(peer_endpoints) != len(set(peer_endpoints)):
        raise NetworkFabricError("NETWORK_FABRIC_BGP_PEER_NODE_ENDPOINT_DUPLICATE")
    node_router_ids: dict[str, str] = {}
    router_id_owners: dict[str, str] = {}
    for peer in routing["peers"]:
        node_name = peer["node_name"]
        router_id = peer["router_id"]
        if node_name in node_router_ids and node_router_ids[node_name] != router_id:
            raise NetworkFabricError("NETWORK_FABRIC_BGP_PEER_NODE_ROUTER_ID_CONFLICT")
        if router_id in router_id_owners and router_id_owners[router_id] != node_name:
            raise NetworkFabricError("NETWORK_FABRIC_BGP_PEER_ROUTER_ID_DUPLICATE")
        node_router_ids[node_name] = router_id
        router_id_owners[router_id] = node_name
    if any(peer["plane"] != "external_data" for peer in routing["peers"]):
        raise NetworkFabricError("NETWORK_FABRIC_METALLB_BGP_REQUIRES_BOND_DATA")

    planes_value = spec.get("planes")
    if not isinstance(planes_value, dict):
        raise NetworkFabricError("NETWORK_FABRIC_PLANES_REQUIRED")
    planes = {key: _plane(planes_value.get(key), key) for key in PLANES}
    if not planes["external_data"].get("enabled"):
        raise NetworkFabricError("NETWORK_FABRIC_EXTERNAL_DATA_REQUIRED")

    # Data-plane interfaces are physically distinct. The DPDK Linux service
    # interface is deliberately excluded: sharing external_data is supported.
    data_interfaces: dict[str, str] = {}
    for plane_name, plane in planes.items():
        if not plane.get("enabled"):
            continue
        interface = plane["interface"]
        owner = data_interfaces.get(interface)
        if owner is not None:
            raise NetworkFabricError(
                f"NETWORK_FABRIC_PLANE_INTERFACE_DUPLICATED_{owner.upper()}_{plane_name.upper()}"
            )
        data_interfaces[interface] = plane_name

    dpdk = planes["ovs_dpdk"]
    if dpdk.get("enabled") and dpdk["service_interface"] in {
        dpdk["interface"],
        planes["roce_v2"].get("interface"),
    }:
        raise NetworkFabricError("NETWORK_FABRIC_DPDK_SERVICE_INTERFACE_SHARES_DATA_NIC")

    switch = _switch(spec.get("switch_bgp"), routing["peers"])
    _cross_check_bgp(routing, switch, planes)
    try:
        fabric_routing = validate_fabric_routing(spec)
    except FabricRoutingContractError as exc:
        raise NetworkFabricError(str(exc)) from exc

    # Customer PE eBGP is a separate routing domain. It may only target an
    # explicitly inventoried Border Leaf and is never rendered as a MetalLB peer.
    customer_edge = None
    customer_edge_value = spec.get("customer_edge")
    if customer_edge_value is not None:
        switch_inventory = spec.get("switch_bgp")
        inventory_value = (
            switch_inventory.get("devices")
            if isinstance(switch_inventory, dict)
            else None
        )
        if not isinstance(inventory_value, list):
            raise NetworkFabricError("NETWORK_FABRIC_SWITCH_INVENTORY_REQUIRED")
        managed_switches: dict[str, dict[str, Any]] = {}
        for entry in inventory_value:
            if not isinstance(entry, dict):
                raise NetworkFabricError("NETWORK_FABRIC_SWITCH_INVENTORY_ENTRY_INVALID")
            switch_id = _name(
                entry.get("id"), "NETWORK_FABRIC_SWITCH_INVENTORY_ID_INVALID"
            )
            if switch_id in managed_switches:
                raise NetworkFabricError("NETWORK_FABRIC_SWITCH_INVENTORY_ID_DUPLICATE")
            role = entry.get("role")
            if role not in ("border_leaf", "leaf", "spine", "gateway"):
                raise NetworkFabricError("NETWORK_FABRIC_SWITCH_INVENTORY_ROLE_INVALID")
            managed_switches[switch_id] = {"role": role}
        try:
            customer_edge = validate_customer_edge(customer_edge_value, managed_switches)
        except CustomerPeeringError as exc:
            raise NetworkFabricError(str(exc)) from exc
        workload_peer_addresses = {peer["peer_ip"] for peer in routing["peers"]}
        if any(peer["peer_ip"] in workload_peer_addresses for peer in customer_edge["peers"]):
            raise NetworkFabricError(
                "NETWORK_FABRIC_CUSTOMER_EDGE_PEER_CONFLICTS_WITH_WORKLOAD_BGP"
            )

    pools: list[ipaddress.IPv4Network] = []
    for key, plane in planes.items():
        if plane.get("service_pool"):
            network = ipaddress.ip_network(plane["service_pool"])
            for other in pools:
                if _overlaps(network, other):
                    raise NetworkFabricError(
                        f"NETWORK_FABRIC_SERVICE_POOL_{key.upper()}_OVERLAPS_OTHER_POOL"
                    )
            pools.append(network)
            if plane.get("advertise") and not metallb.get("enabled"):
                raise NetworkFabricError("NETWORK_FABRIC_ADVERTISE_REQUIRES_METALLB")

    services = _services(spec.get("services"))

    return {
        "enabled": True,
        "addons": {"metallb": metallb, "frr_k8s": frr, "ingress": ingress},
        "routing": routing,
        "switch_bgp": switch,
        "fabric_topology": fabric_routing["fabric_topology"],
        "calico_bgp": fabric_routing["calico_bgp"],
        "customer_edge": customer_edge,
        "planes": planes,
        "services": services,
    }


def render_network_fabric_manifests(plan: dict[str, Any]) -> list[dict[str, Any]]:
    """Render MetalLB pools, BFD profiles, BGP peers and advertisements."""

    if not plan.get("enabled"):
        return []
    metallb = plan["addons"]["metallb"]
    namespace = metallb["namespace"]
    business = plan["planes"]["external_data"]
    documents: list[dict[str, Any]] = []
    pool_name = "external-data-vip"
    if business.get("service_pool"):
        documents.append({
            "apiVersion": "metallb.io/v1beta1",
            "kind": "IPAddressPool",
            "metadata": {"name": pool_name, "namespace": namespace},
            "spec": {
                "addresses": [business["service_pool"]],
                "autoAssign": business["auto_assign"],
            },
        })

    for peer in plan["routing"]["peers"]:
        peer_name = peer["name"]
        bfd_profile = f"{peer_name}-bfd"
        if peer["bfd_enabled"]:
            documents.append({
                "apiVersion": "metallb.io/v1beta1",
                "kind": "BFDProfile",
                "metadata": {"name": bfd_profile, "namespace": namespace},
                "spec": {
                    "transmitInterval": 300,
                    "receiveInterval": 300,
                    "detectMultiplier": 3,
                },
            })
        peer_spec: dict[str, Any] = {
            "myASN": plan["routing"]["local_asn"],
            "peerASN": peer["peer_asn"],
            "peerAddress": peer["peer_ip"],
            "sourceAddress": peer["local_ip"],
            "peerPort": 179,
            "routerID": peer["router_id"],
        }
        if peer["bfd_enabled"]:
            peer_spec["bfdProfile"] = bfd_profile
        documents.append({
            "apiVersion": "metallb.io/v1beta2",
            "kind": "BGPPeer",
            "metadata": {"name": peer_name, "namespace": namespace},
            "spec": {
                **peer_spec,
                "nodeSelectors": [
                    {"matchLabels": {"kubernetes.io/hostname": peer["node_name"]}}
                ],
            },
        })

    if business.get("service_pool") and business.get("advertise"):
        documents.append({
            "apiVersion": "metallb.io/v1beta1",
            "kind": "BGPAdvertisement",
            "metadata": {"name": "external-data-bgp", "namespace": namespace},
            "spec": {
                "ipAddressPools": [pool_name],
                "peers": [peer["name"] for peer in plan["routing"]["peers"]],
            },
        })
    return documents


def _switch_neighbor_line(neighbor: dict[str, Any], syntax: str) -> list[str]:
    if syntax == "frr":
        return [
            f" neighbor {neighbor['peer_ip']} remote-as {neighbor['peer_asn']}",
            f" neighbor {neighbor['peer_ip']} description {neighbor['name']}",
            f" neighbor {neighbor['peer_ip']} update-source {neighbor['local_ip']}",
        ]
    if syntax == "ios":
        return [
            f" neighbor {neighbor['peer_ip']} remote-as {neighbor['peer_asn']}",
            f" neighbor {neighbor['peer_ip']} description {neighbor['name']}",
            f" neighbor {neighbor['peer_ip']} update-source {neighbor['local_ip']}",
        ]
    return []


def render_switch_bgp_config(plan: dict[str, Any], vendor: str | None = None) -> str:
    """Render DC Gateway BGP configuration for a supported switch adapter."""

    switch = plan.get("switch_bgp") if isinstance(plan, dict) else None
    if not switch or not switch.get("enabled"):
        raise NetworkFabricError("NETWORK_FABRIC_SWITCH_BGP_REQUIRED")
    selected = vendor or switch["vendor"]
    if selected not in _VENDORS:
        raise NetworkFabricError("NETWORK_FABRIC_SWITCH_VENDOR_UNSUPPORTED")
    syntax = "ios" if selected in ("cisco_ios", "cisco_nxos") else "frr"
    lines = [
        f"! generated by ai-agent-stack network-fabric for {selected}",
        f"! switch local ASN {switch['local_asn']}, router-id {switch['router_id']}",
        "! review prefix lists and route maps before applying",
    ]
    if selected in ("cisco_ios", "cisco_nxos"):
        lines += [f"router bgp {switch['local_asn']}", f" bgp router-id {switch['router_id']}"]
    else:
        lines += [f"router bgp {switch['local_asn']}", f" bgp router-id {switch['router_id']}"]
    groups = switch.get("peer_groups", [])
    grouped = {
        neighbor.get("peer_group")
        for neighbor in switch["neighbors"]
        if neighbor.get("peer_group")
    }
    for group in groups:
        if group["name"] not in grouped:
            continue
        name = group["name"]
        lines.append(f" neighbor {name} peer-group")
        lines.append(f" neighbor {name} remote-as {group['peer_asn']}")
        lines.append(
            f" neighbor {name} timers {group['keepalive_seconds']} {group['hold_seconds']}"
        )
        if group["bfd_enabled"]:
            bfd_command = "fall-over bfd" if syntax == "ios" else "bfd"
            lines.append(f" neighbor {name} {bfd_command}")
    for neighbor in switch["neighbors"]:
        if neighbor.get("peer_group"):
            lines.append(f" neighbor {neighbor['peer_ip']} peer-group {neighbor['peer_group']}")
            lines.append(f" neighbor {neighbor['peer_ip']} description {neighbor['name']}")
            lines.append(f" neighbor {neighbor['peer_ip']} update-source {neighbor['local_ip']}")
        else:
            lines += _switch_neighbor_line(neighbor, syntax)
    lines += [" address-family ipv4 unicast"]
    for neighbor in switch["neighbors"]:
        lines += [f"  neighbor {neighbor['peer_ip']} activate"]
    lines += [" exit-address-family"]
    return "\n".join(lines) + "\n"
