"""Customer PE to Border Leaf BGP contract and FRR configuration renderer.

Customer-facing eBGP is deliberately separate from Kubernetes/MetalLB BGP.
Only a managed Border Leaf may be a deployment target for these sessions.
"""

from __future__ import annotations

import ipaddress
import re
from typing import Any

_NAME = re.compile(r"^[a-z0-9](?:[-a-z0-9]*[a-z0-9])?$")
_POLICY = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.:-]{0,62}$")


class CustomerPeeringError(ValueError):
    """Invalid customer-edge peering intent."""


def _asn(value: Any, field: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or not 1 <= value <= 4294967295:
        raise CustomerPeeringError(f"{field}_INVALID")
    if value == 23456:
        raise CustomerPeeringError(f"{field}_AS_TRANS_RESERVED")
    return value


def _ip(value: Any, field: str) -> str:
    if not isinstance(value, str):
        raise CustomerPeeringError(f"{field}_INVALID")
    try:
        address = ipaddress.ip_address(value)
    except ValueError as exc:
        raise CustomerPeeringError(f"{field}_INVALID") from exc
    if address.is_unspecified or address.is_multicast or address.is_loopback:
        raise CustomerPeeringError(f"{field}_INVALID")
    return str(address)


def _name(value: Any, field: str) -> str:
    if not isinstance(value, str) or len(value) > 63 or not _NAME.fullmatch(value):
        raise CustomerPeeringError(f"{field}_INVALID")
    return value


def _policy(value: Any, field: str) -> str:
    if not isinstance(value, str) or not _POLICY.fullmatch(value):
        raise CustomerPeeringError(f"{field}_REQUIRED_OR_INVALID")
    return value


def validate_customer_edge(
    spec: Any, managed_switches: dict[str, dict[str, Any]]
) -> dict[str, Any]:
    """Normalize customer PE sessions and enforce Border Leaf-only ownership.

    Expected shape:
      {"border_leaf_id": "bl-01", "local_asn": 65010,
       "router_id": "192.0.2.1", "vrf": "customer-a",
       "peers": [{"name": ..., "peer_ip": ..., "local_ip": ...,
                  "peer_asn": ..., "import_policy": ..., "export_policy": ...,
                  "max_prefix": 1000, "address_families": ["ipv4"]}]}
    """
    if not isinstance(spec, dict):
        raise CustomerPeeringError("CUSTOMER_EDGE_SPEC_INVALID")
    border_leaf_id = _name(spec.get("border_leaf_id"), "CUSTOMER_EDGE_BORDER_LEAF_ID")
    switch = managed_switches.get(border_leaf_id)
    if not isinstance(switch, dict) or switch.get("role") != "border_leaf":
        raise CustomerPeeringError("CUSTOMER_EDGE_TARGET_MUST_BE_BORDER_LEAF")

    local_asn = _asn(spec.get("local_asn"), "CUSTOMER_EDGE_LOCAL_ASN")
    router_id = _ip(spec.get("router_id"), "CUSTOMER_EDGE_ROUTER_ID")
    if ipaddress.ip_address(router_id).version != 4:
        raise CustomerPeeringError("CUSTOMER_EDGE_ROUTER_ID_MUST_BE_IPV4")
    vrf = _name(spec.get("vrf"), "CUSTOMER_EDGE_VRF")
    peers_value = spec.get("peers")
    if not isinstance(peers_value, list) or not peers_value:
        raise CustomerPeeringError("CUSTOMER_EDGE_PEERS_REQUIRED")

    peers: list[dict[str, Any]] = []
    names: set[str] = set()
    endpoints: set[tuple[str, str]] = set()
    for item in peers_value:
        if not isinstance(item, dict):
            raise CustomerPeeringError("CUSTOMER_EDGE_PEER_INVALID")
        name = _name(item.get("name"), "CUSTOMER_EDGE_PEER_NAME")
        if name in names:
            raise CustomerPeeringError("CUSTOMER_EDGE_PEER_NAME_DUPLICATE")
        names.add(name)
        local_ip = _ip(item.get("local_ip"), "CUSTOMER_EDGE_LOCAL_IP")
        peer_ip = _ip(item.get("peer_ip"), "CUSTOMER_EDGE_PEER_IP")
        if ipaddress.ip_address(local_ip).version != ipaddress.ip_address(peer_ip).version:
            raise CustomerPeeringError("CUSTOMER_EDGE_ADDRESS_FAMILY_MISMATCH")
        if local_ip == peer_ip:
            raise CustomerPeeringError("CUSTOMER_EDGE_ENDPOINTS_IDENTICAL")
        peer_asn = _asn(item.get("peer_asn"), "CUSTOMER_EDGE_PEER_ASN")
        if peer_asn == local_asn:
            raise CustomerPeeringError("CUSTOMER_EDGE_EBGP_ASN_MUST_DIFFER")
        endpoint = (vrf, peer_ip)
        if endpoint in endpoints:
            raise CustomerPeeringError("CUSTOMER_EDGE_PEER_ENDPOINT_DUPLICATE")
        endpoints.add(endpoint)
        families = item.get("address_families", ["ipv4"])
        if not isinstance(families, list) or not families or any(
            family not in ("ipv4", "ipv6") for family in families
        ):
            raise CustomerPeeringError("CUSTOMER_EDGE_ADDRESS_FAMILIES_INVALID")
        if ("ipv4" in families) != (ipaddress.ip_address(peer_ip).version == 4):
            raise CustomerPeeringError("CUSTOMER_EDGE_PEER_ADDRESS_FAMILY_INVALID")
        maximum = item.get("max_prefix")
        if (
            isinstance(maximum, bool)
            or not isinstance(maximum, int)
            or not 1 <= maximum <= 10000000
        ):
            raise CustomerPeeringError("CUSTOMER_EDGE_MAX_PREFIX_REQUIRED")
        peers.append({
            "name": name,
            "local_ip": local_ip,
            "peer_ip": peer_ip,
            "peer_asn": peer_asn,
            "import_policy": _policy(item.get("import_policy"), "CUSTOMER_EDGE_IMPORT_POLICY"),
            "export_policy": _policy(item.get("export_policy"), "CUSTOMER_EDGE_EXPORT_POLICY"),
            "max_prefix": maximum,
            "address_families": list(dict.fromkeys(families)),
            "bfd": item.get("bfd", False) is True,
        })
    return {
        "session_class": "customer_edge",
        "target_switch_id": border_leaf_id,
        "target_role": "border_leaf",
        "local_asn": local_asn,
        "router_id": router_id,
        "vrf": vrf,
        "peers": peers,
    }


def render_customer_edge_frr(plan: dict[str, Any]) -> str:
    """Render a fail-closed FRR-style config for one Border Leaf only."""
    if plan.get("session_class") != "customer_edge" or plan.get("target_role") != "border_leaf":
        raise CustomerPeeringError("CUSTOMER_EDGE_RENDER_TARGET_MUST_BE_BORDER_LEAF")
    lines = [
        f"router bgp {plan['local_asn']} vrf {plan['vrf']}",
        f" bgp router-id {plan['router_id']}",
    ]
    for peer in plan["peers"]:
        address = peer["peer_ip"]
        lines.extend([
            f" neighbor {address} remote-as {peer['peer_asn']}",
            f" neighbor {address} description {peer['name']}",
            f" neighbor {address} update-source {peer['local_ip']}",
            f" neighbor {address} maximum-prefix {peer['max_prefix']}",
            f" neighbor {address} route-map {peer['import_policy']} in",
            f" neighbor {address} route-map {peer['export_policy']} out",
        ])
        if peer["bfd"]:
            lines.append(f" neighbor {address} bfd")
    families = sorted({family for peer in plan["peers"] for family in peer["address_families"]})
    for family in families:
        afi = "ipv4 unicast" if family == "ipv4" else "ipv6 unicast"
        lines.append(f" address-family {afi}")
        for peer in plan["peers"]:
            if family in peer["address_families"]:
                lines.append(f"  neighbor {peer['peer_ip']} activate")
        lines.append(" exit-address-family")
    return "\n".join(lines) + "\n"
