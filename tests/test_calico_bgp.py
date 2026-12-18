from apps.target_agent.calico_bgp import render_calico_bgp_manifests
from packages.agent_contracts.network_fabric import plan_network_fabric
from tests.test_network_fabric import fabric_payload


def _payload(mode="node_mesh"):
    payload = fabric_payload()
    payload["spec"]["calico_bgp"] = {
        "local_asn": 64512,
        "mode": mode,
        "expected_node_names": ["control-1", "worker-1", "worker-2"],
        "nodes": [
            {
                "name": "control-1", "role": "control_plane",
                "router_id": "192.0.2.101", "transport_ip": "172.20.0.1",
            },
            {
                "name": "worker-1", "role": "worker",
                "router_id": "192.0.2.102", "transport_ip": "172.20.0.2",
            },
            {
                "name": "worker-2", "role": "worker",
                "router_id": "192.0.2.103", "transport_ip": "172.20.0.3",
            },
        ],
    }
    if mode == "route_reflector":
        payload["spec"]["calico_bgp"]["route_reflectors"] = ["control-1"]
    return payload


def test_calico_mesh_renders_all_cluster_nodes_and_separate_asn():
    plan = plan_network_fabric(_payload())
    documents = render_calico_bgp_manifests(plan)
    config = next(item for item in documents if item["kind"] == "BGPConfiguration")
    nodes = [item for item in documents if item["kind"] == "Node"]
    assert config["spec"]["asNumber"] == 64512
    assert config["spec"]["nodeToNodeMeshEnabled"] is True
    assert {item["metadata"]["name"] for item in nodes} == {
        "control-1", "worker-1", "worker-2"
    }
    assert all(item["spec"]["bgp"]["ipv4Address"].endswith("/32") for item in nodes)
    assert not [item for item in documents if item["kind"] == "BGPPeer"]


def test_calico_route_reflector_renders_client_and_rr_peer_domains():
    plan = plan_network_fabric(_payload("route_reflector"))
    documents = render_calico_bgp_manifests(plan)
    config = next(item for item in documents if item["kind"] == "BGPConfiguration")
    peers = [item for item in documents if item["kind"] == "BGPPeer"]
    rr_node = next(
        item for item in documents
        if item["kind"] == "Node" and item["metadata"]["name"] == "control-1"
    )
    assert config["spec"]["nodeToNodeMeshEnabled"] is False
    assert rr_node["spec"]["bgp"]["routeReflectorClusterID"] == "192.0.2.101"
    assert {item["metadata"]["name"] for item in peers} == {
        "ai-agent-stack-calico-rr-clients", "ai-agent-stack-calico-rr-mesh"
    }
    assert all(item["spec"]["asNumber"] == 64512 for item in peers)
    assert all("nodeSelector" in item["spec"] and "peerSelector" in item["spec"] for item in peers)


def test_calico_renderer_is_empty_when_calico_domain_is_not_configured():
    plan = plan_network_fabric(fabric_payload())
    assert render_calico_bgp_manifests(plan) == []
