from __future__ import annotations

import json

import pytest

from apps.eph_agent import metal3_skill
from apps.eph_agent.metal3_skill import (
    Metal3SkillError,
    apply_baremetalhosts,
    apply_capi_cluster_resources,
)


def _manifest(kind: str, api_version: str, name: str) -> dict:
    return {
        "apiVersion": api_version,
        "kind": kind,
        "metadata": {"name": name, "namespace": "metal3"},
    }


def _crd(kind: str, group: str, version: str, *, served: bool = True) -> dict:
    return {
        "metadata": {"name": f"{kind.lower()}s.{group}"},
        "spec": {
            "group": group,
            "names": {"kind": kind},
            "versions": [{"name": version, "served": served, "storage": True}],
        },
    }


def _runner(crds: list[dict], calls: list[list[str]] | None = None, *, ready: bool = True):
    class Runner:
        def __call__(self, arguments, timeout=60, max_output_bytes=0):
            if calls is not None:
                calls.append(list(arguments))
            if arguments[:2] == ["get", "crds"]:
                return {
                    "available": True,
                    "returncode": 0,
                    "stdout": json.dumps({"items": crds}),
                }
            if arguments[:2] == ["get", "deployment"]:
                return {
                    "available": True,
                    "returncode": 0,
                    "stdout": json.dumps(
                        {"status": {"replicas": 1, "readyReplicas": 1 if ready else 0}}
                    ),
                }
            if arguments[0] == "apply":
                return {"available": True, "returncode": 0, "stdout": "applied"}
            return {"available": False, "returncode": 1, "stdout": ""}

    return Runner()


def _capi_crds(version: str = "v1beta1") -> list[dict]:
    return [
        _crd("Cluster", "cluster.x-k8s.io", version),
        _crd("Metal3Cluster", "infrastructure.cluster.x-k8s.io", version),
        _crd("Metal3MachineTemplate", "infrastructure.cluster.x-k8s.io", version),
        _crd("Metal3DataTemplate", "infrastructure.cluster.x-k8s.io", version),
        _crd("KubeadmControlPlane", "controlplane.cluster.x-k8s.io", version),
        _crd("KubeadmConfigTemplate", "bootstrap.cluster.x-k8s.io", version),
        _crd("MachineDeployment", "cluster.x-k8s.io", version),
    ]


def _bundle(version: str = "v1beta1") -> list[dict]:
    return [
        _manifest("Cluster", f"cluster.x-k8s.io/{version}", "target"),
        _manifest(
            "Metal3Cluster",
            f"infrastructure.cluster.x-k8s.io/{version}",
            "target",
        ),
        _manifest(
            "KubeadmControlPlane",
            f"controlplane.cluster.x-k8s.io/{version}",
            "target-control-plane",
        ),
    ]


def test_bmh_apply_requires_the_baremetal_operator_to_be_ready():
    manifest = {
        "apiVersion": "metal3.io/v1alpha1",
        "kind": "BareMetalHost",
        "metadata": {"name": "node-1", "namespace": "metal3"},
        "spec": {
            "online": True,
            "bootMACAddress": "aa:bb:cc:dd:ee:ff",
            "bmc": {
                "address": "redfish://10.0.0.8",
                "credentialsName": "bmc-secret",
            },
        },
    }
    calls: list[list[str]] = []

    class Runner:
        def __call__(self, arguments, timeout=60, max_output_bytes=0):
            calls.append(list(arguments))
            if arguments[:2] == ["get", "secret"]:
                return {"available": True, "returncode": 0, "stdout": "secret/bmc"}
            if arguments[:2] == ["get", "crd"]:
                return {"available": True, "returncode": 0, "stdout": "crd/bmh"}
            if arguments[:2] == ["get", "deployment"]:
                return {
                    "available": True,
                    "returncode": 0,
                    "stdout": json.dumps({"status": {"replicas": 1, "readyReplicas": 0}}),
                }
            return {"available": False, "returncode": 1, "stdout": ""}

    with pytest.raises(Metal3SkillError, match="METAL3_BMO_NOT_READY:"):
        apply_baremetalhosts(
            {"namespace": "metal3", "manifests": [manifest]},
            Runner(),
        )
    assert not [call for call in calls if call[0] == "apply"]


def test_capi_versions_are_read_from_served_crds_not_a_pinned_table():
    calls: list[list[str]] = []
    evidence = apply_capi_cluster_resources(
        {"namespace": "metal3", "manifests": _bundle("v1beta1")},
        _runner(_capi_crds("v1beta1"), calls),
    )

    assert evidence["server_side_apply_succeeded"] is True
    assert evidence["capi_api_versions"]["Cluster"] == ["cluster.x-k8s.io/v1beta1"]
    assert calls[0][:2] == ["get", "crds"]


