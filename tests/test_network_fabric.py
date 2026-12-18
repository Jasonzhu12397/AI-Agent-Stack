import json

import pytest

from apps.target_agent import network_fabric as fabric_installer
from apps.target_agent.network_fabric import (
    NetworkFabricInstallError,
    execute_network_fabric,
)
from packages.agent_contracts.customer_peering import render_customer_edge_frr
from packages.agent_contracts.network_fabric import (
    NetworkFabricError,
    plan_network_fabric,
    render_network_fabric_manifests,
    render_switch_bgp_config,
)


@pytest.fixture(autouse=True)
def offline_bgp_preflight(monkeypatch):
    """Unit tests must never open a real socket to 10.10.10.1:179."""

    monkeypatch.setattr(
        fabric_installer,
        "_probe_bgp_peer",
        lambda address, timeout: address == "10.10.10.1",
    )


def fabric_payload():
    return {
        "apiVersion": "infrastructure.ai/v1",
        "kind": "NetworkFabric",
        "spec": {
            "addons": {
                "metallb": {"enabled": True, "mode": "bgp", "version": "v0.14.9"},
                "frr_k8s": {"enabled": True, "version": "v0.0.21"},
                "ingress": {"enabled": True, "controller": "ingress-nginx", "version": "v1.12.1"},
            },
            "routing": {
                "bgp": {
                    "local_asn": 65010,
                    "router_id": "10.10.10.11",
                    "peers": [
                        {
                            "name": "dc-gateway-external",
                            "node_name": "worker-1",
                            "local_ip": "10.10.10.11",
                            "peer_ip": "10.10.10.1",
                            "peer_asn": 65000,
                            "plane": "external_data",
                            "vrf": "vrf-external",
                            "bfd": {"enabled": True},
                        },
                    ],
                }
            },
            "switch_bgp": {
                "local_asn": 65000,
                "router_id": "10.10.10.1",
                "vendor": "sonic",
                "neighbors": [
                    {
                        "name": "dc-gateway-external",
                        "local_ip": "10.10.10.1",
                        "peer_ip": "10.10.10.11",
                        "peer_asn": 65010,
                        "plane": "external_data",
                    },
                ],
            },
            "planes": {
                "external_data": {
                    "enabled": True,
                    "interface": "bond-data",
                    "cidr": "10.10.10.0/24",
                    "vrf": "vrf-external",
                    "service_pool": "10.10.20.0/24",
                    "advertise": True,
                    "auto_assign": True,
                },
                "ovs_dpdk": {
                    "enabled": True,
                    "interface": "bond-dpdk",
                    "service_interface": "bond-data",
                    "cidr": "10.20.10.0/24",
                    "vrf": "vrf-dpdk",
                    "advertise": False,
                },
                "roce_v2": {
                    "enabled": True,
                    "interface": "bond-roce",
                    "cidr": "10.30.10.0/24",
                    "vrf": "vrf-roce",
                    "advertise": False,
                },
            },
            "services": {
                "kubernetes_api": {"endpoint": "control_plane_vip", "managed_by": "external_ha"},
                "registry": {
                    "endpoint": "registry_vip",
                    "exposure": "internal_and_optional_external",
                },
                "cnf": {"exposure": "metallb", "ingress": True},
            },
        },
    }


def mutate(path, value):
    payload = fabric_payload()
    cursor = payload["spec"]
    for key in path[:-1]:
        cursor = cursor[key]
    cursor[path[-1]] = value
    return payload


def test_network_fabric_plans_two_sided_bgp_and_pools():
    plan = plan_network_fabric(fabric_payload())
    assert plan["routing"]["local_asn"] == 65010
    assert plan["switch_bgp"]["local_asn"] == 65000
    assert plan["planes"]["ovs_dpdk"]["interface"] == "bond-dpdk"
    assert plan["planes"]["ovs_dpdk"]["service_interface"] == "bond-data"
    documents = render_network_fabric_manifests(plan)
    kinds = [item["kind"] for item in documents]
    assert kinds.count("IPAddressPool") == 1
    assert kinds.count("BFDProfile") == 1
    assert kinds.count("BGPPeer") == 1
    assert kinds.count("BGPAdvertisement") == 1
    assert "FRRConfiguration" not in kinds
    pool = next(item for item in documents if item["kind"] == "IPAddressPool")
    assert pool["spec"]["addresses"] == ["10.10.20.0/24"]
    assert pool["spec"]["autoAssign"] is True
    peer = next(item for item in documents if item["kind"] == "BGPPeer")
    assert peer["apiVersion"] == "metallb.io/v1beta2"
    assert peer["metadata"]["name"] == "dc-gateway-business"
    assert peer["spec"]["peerAddress"] == "10.10.10.1"
    assert peer["spec"]["sourceAddress"] == "10.10.10.11"
    assert peer["spec"]["routerID"] == "10.10.10.11"
    assert peer["spec"]["bfdProfile"] == "dc-gateway-business-bfd"
    assert peer["spec"]["nodeSelectors"][0]["matchLabels"]["kubernetes.io/hostname"] == "worker-1"
    advertisement = next(item for item in documents if item["kind"] == "BGPAdvertisement")
    assert advertisement["spec"]["ipAddressPools"] == ["external-data-vip"]
    assert advertisement["spec"]["peers"] == ["dc-gateway-business"]



