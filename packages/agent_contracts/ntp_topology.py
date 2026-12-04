"""Worker NTP topology shared by the EPH renderer and Target Agent.

Workers must synchronize to an Ironic NTP endpoint on four distinct network
planes. Control-plane nodes sync to upstream NTP and serve these same networks.
The contract keeps the plane-to-endpoint mapping explicit instead of relying on
four unrelated comma-separated lists.
"""

from __future__ import annotations

import ipaddress
from collections.abc import Iterable
from typing import Any

PLANE_ORDER = (
    "k8s_init",
    "external_data",
    "rook_ceph_init",
    "rook_ceph_external",
)


class NtpTopologyError(ValueError):
    def __init__(self, code: str) -> None:
        super().__init__(code)
        self.code = code


def _source(value: Any, code: str) -> ipaddress.IPv4Address:
    try:
        address = ipaddress.ip_address(value)
    except (TypeError, ValueError) as exc:
        raise NtpTopologyError(code) from exc
    if not isinstance(address, ipaddress.IPv4Address):
        raise NtpTopologyError(code)
    if (
        address.is_unspecified
        or address.is_loopback
        or address.is_link_local
        or address.is_multicast
    ):
        raise NtpTopologyError(code)
    return address


def _network(value: Any, code: str) -> ipaddress.IPv4Network:
    try:
        network = ipaddress.ip_network(value, strict=True)
    except (TypeError, ValueError) as exc:
        raise NtpTopologyError(code) from exc
    if not isinstance(network, ipaddress.IPv4Network) or network.prefixlen < 8:
        raise NtpTopologyError(code)
    return network


def _entry(value: Any, plane: str) -> tuple[ipaddress.IPv4Address, ipaddress.IPv4Network]:
    if not isinstance(value, dict):
        raise NtpTopologyError("WORKER_NTP_PLANE_INVALID")
    network_value = value.get("network", value.get("cidr"))
    source_value = value.get("ironic_source", value.get("source"))
    network = _network(network_value, "WORKER_NTP_PLANE_NETWORK_INVALID")
    source = _source(source_value, "WORKER_NTP_PLANE_SOURCE_INVALID")
    if source not in network:
        raise NtpTopologyError("WORKER_NTP_PLANE_SOURCE_NOT_IN_NETWORK")
    if plane.startswith("rook_ceph_") and network.prefixlen < 8:
        raise NtpTopologyError("WORKER_NTP_PLANE_NETWORK_INVALID")
    return source, network


def plan_worker_ntp_planes(value: Any) -> dict[str, Any]:
    """Validate the four required worker NTP planes and return render data."""

    if not isinstance(value, dict):
        raise NtpTopologyError("WORKER_NTP_PLANES_INVALID")
    if set(value) != set(PLANE_ORDER):
        raise NtpTopologyError("WORKER_NTP_PLANES_REQUIRED")
    planes = []
    networks: list[ipaddress.IPv4Network] = []
    for plane in PLANE_ORDER:
        source, network = _entry(value.get(plane), plane)
        for other in networks:
            if network.overlaps(other):
                raise NtpTopologyError("WORKER_NTP_PLANE_NETWORK_OVERLAP")
        networks.append(network)
        planes.append({
            "plane": plane,
            "network": str(network),
            "ironic_source": str(source),
        })
    return {
        "planes": planes,
        "networks": [item["network"] for item in planes],
        "sources": [item["ironic_source"] for item in planes],
    }


def validate_worker_ntp_lists(
    sources: Iterable[str],
    networks: Iterable[str],
) -> dict[str, Any]:
    """Validate legacy four-source/four-network lists against the topology.

    The mapping is inferred: every network must own exactly one Ironic source,
    every source must belong to exactly one network, and the result is ordered
    by the canonical plane order.
    """

    normalized_sources = [
        str(_source(value, "WORKER_NTP_SOURCE_INVALID")) for value in sources
    ]
    normalized_networks = [
        _network(value, "WORKER_NTP_NETWORK_INVALID") for value in networks
    ]
    if len(normalized_sources) != len(PLANE_ORDER) or len(normalized_networks) != len(
        PLANE_ORDER
    ):
        raise NtpTopologyError("WORKER_NTP_FOUR_PLANES_REQUIRED")
    if len(set(normalized_sources)) != len(normalized_sources):
        raise NtpTopologyError("WORKER_NTP_SOURCE_DUPLICATE")
    if len(set(normalized_networks)) != len(normalized_networks):
        raise NtpTopologyError("WORKER_NTP_NETWORK_DUPLICATE")
    for index, network in enumerate(normalized_networks):
        for other in normalized_networks[index + 1:]:
            if network.overlaps(other):
                raise NtpTopologyError("WORKER_NTP_NETWORK_OVERLAP")
    matches = []
    for network in normalized_networks:
        owned = [
            source
            for source in normalized_sources
            if ipaddress.ip_address(source) in network
        ]
        if len(owned) != 1:
            raise NtpTopologyError("WORKER_NTP_SOURCE_NETWORK_MAPPING_INVALID")
        matches.append(owned[0])
    return {
        "planes": [
            {
                "plane": plane,
                "network": str(network),
                "ironic_source": source,
            }
            for plane, network, source in zip(
                PLANE_ORDER,
                normalized_networks,
                matches,
                strict=True,
            )
        ],
        "networks": [str(network) for network in normalized_networks],
        "sources": matches,
    }
