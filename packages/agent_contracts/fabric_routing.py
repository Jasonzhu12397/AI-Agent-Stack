"""Reserved switch-fabric and independent Calico routing contracts."""

from __future__ import annotations

import ipaddress
import re
from typing import Any

UNDERLAY = ipaddress.ip_network("10.254.0.0/16")
LOOPBACKS = ipaddress.ip_network("10.255.0.0/16")


class FabricRoutingContractError(ValueError):
    pass


def _fail(code: str) -> None:
    raise FabricRoutingContractError(code)


def validate_fabric_topology(value: Any) -> dict[str, Any] | None:
    if value is None:
        return None
    if not isinstance(value, dict) or value.get("enabled") is not True:
        _fail("NETWORK_FABRIC_TOPOLOGY_INVALID")
    if value.get("underlay_cidr") != str(UNDERLAY):
        _fail("NETWORK_FABRIC_UNDERLAY_CIDR_RESERVED")
    if value.get("loopback_cidr") != str(LOOPBACKS):
        _fail("NETWORK_FABRIC_LOOPBACK_CIDR_RESERVED")
    raw_devices, raw_links = value.get("devices"), value.get("links")
    if not isinstance(raw_devices, list) or not raw_devices:
        _fail("NETWORK_FABRIC_TOPOLOGY_DEVICES_REQUIRED")
    if not isinstance(raw_links, list) or not raw_links:
        _fail("NETWORK_FABRIC_TOPOLOGY_LINKS_REQUIRED")
    devices: dict[str, dict[str, str]] = {}
    loopbacks: set[str] = set()
    for raw in raw_devices:
        if not isinstance(raw, dict):
            _fail("NETWORK_FABRIC_TOPOLOGY_DEVICE_INVALID")
        device_id, role = raw.get("id"), raw.get("role")
        if (
            not isinstance(device_id, str)
            or not device_id
            or role not in {"spine", "leaf", "border_leaf"}
        ):
            _fail("NETWORK_FABRIC_TOPOLOGY_DEVICE_INVALID")
        try:
            address = ipaddress.ip_interface(raw.get("loopback"))
        except (TypeError, ValueError):
            _fail("NETWORK_FABRIC_LOOPBACK_INVALID")
        if (
            not isinstance(address, ipaddress.IPv4Interface)
            or address.network.prefixlen != 32
            or address.ip not in LOOPBACKS
        ):
            _fail("NETWORK_FABRIC_LOOPBACK_OUTSIDE_RESERVED_RANGE")
        ip = str(address.ip)
        if device_id in devices:
            _fail("NETWORK_FABRIC_TOPOLOGY_DEVICE_ID_DUPLICATE")
        if ip in loopbacks:
            _fail("NETWORK_FABRIC_LOOPBACK_DUPLICATE")
        devices[device_id] = {"id": device_id, "role": role, "loopback": ip}
        loopbacks.add(ip)
    if not any(device["role"] == "spine" for device in devices.values()):
        _fail("NETWORK_FABRIC_SPINE_ROUTE_REFLECTOR_REQUIRED")
    if value.get("ibgp_mode", "spine_route_reflector") != "spine_route_reflector":
        _fail("NETWORK_FABRIC_IBGP_MODE_UNSUPPORTED")
    links, link_ids, used_nets, used_ips = [], set(), [], set()
    for raw in raw_links:
        if not isinstance(raw, dict):
            _fail("NETWORK_FABRIC_UNDERLAY_LINK_INVALID")
        link_id = raw.get("id")
        if not isinstance(link_id, str) or not link_id or link_id in link_ids:
            _fail("NETWORK_FABRIC_UNDERLAY_LINK_ID_INVALID")
        try:
            network = ipaddress.ip_network(raw.get("cidr"), strict=True)
        except (TypeError, ValueError):
            _fail("NETWORK_FABRIC_UNDERLAY_LINK_CIDR_INVALID")
        if (
            not isinstance(network, ipaddress.IPv4Network)
            or network.prefixlen != 31
            or not network.subnet_of(UNDERLAY)
        ):
            _fail("NETWORK_FABRIC_UNDERLAY_LINK_OUTSIDE_RESERVED_RANGE")
        endpoints = raw.get("endpoints")
        if not isinstance(endpoints, list) or len(endpoints) != 2:
            _fail("NETWORK_FABRIC_UNDERLAY_LINK_ENDPOINTS_INVALID")
        normalized, endpoint_devices = [], set()
        for endpoint in endpoints:
            if not isinstance(endpoint, dict):
                _fail("NETWORK_FABRIC_UNDERLAY_LINK_ENDPOINT_INVALID")
            device_id = endpoint.get("device_id")
            if (
                not isinstance(device_id, str)
                or device_id not in devices
                or device_id in endpoint_devices
            ):
                _fail("NETWORK_FABRIC_UNDERLAY_DEVICE_UNKNOWN")
            try:
                ip = ipaddress.IPv4Address(endpoint.get("ip"))
            except (TypeError, ValueError):
                _fail("NETWORK_FABRIC_UNDERLAY_ENDPOINT_IP_INVALID")
            if ip not in network or str(ip) != endpoint.get("ip"):
                _fail("NETWORK_FABRIC_UNDERLAY_ENDPOINT_OUTSIDE_LINK")
            if str(ip) in used_ips:
                _fail("NETWORK_FABRIC_UNDERLAY_ENDPOINT_DUPLICATE")
            endpoint_devices.add(device_id)
            used_ips.add(str(ip))
            interface = endpoint.get("interface")
            if (
                not isinstance(interface, str)
                or not re.fullmatch(r"[A-Za-z][A-Za-z0-9_.:/-]{0,63}", interface)
            ):
                _fail("NETWORK_FABRIC_UNDERLAY_INTERFACE_INVALID")
            normalized.append({"device_id": device_id, "ip": str(ip), "interface": interface})
        if len(endpoint_devices) != 2:
            _fail("NETWORK_FABRIC_UNDERLAY_LINK_ENDPOINTS_INVALID")
        if any(network.overlaps(other) for other in used_nets):
            _fail("NETWORK_FABRIC_UNDERLAY_LINK_OVERLAP")
        link_ids.add(link_id)
        used_nets.append(network)
        links.append({"id": link_id, "cidr": str(network), "endpoints": normalized})
    adjacency: dict[str, set[str]] = {device_id: set() for device_id in devices}
    for link in links:
        left, right = link["endpoints"]
        left_role = devices[left["device_id"]]["role"]
        right_role = devices[right["device_id"]]["role"]
        valid_pair = (
            left_role == "spine" and right_role in {"leaf", "border_leaf"}
        ) or (
            right_role == "spine" and left_role in {"leaf", "border_leaf"}
        )
        if not valid_pair:
            _fail("NETWORK_FABRIC_UNDERLAY_LINK_ROLE_INVALID")
        adjacency[left["device_id"]].add(right["device_id"])
        adjacency[right["device_id"]].add(left["device_id"])
    for device_id, device in devices.items():
        if device["role"] in {"leaf", "border_leaf"} and not any(
            devices[peer_id]["role"] == "spine" for peer_id in adjacency[device_id]
        ):
            _fail("NETWORK_FABRIC_SPINE_UNDERLAY_ADJACENCY_REQUIRED")
        if device["role"] == "spine" and not any(
            devices[peer_id]["role"] in {"leaf", "border_leaf"} for peer_id in adjacency[device_id]
        ):
            _fail("NETWORK_FABRIC_SPINE_UNDERLAY_ADJACENCY_REQUIRED")

    return {
        "enabled": True, "underlay_cidr": str(UNDERLAY), "loopback_cidr": str(LOOPBACKS),
        "ibgp_mode": "spine_route_reflector",
        "route_reflectors": sorted(k for k, v in devices.items() if v["role"] == "spine"),
        "devices": list(devices.values()), "links": links,
    }