def test_network_fabric_allows_multiple_node_scoped_business_peers():
    payload = fabric_payload()
    payload["spec"]["routing"]["bgp"]["peers"].append({
        "name": "dc-gateway-worker-2",
        "node_name": "worker-2",
        "local_ip": "10.10.10.12",
        "peer_ip": "10.10.10.1",
        "peer_asn": 65000,
        "plane": "external_data",
        "bfd": {"enabled": True},
    })
    payload["spec"]["switch_bgp"]["neighbors"].append({
        "name": "dc-gateway-worker-2",
        "local_ip": "10.10.10.1",
        "peer_ip": "10.10.10.12",
        "peer_asn": 65010,
        "plane": "external_data",
    })
    plan = plan_network_fabric(payload)
    peers = [item for item in render_network_fabric_manifests(plan) if item["kind"] == "BGPPeer"]
    assert len(peers) == 2
    selectors = {
        item["metadata"]["name"]: item["spec"]["nodeSelectors"][0]["matchLabels"][
            "kubernetes.io/hostname"
        ]
        for item in peers
    }
    assert selectors == {
        "dc-gateway-external": "worker-1",
        "dc-gateway-worker-2": "worker-2",
    }
    router_ids = {
        item["metadata"]["name"]: item["spec"]["routerID"] for item in peers
    }
    assert router_ids == {
        "dc-gateway-external": "10.10.10.11",
        "dc-gateway-worker-2": "10.10.10.12",
    }


def test_network_fabric_allows_redundant_gateways_on_same_node():
    payload = fabric_payload()
    payload["spec"]["routing"]["bgp"]["peers"].append({
        "name": "dc-gateway-secondary",
        "node_name": "worker-1",
        "local_ip": "10.10.10.11",
        "peer_ip": "10.10.10.2",
        "peer_asn": 65000,
        "plane": "external_data",
        "bfd": {"enabled": True},
    })
    payload["spec"]["switch_bgp"]["neighbors"].append({
        "name": "dc-gateway-secondary",
        "local_ip": "10.10.10.2",
        "peer_ip": "10.10.10.11",
        "peer_asn": 65010,
        "plane": "external_data",
    })
    plan = plan_network_fabric(payload)
    peers = [item for item in render_network_fabric_manifests(plan) if item["kind"] == "BGPPeer"]
    assert len(peers) == 2
    assert {item["spec"]["routerID"] for item in peers} == {"10.10.10.11"}


def test_network_fabric_rejects_duplicate_node_peer_endpoint():
    payload = fabric_payload()
    payload["spec"]["routing"]["bgp"]["peers"].append({
        "name": "dc-gateway-worker-1-duplicate",
        "node_name": "worker-1",
        "local_ip": "10.10.10.11",
        "peer_ip": "10.10.10.1",
        "peer_asn": 65000,
        "plane": "external_data",
    })
    payload["spec"]["switch_bgp"]["neighbors"].append({
        "name": "dc-gateway-worker-1-duplicate",
        "local_ip": "10.10.10.1",
        "peer_ip": "10.10.10.11",
        "peer_asn": 65010,
        "plane": "external_data",
    })
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert error.value.code == "NETWORK_FABRIC_BGP_PEER_NODE_ENDPOINT_DUPLICATE"


def test_network_fabric_allows_dpdk_service_interface_to_share_business_data_nic():
    payload = fabric_payload()
    plan = plan_network_fabric(payload)
    assert plan["planes"]["external_data"]["interface"] == "bond-data"
    assert plan["planes"]["ovs_dpdk"]["interface"] == "bond-dpdk"
    assert plan["planes"]["ovs_dpdk"]["service_interface"] == "bond-data"


def test_network_fabric_rejects_dpdk_service_interface_on_roce_nic():
    payload = fabric_payload()
    payload["spec"]["planes"]["ovs_dpdk"]["service_interface"] = "bond-roce"
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert error.value.code == "NETWORK_FABRIC_DPDK_SERVICE_INTERFACE_SHARES_DATA_NIC"


def test_network_fabric_rejects_duplicate_data_plane_interfaces():
    payload = fabric_payload()
    payload["spec"]["planes"]["roce_v2"]["interface"] = "bond-data"
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert error.value.code.startswith("NETWORK_FABRIC_PLANE_INTERFACE_DUPLICATED")


