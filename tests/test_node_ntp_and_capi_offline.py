"""Node chrony policy and air-gapped CAPI rendering contracts."""

from __future__ import annotations

import pytest

from apps.eph_agent.capi_renderer import (
    NODE_IMAGE_REQUIRED_BINARIES,
    render_capi_metal3_manifests,
    render_node_binary_preflight,
)
from apps.eph_agent.metal3_skill import Metal3SkillError
from apps.eph_agent.ntp_policy import (
    render_chrony_script,
    render_eph_chrony_pre_kubeadm_command,
)
from apps.target_agent.main import _ntp_policy_from_environment
from apps.target_agent.ntp_attestation import NtpAttestationError
from apps.target_agent.ntp_policy import (
    NtpPolicyError,
    render_control_plane_chrony_config,
    render_control_plane_chrony_pre_kubeadm_command,
    render_worker_chrony_config,
    render_worker_chrony_pre_kubeadm_command,
    validate_worker_ntp_sources,
)
from packages.agent_contracts.ntp_topology import NtpTopologyError, plan_worker_ntp_planes

WORKER_SOURCES = (
    "10.20.0.10",
    "10.30.0.10",
    "10.40.0.10",
    "10.50.0.10",
)
WORKER_NETWORKS = (
    "10.20.0.0/24",
    "10.30.0.0/24",
    "10.40.0.0/24",
    "10.50.0.0/24",
)


def _data_template() -> dict:
    return {
        "meta_data": {"name": "demo"},
        "network_data": {
            "links": [
                {
                    "id": "eth0",
                    "type": "phy",
                    "ethernet": {"macAddress": {"fromDevice": "eth0"}},
                }
            ],
            "networks": [
                {
                    "id": "net0",
                    "link": "eth0",
                    "type": "ipv4",
                    "ipAddress": "10.0.0.10",
                    "netmask": "255.255.255.0",
                }
            ],
        },
    }


def _cluster_spec(**overrides):
    spec = {
        "name": "demo",
        "namespace": "metal3",
        "control_plane_endpoint": "10.0.0.5",
        "image_url": "http://10.0.0.1/image.qcow2",
        "k8s_version": "v1.37.2",
        "control_plane_count": 3,
        "control_plane_data_template": _data_template(),
        "worker_pools": [
            {
                "name": "workers",
                "count": 2,
                "node_labels": [],
                "data_template": _data_template(),
            }
        ],
        "ntp": {
            "control_plane_upstream_sources": ["ntp.example.com"],
            "worker_ironic_sources": list(WORKER_SOURCES),
            "worker_networks": list(WORKER_NETWORKS),
        },
    }
    spec.update(overrides)
    return spec


def _kinds(documents, kind):
    return [item for item in documents if item.get("kind") == kind]


WORKER_PLANES = {
    "k8s_init": {"ironic_source": "10.20.0.10", "network": "10.20.0.0/24"},
    "external_data": {"ironic_source": "10.30.0.10", "network": "10.30.0.0/24"},
    "rook_ceph_init": {"ironic_source": "10.40.0.10", "network": "10.40.0.0/24"},
    "rook_ceph_external": {"ironic_source": "10.50.0.10", "network": "10.50.0.0/24"},
}


def test_worker_accepts_every_ironic_network_source() -> None:
    assert validate_worker_ntp_sources(WORKER_SOURCES, WORKER_SOURCES) == WORKER_SOURCES
    with pytest.raises(NtpPolicyError):
        validate_worker_ntp_sources(WORKER_SOURCES, WORKER_SOURCES[:3])


def test_worker_script_uses_image_chronyd_and_all_sources() -> None:
    config = render_worker_chrony_config(WORKER_SOURCES)
    script = render_worker_chrony_pre_kubeadm_command(WORKER_SOURCES)
    for source in WORKER_SOURCES:
        assert f"server {source} iburst" in config
    assert "command -v chronyd" in script
    assert "apt-get install" not in script
    assert "worker" not in script.lower()


def test_control_plane_allows_all_worker_networks() -> None:
    config = render_control_plane_chrony_config(["ntp.example.com"], WORKER_NETWORKS)
    script = render_control_plane_chrony_pre_kubeadm_command(
        ["ntp.example.com"], WORKER_NETWORKS
    )
    for network in WORKER_NETWORKS:
        assert f"allow {network}" in config
    assert "command -v chronyd" in script
    assert "apt-get install" not in script


def test_eph_script_has_no_package_manager_fetch() -> None:
    script = render_chrony_script(["10.0.0.1"], ["10.20.0.0/24"], True)
    legacy = render_eph_chrony_pre_kubeadm_command(["10.0.0.1"])
    for rendered in (script, legacy):
        assert "apt-get install" not in rendered
        assert "dnf install" not in rendered
        assert "yum install" not in rendered
        assert "zypper" not in rendered
    assert "allow 10.20.0.0/24" in script
    assert "UDP/123" in script