def validate_calico_bgp(value: Any) -> dict[str, Any] | None:
    if value is None:
        return None
    if not isinstance(value, dict):
        _fail("NETWORK_FABRIC_CALICO_BGP_INVALID")
    asn, mode = value.get("local_asn"), value.get("mode")
    if isinstance(asn, bool) or not isinstance(asn, int) or not 1 <= asn <= 4294967295:
        _fail("NETWORK_FABRIC_CALICO_ASN_INVALID")
    if mode not in {"node_mesh", "route_reflector"}:
        _fail("NETWORK_FABRIC_CALICO_MODE_INVALID")
    expected, raw_nodes = value.get("expected_node_names"), value.get("nodes")
    if (not isinstance(expected, list) or not expected
        or any(not isinstance(name, str) or not name for name in expected)
        or len(expected) != len(set(expected))
        or not isinstance(raw_nodes, list) or not raw_nodes):
        _fail("NETWORK_FABRIC_CALICO_NODE_INVENTORY_REQUIRED")
    nodes, names, routers, transports = [], set(), set(), set()
    for raw in raw_nodes:
        if not isinstance(raw, dict):
            _fail("NETWORK_FABRIC_CALICO_NODE_INVALID")
        name, role = raw.get("name"), raw.get("role")
        if not isinstance(name, str) or not name or role not in {"control_plane", "worker"}:
            _fail("NETWORK_FABRIC_CALICO_NODE_INVALID")
        try:
            router = ipaddress.IPv4Address(raw.get("router_id"))
            transport = ipaddress.IPv4Address(raw.get("transport_ip"))
        except (TypeError, ValueError):
            _fail("NETWORK_FABRIC_CALICO_NODE_ADDRESS_INVALID")
        if (
            name in names
            or router in routers
            or transport in transports
            or router.is_unspecified
            or transport.is_unspecified
        ):
            _fail("NETWORK_FABRIC_CALICO_NODE_IDENTITY_DUPLICATE")
        names.add(name)
        routers.add(router)
        transports.add(transport)
        nodes.append({
            "name": name,
            "role": role,
            "router_id": str(router),
            "transport_ip": str(transport),
        })
    if names != set(expected):
        _fail("NETWORK_FABRIC_CALICO_NODE_COVERAGE_MISMATCH")
    reflectors = value.get("route_reflectors", [])
    if (not isinstance(reflectors, list)
        or any(not isinstance(name, str) or name not in names for name in reflectors)
        or len(reflectors) != len(set(reflectors))):
        _fail("NETWORK_FABRIC_CALICO_ROUTE_REFLECTOR_INVALID")
    if mode == "route_reflector":
        if not reflectors or not any(
            node["name"] in reflectors and node["role"] == "control_plane"
            for node in nodes
        ):
            _fail("NETWORK_FABRIC_CALICO_ROUTE_REFLECTOR_REQUIRED")
    elif reflectors:
        _fail("NETWORK_FABRIC_CALICO_ROUTE_REFLECTOR_UNEXPECTED")
    return {"enabled": True, "local_asn": asn, "mode": mode, "nodes": nodes,
            "expected_node_names": list(expected), "route_reflectors": list(reflectors),
            "session_class": "calico_ibgp"}


def validate_fabric_routing(spec: dict[str, Any]) -> dict[str, Any]:
    try:
        return {
            "fabric_topology": validate_fabric_topology(spec.get("fabric_topology")),
            "calico_bgp": validate_calico_bgp(spec.get("calico_bgp")),
        }
    except FabricRoutingContractError:
        raise