def test_network_fabric_can_disable_dpdk_and_roce_for_ordinary_ovs():
    payload = fabric_payload()
    payload["spec"]["planes"]["ovs_dpdk"]["enabled"] = False
    payload["spec"]["planes"]["roce_v2"]["enabled"] = False
    payload["spec"]["routing"]["bgp"]["peers"] = payload["spec"]["routing"]["bgp"]["peers"][:1]
    payload["spec"]["switch_bgp"]["neighbors"] = payload["spec"]["switch_bgp"]["neighbors"][:1]
    plan = plan_network_fabric(payload)
    assert plan["planes"]["external_data"]["enabled"] is True
    assert plan["planes"]["ovs_dpdk"]["enabled"] is False
    assert plan["planes"]["roce_v2"]["enabled"] is False


def test_network_fabric_rejects_switch_asn_mismatch():
    payload = fabric_payload()
    payload["spec"]["switch_bgp"]["neighbors"][0]["peer_asn"] = 65011
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert error.value.code == "NETWORK_FABRIC_BGP_PEER_DC-GATEWAY-EXTERNAL_K8S_ASN_MISMATCH"


def test_network_fabric_rejects_switch_peer_ip_mismatch():
    payload = fabric_payload()
    payload["spec"]["switch_bgp"]["neighbors"][0]["local_ip"] = "10.10.0.2"
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert (
        error.value.code == "NETWORK_FABRIC_BGP_PEER_DC-GATEWAY-EXTERNAL_SWITCH_LOCAL_IP_MISMATCH"
    )


def test_network_fabric_rejects_dpdk_vfio_for_bgp():
    payload = fabric_payload()
    del payload["spec"]["planes"]["ovs_dpdk"]["service_interface"]
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert error.value.code == "NETWORK_FABRIC_DPDK_SERVICE_INTERFACE_REQUIRED"


def test_network_fabric_rejects_dpdk_load_balancer_pool():
    payload = fabric_payload()
    payload["spec"]["planes"]["ovs_dpdk"]["service_pool"] = "10.20.20.0/24"
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert error.value.code == "NETWORK_FABRIC_METALLB_POOL_REQUIRES_BOND_DATA"


def test_network_fabric_rejects_bgp_peer_on_dpdk_plane():
    payload = fabric_payload()
    payload["spec"]["routing"]["bgp"]["peers"][0]["plane"] = "ovs_dpdk"
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert error.value.code == "NETWORK_FABRIC_METALLB_BGP_REQUIRES_BOND_DATA"


def test_network_fabric_can_disable_automatic_load_balancer_ip_assignment():
    payload = fabric_payload()
    payload["spec"]["planes"]["external_data"]["auto_assign"] = False
    plan = plan_network_fabric(payload)
    pool = next(
        item for item in render_network_fabric_manifests(plan)
        if item["kind"] == "IPAddressPool"
    )
    assert pool["spec"]["autoAssign"] is False


def test_network_fabric_rejects_roce_vip_advertisement():
    payload = fabric_payload()
    payload["spec"]["planes"]["roce_v2"]["advertise"] = True
    payload["spec"]["planes"]["roce_v2"]["service_pool"] = "10.30.20.0/24"
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert error.value.code == "NETWORK_FABRIC_ROCE_SERVICE_ADVERTISEMENT_FORBIDDEN"


def test_network_fabric_rejects_api_vip_on_metallb():
    payload = fabric_payload()
    payload["spec"]["services"]["kubernetes_api"]["managed_by"] = "metallb"
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert error.value.code == "NETWORK_FABRIC_API_VIP_MUST_NOT_USE_METALLB"



def test_network_fabric_renders_switch_config_for_adapters():
    plan = plan_network_fabric(fabric_payload())
    sonic = render_switch_bgp_config(plan, "sonic")
    assert "router bgp 65000" in sonic
    assert "neighbor 10.10.10.11 remote-as 65010" in sonic
    ios = render_switch_bgp_config(plan, "cisco_ios")
    assert "address-family ipv4 unicast" in ios
    with pytest.raises(NetworkFabricError):
        render_switch_bgp_config(plan, "unknown-vendor")


