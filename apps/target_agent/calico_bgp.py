"""Calico BGP domain manifest rendering for the Target Agent."""

from __future__ import annotations

from typing import Any


CALICO_API_VERSION = "projectcalico.org/v3"
ROLE_LABEL = "ai-agent-stack.io/calico-role"
MANAGED_LABEL = "ai-agent-stack.io/managed-by"


def render_calico_bgp_manifests(plan: dict[str, Any]) -> list[dict[str, Any]]:
    """Render explicit Calico node addresses and the selected iBGP topology."""
    config = plan.get("calico_bgp")
    if not config or not config.get("enabled"):
        return []

    mode = config["mode"]
    reflectors = set(config.get("route_reflectors", []))
    nodes = config["nodes"]
    documents: list[dict[str, Any]] = [
        {
            "apiVersion": CALICO_API_VERSION,
            "kind": "BGPConfiguration",
            "metadata": {"name": "default", "labels": {MANAGED_LABEL: "ai-agent-stack"}},
            "spec": {
                "asNumber": config["local_asn"],
                "nodeToNodeMeshEnabled": mode == "node_mesh",
            },
        }
    ]

    cluster_id = None
    if mode == "route_reflector":
        cluster_id = next(
            node["router_id"] for node in nodes if node["name"] in reflectors
        )

    for node in nodes:
        is_reflector = node["name"] in reflectors
        bgp_spec: dict[str, Any] = {"ipv4Address": f'{node["transport_ip"]}/32'}
        if is_reflector:
            bgp_spec["routeReflectorClusterID"] = cluster_id
        documents.append({
            "apiVersion": CALICO_API_VERSION,
            "kind": "Node",
            "metadata": {
                "name": node["name"],
                "labels": {
                    ROLE_LABEL: "route-reflector" if is_reflector else node["role"],
                    MANAGED_LABEL: "ai-agent-stack",
                },
            },
            "spec": {"bgp": bgp_spec},
        })

    if mode == "route_reflector":
        reflector_selector = f"{ROLE_LABEL} == 'route-reflector'"
        documents.extend([
            {
                "apiVersion": CALICO_API_VERSION,
                "kind": "BGPPeer",
                "metadata": {
                    "name": "ai-agent-stack-calico-rr-clients",
                    "labels": {MANAGED_LABEL: "ai-agent-stack"},
                },
                "spec": {
                    "nodeSelector": f"{ROLE_LABEL} != 'route-reflector'",
                    "peerSelector": reflector_selector,
                    "asNumber": config["local_asn"],
                },
            },
            {
                "apiVersion": CALICO_API_VERSION,
                "kind": "BGPPeer",
                "metadata": {
                    "name": "ai-agent-stack-calico-rr-mesh",
                    "labels": {MANAGED_LABEL: "ai-agent-stack"},
                },
                "spec": {
                    "nodeSelector": reflector_selector,
                    "peerSelector": reflector_selector,
                    "asNumber": config["local_asn"],
                },
            },
        ])
    return documents