def test_worker_planes_pair_each_ironic_source_with_its_network() -> None:
    topology = plan_worker_ntp_planes(WORKER_PLANES)
    assert topology["sources"] == [plane["ironic_source"] for plane in WORKER_PLANES.values()]
    assert topology["networks"] == [plane["network"] for plane in WORKER_PLANES.values()]
    broken = dict(WORKER_PLANES)
    broken["external_data"] = {"ironic_source": "10.99.0.10", "network": "10.30.0.0/24"}
    with pytest.raises(NtpTopologyError, match="WORKER_NTP_PLANE_SOURCE_NOT_IN_NETWORK"):
        plan_worker_ntp_planes(broken)


def test_node_image_preflight_covers_required_binaries() -> None:
    command = render_node_binary_preflight()
    for binary in NODE_IMAGE_REQUIRED_BINARIES:
        assert f"command -v {binary}" in command
    assert "apt-get install" not in command
    assert "dnf install" not in command


def test_capi_template_embeds_chrony_and_node_binaries() -> None:
    documents = render_capi_metal3_manifests(_cluster_spec())
    for kind in ("KubeadmControlPlane", "KubeadmConfigTemplate"):
        spec = _kinds(documents, kind)[0]["spec"]
        if kind == "KubeadmConfigTemplate":
            spec = spec["template"]["spec"]
        else:
            spec = spec["kubeadmConfigSpec"]
        command = spec["preKubeadmCommands"][0]
        assert command == render_node_binary_preflight()


def test_capi_accepts_named_worker_ntp_planes() -> None:
    spec = _cluster_spec()
    spec["ntp"] = {
        "control_plane_upstream_sources": ["ntp.example.com"],
        "worker_ntp_planes": WORKER_PLANES,
    }
    documents = render_capi_metal3_manifests(spec)
    worker = _kinds(documents, "KubeadmConfigTemplate")[0]["spec"]["template"]["spec"]
    for plane in WORKER_PLANES.values():
        assert f"server {plane['ironic_source']} iburst" in worker["files"][0]["content"]
    control_plane = _kinds(documents, "KubeadmControlPlane")[0]
    chrony = control_plane["spec"]["kubeadmConfigSpec"]["files"][0]["content"]
    assert "allow 10.50.0.0/24" in chrony


def test_capi_template_embeds_chrony_and_worker_sources() -> None:
    documents = render_capi_metal3_manifests(_cluster_spec())
    control_plane = _kinds(documents, "KubeadmControlPlane")[0]
    worker = _kinds(documents, "KubeadmConfigTemplate")[0]
    cp_spec = control_plane["spec"]["kubeadmConfigSpec"]
    worker_spec = worker["spec"]["template"]["spec"]
    assert cp_spec["files"][0]["path"] == "/usr/local/bin/ai-agent-chrony.sh"
    assert "allow 10.50.0.0/24" in cp_spec["files"][0]["content"]
    assert any("chronyd" in command for command in cp_spec["preKubeadmCommands"])
    assert any("chronyd" in command for command in worker_spec["preKubeadmCommands"])
    worker_chrony = worker_spec["files"][0]["content"]
    for source in WORKER_SOURCES:
        assert f"server {source} iburst" in worker_chrony


def test_capi_rejects_missing_ntp_profile() -> None:
    spec = _cluster_spec()
    spec.pop("ntp")
    with pytest.raises(Metal3SkillError, match="CAPI_NTP_PROFILE_REQUIRED"):
        render_capi_metal3_manifests(spec)


def test_target_agent_rejects_mispaired_worker_ntp_planes(monkeypatch) -> None:
    monkeypatch.setenv("APPROVED_EXTERNAL_NTP_SOURCES", "ntp.example.com")
    monkeypatch.setenv("WORKER_NETWORK_CIDRS", ",".join(WORKER_NETWORKS))
    monkeypatch.setenv("IRONIC_INTERNAL_NTP_IPS", ",".join(WORKER_SOURCES))
    sources, networks = _ntp_policy_from_environment()
    assert sources == ["ntp.example.com"]
    assert networks == list(WORKER_NETWORKS)

    monkeypatch.setenv(
        "IRONIC_INTERNAL_NTP_IPS",
        ",".join(("10.20.0.10", "10.30.0.10", "10.40.0.10", "10.30.0.11")),
    )
    with pytest.raises(NtpAttestationError, match="TARGET_NTP_TRUSTED_POLICY_INVALID"):
        _ntp_policy_from_environment()