class FakeRunner:
    def __init__(
        self, advertise_vip=True, external_traffic_policy="Cluster",
        local_endpoints=True, bfd_state="Up"
    ):
        self.commands = []
        self.installed = True
        self.advertise_vip = advertise_vip
        self.external_traffic_policy = external_traffic_policy
        self.local_endpoints = local_endpoints
        self.bfd_state = bfd_state

    def __call__(self, argv, timeout=30, max_output_bytes=262144):
        self.commands.append(argv)
        if argv[:2] == ["get", "crd"]:
            return {"available": True, "returncode": 0 if self.installed else 1, "stdout": ""}
        if argv[0] == "rollout":
            return {"available": True, "returncode": 0, "stdout": ""}
        if argv[0] == "apply":
            return {"available": True, "returncode": 0, "stdout": ""}
        if argv[:3] == ["get", "pods", "--namespace"]:
            return {"available": True, "returncode": 0, "stdout": "frr-0"}
        if argv[0] == "exec":
            return {
                "available": True,
                "returncode": 0,
                "stdout": json.dumps(
                    {
                        "ipv4Unicast": {
                            "peers": {
                                "10.10.10.1": {"state": "Established", "remoteAs": 65000},
                            }
                        }
                    }
                ),
            }
        if argv[:2] == ["get", "services"]:
            return {
                "available": True,
                "returncode": 0,
                "stdout": json.dumps({"items": [{
                    "metadata": {"namespace": "apps", "name": "demo"},
                    "spec": {"type": "LoadBalancer", "loadBalancerIP": None,
                             "externalTrafficPolicy": "Local"},
                    "status": {"loadBalancer": {"ingress": [{"ip": "10.10.20.10"}]}},
                }, {
                    "metadata": {"namespace": "apps", "name": "pending"},
                    "spec": {"type": "LoadBalancer", "loadBalancerIP": None},
                    "status": {"loadBalancer": {"ingress": []}},
                }]}),
            }
        if argv[:2] == ["get", "bgppeers.metallb.io"]:
            return {
                "available": True,
                "returncode": 0,
                "stdout": json.dumps({"items": [{
                    "metadata": {"name": "dc-gateway-business"},
                    "spec": {
                        "myASN": 65010,
                        "peerAddress": "10.10.10.1",
                        "sourceAddress": "10.10.10.11",
                        "routerID": "10.10.10.11",
                        "peerASN": 65000,
                        "nodeSelectors": [{
                            "matchLabels": {"kubernetes.io/hostname": "worker-1"}
                        }],
                    },
                }]}),
            }
        if argv[:2] == ["get", "bfdprofiles.metallb.io"]:
            return {
                "available": True,
                "returncode": 0,
                "stdout": json.dumps({
                    "items": [{
                        "metadata": {"name": "dc-gateway-business-bfd"},
                        "spec": {
                            "transmitInterval": 300,
                            "receiveInterval": 300,
                            "detectMultiplier": 3,
                        },
                    }]
                }),
            }
        if argv[:2] == ["get", "bgpsessionstates.frrk8s.metallb.io"]:
            return {
                "available": True,
                "returncode": 0,
                "stdout": json.dumps({"items": [{
                    "status": {"peer": "10.10.10.1", "bgpStatus": "Established",
                               "bfdStatus": self.bfd_state, "node": "worker-1"},
                }]}),
            }
        if argv[:2] == ["get", "endpointslices.discovery.k8s.io"]:
            items = []
            if self.local_endpoints:
                items.append({
                    "metadata": {
                        "namespace": "apps",
                        "labels": {"kubernetes.io/service-name": "demo"},
                    },
                    "endpoints": [{
                        "nodeName": "worker-1",
                        "conditions": {"ready": True},
                    }],
                })
            return {"available": True, "returncode": 0, "stdout": json.dumps({"items": items})}
        if argv[:2] == ["get", "frrnodestates.frrk8s.metallb.io"]:
            running_config = "router bgp 65010\\n"
            if self.advertise_vip:
                running_config += " network 10.10.20.10/32"
            return {
                "available": True,
                "returncode": 0,
                "stdout": json.dumps({"items": [{
                    "metadata": {"name": "worker-1"},
                    "status": {
                        "lastConversionResult": "success",
                        "lastReloadResult": "success",
                        "runningConfig": running_config,
                    },
                }]}),
            }
        if argv[:2] == ["get", "ipaddresspools.metallb.io"]:
            return {
                "available": True,
                "returncode": 0,
                "stdout": json.dumps({"items": [{
                    "metadata": {"name": "external-data-vip"},
                    "spec": {"addresses": ["10.10.20.0/24"], "autoAssign": True},
                }]}),
            }
        if argv[:2] == ["get", "bgpadvertisements.metallb.io"]:
            return {
                "available": True,
                "returncode": 0,
                "stdout": json.dumps({"items": [{
                    "metadata": {"name": "external-data-bgp"},
                    "spec": {
                        "ipAddressPools": ["external-data-vip"],
                        "peers": ["dc-gateway-business"],
                    },
                }]}),
            }
        if argv[:2] == ["get", "frrconfigurations.frrk8s.metallb.io"]:
            return {
                "available": True,
                "returncode": 0,
                "stdout": json.dumps({"items": [{"metadata": {"name": "metallb-worker-1"}}]}),
            }
        return {"available": True, "returncode": 0, "stdout": ""}