def test_unserved_capi_version_is_rejected_before_apply():
    calls: list[list[str]] = []
    with pytest.raises(
        Metal3SkillError,
        match="METAL3_RESOURCE_API_VERSION_NOT_ALLOWED:Cluster",
    ):
        apply_capi_cluster_resources(
            {"namespace": "metal3", "manifests": _bundle("v1beta9")},
            _runner(_capi_crds("v1beta1"), calls),
        )
    assert not [call for call in calls if call[0] == "apply"]


def test_capi_apply_waits_for_the_owning_controller_to_be_ready():
    calls: list[list[str]] = []
    with pytest.raises(
        Metal3SkillError,
        match="METAL3_CAPI_CONTROLLER_NOT_READY:",
    ):
        apply_capi_cluster_resources(
            {"namespace": "metal3", "manifests": _bundle("v1beta1")},
            _runner(_capi_crds("v1beta1"), calls, ready=False),
        )
    assert not [call for call in calls if call[0] == "apply"]


def test_missing_capi_crd_fails_closed():
    crds = _capi_crds("v1beta1")
    crds = [item for item in crds if item["spec"]["names"]["kind"] != "Metal3Cluster"]
    with pytest.raises(Metal3SkillError, match="METAL3_CAPI_CRD_NOT_INSTALLED"):
        apply_capi_cluster_resources(
            {"namespace": "metal3", "manifests": _bundle("v1beta1")},
            _runner(crds),
        )


def test_ironic_preflight_rejects_an_unauthenticated_api(monkeypatch):
    monkeypatch.setenv("IRONIC_API_URL", "https://ironic.example")
    monkeypatch.setenv("IRONIC_API_USERNAME", "ironic")
    monkeypatch.setenv("IRONIC_API_PASSWORD", "secret")
    with pytest.raises(Metal3SkillError, match="METAL3_IRONIC_API_UNAUTHENTICATED"):
        metal3_skill._probe_ironic_api(lambda _url: 200)


def test_ironic_preflight_accepts_a_protected_api(monkeypatch):
    monkeypatch.setenv("IRONIC_API_URL", "https://ironic.example")
    monkeypatch.setenv("IRONIC_API_USERNAME", "ironic")
    monkeypatch.setenv("IRONIC_API_PASSWORD", "secret")
    evidence = metal3_skill._probe_ironic_api(lambda _url: 401)
    assert evidence == {
        "configured": True,
        "checked": True,
        "endpoint": "https://ironic.example/v1",
        "http_status": 401,
        "authenticated": True,
    }


def test_bmc_preflight_strict_mode_fails_before_apply():
    manifests = [
        {
            "apiVersion": "metal3.io/v1alpha1",
            "kind": "BareMetalHost",
            "metadata": {"name": "node-1", "namespace": "metal3"},
            "spec": {
                "online": True,
                "bootMACAddress": "aa:bb:cc:dd:ee:ff",
                "bmc": {
                    "address": "redfish://10.0.0.8",
                    "credentialsName": "bmc-secret",
                },
            },
        }
    ]
    with pytest.raises(Metal3SkillError, match="METAL3_BMC_UNREACHABLE:node-1"):
        metal3_skill._probe_bmc_reachability(
            manifests,
            lambda _host, _port: False,
            strict=True,
        )


def test_eph_host_links_are_checked_before_metal3_apply():
    evidence = metal3_skill._check_required_host_links(
        ["bond-control", "bond-control.70"],
        lambda: ["bond-control", "bond-control.70", "eno1"],
    )
    assert evidence["checked"] is True
    assert evidence["missing"] == []


def test_missing_eph_host_link_fails_closed():
    with pytest.raises(
        Metal3SkillError,
        match="METAL3_HOST_LINK_MISSING:bond-control.70",
    ):
        metal3_skill._check_required_host_links(
            ["bond-control", "bond-control.70"],
            lambda: ["bond-control"],
        )


def test_eph_host_link_must_be_administratively_up():
    states = [
        {"name": "bond-control", "operstate": "up", "flags": ["BROADCAST", "UP"]},
        {"name": "bond-control.70", "operstate": "down", "flags": ["BROADCAST"]},
    ]
    with pytest.raises(Metal3SkillError, match="METAL3_HOST_LINK_NOT_UP:bond-control.70"):
        metal3_skill._check_required_host_links(
            ["bond-control", "bond-control.70"],
            lambda: states,
        )


def test_eph_host_link_evidence_records_operstate():
    states = [
        {"name": "bond-control", "operstate": "up", "flags": ["BROADCAST", "UP"]},
        {"name": "bond-control.70", "operstate": "up", "flags": ["BROADCAST", "UP"]},
    ]
    evidence = metal3_skill._check_required_host_links(
        ["bond-control", "bond-control.70"],
        lambda: states,
    )
    assert evidence["checked"] is True
    assert evidence["down"] == []


def test_pod_runtime_without_host_netns_refuses_to_guess_links(monkeypatch):
    monkeypatch.setenv("AGENT_RUNTIME", "pod")
    monkeypatch.delenv("EPH_HOST_LINK_NETNS", raising=False)
    monkeypatch.delenv("EPH_HOST_LINK_INVENTORY", raising=False)
    with pytest.raises(Metal3SkillError, match="METAL3_HOST_LINK_INVENTORY_ISOLATED_NETNS"):
        metal3_skill._observe_host_link_states()