def test_executor_reads_back_live_bgp_sessions():
    evidence = execute_network_fabric(
        fabric_payload(), runner=FakeRunner(), change_approval_id="CHG-001"
    )
    assert evidence["bgp_verified"] is True
    assert evidence["network_fabric_addon_ready"] is True
    assert evidence["network_fabric_deployment_gate_ready"] is True
    assert evidence["bgp_missing_peers"] == []
    assert evidence["network_fabric_load_balancer_services"][0]["assigned_addresses"] == [
        "10.10.20.10"
    ]
    assert evidence["network_fabric_bgp_peers"][0]["name"] == "dc-gateway-business"
    assert evidence["network_fabric_bgp_peers"][0]["router_id"] == "10.10.10.11"
    assert evidence["network_fabric_bfd_profiles"] == ["dc-gateway-business-bfd"]
    assert evidence["network_fabric_missing_bgp_peer_resources"] == []
    assert evidence["network_fabric_missing_bfd_profiles"] == []
    assert evidence["network_fabric_missing_bfd_sessions"] == []
    assert evidence["network_fabric_load_balancer_pending_services"] == ["apps/pending"]
    assert evidence["network_fabric_load_balancer_services"][0]["advertised"] is True
    assert evidence["network_fabric_unadvertised_load_balancer_services"] == []
    assert "router bgp 65000" in evidence["switch_bgp_config"]["text"]


def test_executor_fails_when_offline_bundle_missing(tmp_path):
    runner = FakeRunner()
    runner.installed = False
    with pytest.raises(NetworkFabricInstallError) as error:
        execute_network_fabric(
            fabric_payload(),
            runner=runner,
            change_approval_id="CHG-001",
            environ={"NETWORK_FABRIC_MANIFEST_DIR": str(tmp_path)},
        )
    assert error.value.code == "NETWORK_FABRIC_ADDON_MANIFESTS_MISSING"


def test_executor_keeps_gate_closed_until_load_balancer_vip_is_in_frr_config():
    runner = FakeRunner(advertise_vip=False)
    evidence = execute_network_fabric(
        fabric_payload(),
        mode="execute",
        deployment_id="deployment-1",
        approval="approved",
        runner=runner,
    )
    assert evidence["network_fabric_deployment_gate_ready"] is False
    assert evidence["network_fabric_unadvertised_load_balancer_services"] == [
        {"namespace": "apps", "name": "demo", "addresses": ["10.10.20.10"], "nodes": ["worker-1"]}
    ]


def test_executor_does_not_require_bgp_vip_route_for_local_service_without_endpoints():
    runner = FakeRunner(external_traffic_policy="Local", local_endpoints=False)
    evidence = execute_network_fabric(
        fabric_payload(),
        mode="execute",
        deployment_id="deployment-1",
        approval="approved",
        runner=runner,
    )
    assert evidence["network_fabric_deployment_gate_ready"] is True
    service = evidence["network_fabric_load_balancer_services"][0]
    assert service["advertisement_state"] == "no-local-endpoints"


def test_executor_keeps_gate_closed_when_bfd_is_down():
    runner = FakeRunner(bfd_state="Down")
    evidence = execute_network_fabric(
        fabric_payload(),
        mode="execute",
        deployment_id="deployment-1",
        approval="approved",
        runner=runner,
    )
    assert evidence["network_fabric_deployment_gate_ready"] is False
    assert evidence["network_fabric_missing_bfd_sessions"] == ["worker-1/10.10.10.1"]


def test_executor_marks_gate_closed_when_bgp_not_established():
    runner = FakeRunner()
    original = runner.__call__

    def no_bgp(argv, **kwargs):
        if argv[:2] == ["get", "bgpsessionstates.frrk8s.metallb.io"]:
            return {
                "available": True,
                "returncode": 0,
                "stdout": json.dumps({"items": [{
                    "status": {"peer": "10.10.10.1", "bgpStatus": "Active",
                               "bfdStatus": "Down", "node": "worker-1"},
                }]}),
            }
        return original(argv, **kwargs)

    evidence = execute_network_fabric(fabric_payload(), runner=no_bgp, change_approval_id="CHG-001")
    assert evidence["bgp_verified"] is False
    assert evidence["network_fabric_deployment_gate_ready"] is False
    assert "worker-1/10.10.10.1" in evidence["bgp_missing_peers"]


def test_executor_plan_is_read_only_and_renders_objects():
    evidence = execute_network_fabric(
        fabric_payload(), runner=FakeRunner(), mode="plan", deployment_id="dep-42"
    )
    assert evidence["network_fabric_mode"] == "plan"
    assert evidence["side_effects"] is False
    assert evidence["network_fabric_deployment_gate_ready"] is False
    assert evidence["network_fabric_rendered_objects"]
    assert any(
        item["kind"] == "BGPPeer" for item in evidence["network_fabric_rendered_objects"]
    )


def test_executor_requires_change_approval_for_execute():
    with pytest.raises(NetworkFabricInstallError) as error:
        execute_network_fabric(fabric_payload(), runner=FakeRunner())
    assert error.value.code == "NETWORK_FABRIC_CHANGE_APPROVAL_REQUIRED"