def test_host_inventory_file_is_used_when_the_pod_shares_the_host_netns(monkeypatch, tmp_path):
    inventory = tmp_path / "links.json"
    inventory.write_text(
        json.dumps(
            {
                "links": [
                    {
                        "name": "bond-control",
                        "flags": ["BROADCAST", "UP"],
                        "operstate": "up",
                        "mtu": 1500,
                    }
                ]
            }
        ),
        encoding="utf-8",
    )
    monkeypatch.setenv("AGENT_RUNTIME", "pod")
    monkeypatch.setenv("EPH_HOST_LINK_INVENTORY", str(inventory))
    states = metal3_skill._observe_host_link_states()
    assert states == [
        {"name": "bond-control", "flags": ["BROADCAST", "UP"], "operstate": "up", "mtu": 1500}
    ]


def test_stale_host_inventory_is_rejected(monkeypatch, tmp_path):
    inventory = tmp_path / "links.json"
    inventory.write_text(
        json.dumps([{"name": "bond-control", "operstate": "up"}]),
        encoding="utf-8",
    )
    monkeypatch.setenv("EPH_HOST_LINK_INVENTORY", str(inventory))
    import os
    import time

    os.utime(inventory, (time.time() - 600, time.time() - 600))
    monkeypatch.setenv("EPH_HOST_LINK_INVENTORY_MAX_AGE", "60")
    with pytest.raises(Metal3SkillError, match="METAL3_HOST_LINK_INVENTORY_STALE"):
        metal3_skill._observe_host_link_states()


def test_eph_must_hold_an_address_on_the_provisioning_segment():
    evidence = metal3_skill._check_eph_provisioning_address(
        {"link": "eno1.70", "cidr": "192.168.70.0/24"},
        lambda _link: ["192.168.70.10"],
    )
    assert evidence == {
        "checked": True,
        "link": "eno1.70",
        "cidr": "192.168.70.0/24",
        "addresses": ["192.168.70.10"],
    }


def test_eph_without_a_provisioning_address_fails_closed():
    with pytest.raises(
        Metal3SkillError,
        match=r"METAL3_EPH_PROVISIONING_ADDRESS_MISSING:eno1\.70:192\.168\.70\.0/24",
    ):
        metal3_skill._check_eph_provisioning_address(
            {"link": "eno1.70", "cidr": "192.168.70.0/24"},
            lambda _link: ["10.0.0.5"],
        )


def test_provisioning_address_can_come_from_a_host_inventory_file(monkeypatch, tmp_path):
    inventory = tmp_path / "links.json"
    inventory.write_text(
        json.dumps(
            [
                {
                    "name": "eno1.70",
                    "operstate": "up",
                    "flags": ["UP"],
                    "mtu": 9000,
                    "addresses": ["192.168.70.10"],
                }
            ]
        ),
        encoding="utf-8",
    )
    monkeypatch.setenv("EPH_HOST_LINK_INVENTORY", str(inventory))
    evidence = metal3_skill._check_eph_provisioning_address(
        {"link": "eno1.70", "cidr": "192.168.70.0/24"}
    )
    assert evidence["addresses"] == ["192.168.70.10"]


def test_eph_link_mtus_follow_the_planned_segments():
    from packages.agent_contracts.infra_networks import eph_host_link_mtus

    plan = {
        "networks": [
            {
                "role": "control",
                "enabled": True,
                "mtu": 1500,
                "vlan": None,
                "interface": "eno1",
                "bond": None,
            },
            {
                "role": "provisioning",
                "enabled": True,
                "mtu": 9000,
                "vlan": 70,
                "interface": "eno1",
                "bond": None,
            },
        ]
    }
    assert eph_host_link_mtus(plan) == {"eno1": 1500, "eno1.70": 9000}


def test_eph_host_link_mtu_must_cover_the_planned_segment():
    states = [
        {"name": "bond-data", "operstate": "up", "flags": ["BROADCAST", "UP"], "mtu": 1500},
    ]
    with pytest.raises(
        Metal3SkillError,
        match=r"METAL3_HOST_LINK_MTU_TOO_SMALL:bond-data:1500:9000",
    ):
        metal3_skill._check_required_host_links(
            ["bond-data"],
            lambda: states,
            {"bond-data": 9000},
        )


def test_unreadable_link_mtu_fails_closed_when_an_mtu_is_required():
    states = [
        {"name": "bond-data", "operstate": "up", "flags": ["BROADCAST", "UP"]},
    ]
    with pytest.raises(Metal3SkillError, match="METAL3_HOST_LINK_MTU_UNVERIFIED:bond-data"):
        metal3_skill._check_required_host_links(
            ["bond-data"],
            lambda: states,
            {"bond-data": 9000},
        )