def test_status_reads_back_without_applying():
    evidence = execute_network_fabric(
        fabric_payload(),
        runner=FakeRunner(),
        mode="status",
        deployment_id="dep-42",
    )
    assert evidence["network_fabric_mode"] == "status"
    assert evidence["side_effects"] is False
    assert evidence["network_fabric_deployment_id"] == "dep-42"
    assert evidence["bgp_verified"] is True
    assert evidence["bgp_preflight"]["checked"] == 1
    assert evidence["bgp_preflight"]["reachable"] == ["10.10.10.1"]
    assert evidence["bgp_preflight"]["unreachable"] == []


def test_bgp_preflight_reports_each_peer(monkeypatch):
    calls = []

    def fake_probe(address, timeout):
        calls.append((address, timeout))
        return address == "10.10.10.11"

    monkeypatch.setattr(fabric_installer, "_probe_bgp_peer", fake_probe)
    result = fabric_installer.probe_bgp_peers(
        [{"peer_ip": "10.10.10.11"}, {"peer_ip": "10.20.10.11"}, {"peer_ip": "10.10.10.11"}]
    )
    assert result["checked"] == 2
    assert result["reachable"] == ["10.10.10.11"]
    assert result["unreachable"] == ["10.20.10.11"]
    assert result["observation_error"] == ""
    assert sorted(calls) == [("10.10.10.11", 2.0), ("10.20.10.11", 2.0)]


def test_bgp_preflight_without_peers_is_explicit():
    result = fabric_installer.probe_bgp_peers([])
    assert result["checked"] == 0
    assert result["observation_error"] == "NETWORK_FABRIC_BGP_PREFLIGHT_NO_PEERS"


def test_switch_bgp_peer_group_is_validated_and_rendered_for_cisco():
    payload = fabric_payload()
    payload["spec"]["switch_bgp"]["peer_groups"] = [
        {
            "name": "leaf-to-spine",
            "peer_asn": 65010,
            "keepalive_seconds": 3,
            "hold_seconds": 9,
            "bfd_enabled": True,
            "address_families": ["ipv4"],
        }
    ]
    payload["spec"]["switch_bgp"]["neighbors"][0]["peer_group"] = "leaf-to-spine"
    plan = plan_network_fabric(payload)
    rendered = render_switch_bgp_config(plan, "cisco_ios")
    assert "neighbor leaf-to-spine peer-group" in rendered
    assert "neighbor leaf-to-spine remote-as 65010" in rendered
    assert "neighbor leaf-to-spine timers 3 9" in rendered
    assert "neighbor leaf-to-spine fall-over bfd" in rendered
    assert "neighbor 10.10.10.11 peer-group leaf-to-spine" in rendered


def test_switch_bgp_peer_group_rejects_invalid_timer_and_asn():
    payload = fabric_payload()
    payload["spec"]["switch_bgp"]["peer_groups"] = [
        {"name": "leaf-to-spine", "peer_asn": 65011, "keepalive_seconds": 3, "hold_seconds": 8}
    ]
    payload["spec"]["switch_bgp"]["neighbors"][0]["peer_group"] = "leaf-to-spine"
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert error.value.code == "NETWORK_FABRIC_SWITCH_PEER_GROUP_TIMERS_INVALID"


def test_switch_bgp_peer_group_requires_existing_group_and_matching_asn():
    payload = fabric_payload()
    payload["spec"]["switch_bgp"]["neighbors"][0]["peer_group"] = "missing-group"
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert error.value.code == "NETWORK_FABRIC_SWITCH_PEER_GROUP_REFERENCE_MISSING"


def test_switch_bgp_peer_group_rejects_remote_asn_mismatch():
    payload = fabric_payload()
    payload["spec"]["switch_bgp"]["peer_groups"] = [
        {
            "name": "leaf-to-spine",
            "peer_asn": 65011,
            "keepalive_seconds": 3,
            "hold_seconds": 9,
        }
    ]
    payload["spec"]["switch_bgp"]["neighbors"][0]["peer_group"] = "leaf-to-spine"
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert error.value.code == "NETWORK_FABRIC_SWITCH_PEER_GROUP_ASN_MISMATCH"


def test_switch_bgp_peer_group_rejects_unsupported_ios_xr_adapter():
    payload = fabric_payload()
    payload["spec"]["switch_bgp"]["vendor"] = "cisco_ios_xr"
    payload["spec"]["switch_bgp"]["peer_groups"] = [
        {"name": "leaf-to-spine", "peer_asn": 65010}
    ]
    payload["spec"]["switch_bgp"]["neighbors"][0]["peer_group"] = "leaf-to-spine"
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert error.value.code == "NETWORK_FABRIC_SWITCH_PEER_GROUP_VENDOR_UNSUPPORTED"



def customer_edge_payload():
    payload = fabric_payload()
    payload["spec"]["switch_bgp"]["devices"] = [
        {
            "id": "bl-01",
            "role": "border_leaf",
            "vendor": "sonic",
            "local_asn": 65100,
            "router_id": "192.0.2.10",
            "neighbors": [],
        },
        {
            "id": "leaf-01",
            "role": "leaf",
            "vendor": "sonic",
            "local_asn": 65000,
            "router_id": "192.0.2.20",
            "neighbors": [],
        },
        {
            "id": "spine-01",
            "role": "spine",
            "vendor": "sonic",
            "local_asn": 65000,
            "router_id": "192.0.2.30",
            "neighbors": [],
        },
    ]
    payload["spec"]["customer_edge"] = {
        "border_leaf_id": "bl-01",
        "local_asn": 65100,
        "router_id": "192.0.2.10",
        "vrf": "customer-a",
        "peers": [
            {
                "name": "customer-a-pe-01",
                "local_ip": "192.0.2.10",
                "peer_ip": "192.0.2.11",
                "peer_asn": 65200,
                "import_policy": "CUSTOMER_A_IN",
                "export_policy": "CUSTOMER_A_OUT",
                "max_prefix": 5000,
                "address_families": ["ipv4"],
                "bfd": True,
            }
        ],
    }
    return payload


def test_customer_peering_is_separate_from_metallb_and_targets_border_leaf():
    payload = customer_edge_payload()
    plan = plan_network_fabric(payload)
    edge = plan["customer_edge"]
    assert edge["target_switch_id"] == "bl-01"
    assert edge["target_role"] == "border_leaf"
    assert edge["session_class"] == "customer_edge"
    assert edge["peers"][0]["peer_asn"] == 65200
    manifest_peers = [
        item["spec"]["peerAddress"]
        for item in render_network_fabric_manifests(plan)
        if item["kind"] == "BGPPeer"
    ]
    assert manifest_peers == ["10.10.10.1"]
    rendered = render_customer_edge_frr(edge)
    assert "neighbor 192.0.2.11 remote-as 65200" in rendered
    assert "neighbor 192.0.2.11 maximum-prefix 5000" in rendered
    assert "neighbor 192.0.2.11 route-map CUSTOMER_A_IN in" in rendered
    assert "neighbor 192.0.2.11 route-map CUSTOMER_A_OUT out" in rendered


@pytest.mark.parametrize("role", ["leaf", "spine", "gateway"])
def test_customer_peering_rejects_non_border_leaf_targets(role):
    payload = customer_edge_payload()
    payload["spec"]["switch_bgp"]["devices"][0]["role"] = role
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert error.value.code == "CUSTOMER_EDGE_TARGET_MUST_BE_BORDER_LEAF"


def test_customer_peering_requires_explicit_import_and_export_policies():
    payload = customer_edge_payload()
    del payload["spec"]["customer_edge"]["peers"][0]["import_policy"]
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert error.value.code == "CUSTOMER_EDGE_IMPORT_POLICY_REQUIRED_OR_INVALID"


def test_customer_peering_rejects_peer_collision_with_workload_bgp():
    payload = customer_edge_payload()
    payload["spec"]["customer_edge"]["peers"][0]["peer_ip"] = "10.10.10.1"
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert error.value.code == "NETWORK_FABRIC_CUSTOMER_EDGE_PEER_CONFLICTS_WITH_WORKLOAD_BGP"


def fabric_topology_payload():
    payload = fabric_payload()
    payload["spec"]["fabric_topology"] = {
        "enabled": True, "underlay_cidr": "10.254.0.0/16",
        "loopback_cidr": "10.255.0.0/16", "ibgp_mode": "spine_route_reflector",
        "devices": [
            {"id": "spine-01", "role": "spine", "loopback": "10.255.0.1/32"},
            {"id": "leaf-01", "role": "leaf", "loopback": "10.255.0.11/32"},
            {"id": "border-leaf-01", "role": "border_leaf", "loopback": "10.255.0.21/32"},
        ],
        "links": [
            {"id": "spine-leaf-01", "cidr": "10.254.0.0/31", "endpoints": [
                {"device_id": "spine-01", "ip": "10.254.0.0", "interface": "Ethernet1/1"},
                {"device_id": "leaf-01", "ip": "10.254.0.1", "interface": "Ethernet1/1"}]},
            {"id": "spine-border-01", "cidr": "10.254.0.2/31", "endpoints": [
                {"device_id": "spine-01", "ip": "10.254.0.2", "interface": "Ethernet1/2"},
                {"device_id": "border-leaf-01", "ip": "10.254.0.3", "interface": "Ethernet1/1"}]},
        ],
    }
    return payload


def test_fabric_topology_enforces_reserved_switch_address_plan():
    topology = plan_network_fabric(fabric_topology_payload())["fabric_topology"]
    assert topology["underlay_cidr"] == "10.254.0.0/16"
    assert topology["loopback_cidr"] == "10.255.0.0/16"
    assert topology["route_reflectors"] == ["spine-01"]
    assert all(link["cidr"].endswith("/31") for link in topology["links"])


@pytest.mark.parametrize(("field", "value", "code"), [
    ("underlay_cidr", "10.20.0.0/16", "NETWORK_FABRIC_UNDERLAY_CIDR_RESERVED"),
    ("loopback_cidr", "10.21.0.0/16", "NETWORK_FABRIC_LOOPBACK_CIDR_RESERVED"),
    ("links", [{"id": "bad-link", "cidr": "10.254.0.0/30", "endpoints": [
        {"device_id": "spine-01", "ip": "10.254.0.1"},
        {"device_id": "leaf-01", "ip": "10.254.0.2"}]}],
     "NETWORK_FABRIC_UNDERLAY_LINK_OUTSIDE_RESERVED_RANGE"),
])
def test_fabric_topology_rejects_non_product_address_plan(field, value, code):
    payload = fabric_topology_payload()
    payload["spec"]["fabric_topology"][field] = value
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert error.value.code == code


def test_fabric_topology_rejects_duplicate_loopback_and_invalid_link_endpoint():
    payload = fabric_topology_payload()
    payload["spec"]["fabric_topology"]["devices"][1]["loopback"] = "10.255.0.1/32"
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert error.value.code == "NETWORK_FABRIC_LOOPBACK_DUPLICATE"
    payload = fabric_topology_payload()
    payload["spec"]["fabric_topology"]["links"][0]["endpoints"][1]["ip"] = "10.254.0.2"
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert error.value.code == "NETWORK_FABRIC_UNDERLAY_ENDPOINT_OUTSIDE_LINK"


def calico_bgp_payload():
    payload = fabric_payload()
    payload["spec"]["calico_bgp"] = {
        "local_asn": 64512, "mode": "node_mesh",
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
    return payload


def test_calico_bgp_is_an_independent_all_node_routing_domain():
    plan = plan_network_fabric(calico_bgp_payload())
    calico = plan["calico_bgp"]
    assert calico["session_class"] == "calico_ibgp"
    assert calico["local_asn"] == 64512
    assert {node["name"] for node in calico["nodes"]} == {"control-1", "worker-1", "worker-2"}
    assert plan["routing"]["peers"][0]["peer_ip"] == "10.10.10.1"


def test_calico_bgp_rejects_missing_cluster_node():
    payload = calico_bgp_payload()
    payload["spec"]["calico_bgp"]["nodes"].pop()
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert error.value.code == "NETWORK_FABRIC_CALICO_NODE_COVERAGE_MISMATCH"


def test_calico_bgp_requires_control_plane_route_reflector():
    payload = calico_bgp_payload()
    payload["spec"]["calico_bgp"]["mode"] = "route_reflector"
    payload["spec"]["calico_bgp"]["route_reflectors"] = ["worker-1"]
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert error.value.code == "NETWORK_FABRIC_CALICO_ROUTE_REFLECTOR_REQUIRED"


def test_fabric_topology_requires_explicit_switch_physical_interface():
    payload = fabric_topology_payload()
    del payload["spec"]["fabric_topology"]["links"][0]["endpoints"][0]["interface"]
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert error.value.code == "NETWORK_FABRIC_UNDERLAY_INTERFACE_INVALID"


def test_network_fabric_plan_includes_calico_bgp_resources():
    payload = fabric_payload()
    payload["spec"]["calico_bgp"] = {
        "local_asn": 64512,
        "mode": "node_mesh",
        "expected_node_names": ["control-1", "worker-1"],
        "nodes": [
            {
                "name": "control-1", "role": "control_plane",
                "router_id": "192.0.2.101", "transport_ip": "172.20.0.1",
            },
            {
                "name": "worker-1", "role": "worker",
                "router_id": "192.0.2.102", "transport_ip": "172.20.0.2",
            },
        ],
    }
    result = execute_network_fabric(
        payload,
        runner=lambda *args, **kwargs: {"available": True, "returncode": 0, "stdout": ""},
        mode="plan",
        deployment_id="nf-calico-plan",
    )
    assert {item["kind"] for item in result["network_fabric_calico_bgp_rendered_objects"]} == {
        "BGPConfiguration", "Node"
    }


def test_fabric_topology_rejects_leaf_to_leaf_underlay_and_orphan_leaf():
    payload = fabric_topology_payload()
    payload["spec"]["fabric_topology"]["links"][0]["endpoints"] = [
        {"device_id": "leaf-01", "ip": "10.254.0.0", "interface": "Ethernet1/1"},
        {"device_id": "border-leaf-01", "ip": "10.254.0.1", "interface": "Ethernet1/1"},
    ]
    with pytest.raises(NetworkFabricError) as error:
        plan_network_fabric(payload)
    assert error.value.code == "NETWORK_FABRIC_UNDERLAY_LINK_ROLE_INVALID"
