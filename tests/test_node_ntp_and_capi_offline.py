"""Node chrony policy and air-gapped CAPI rendering contracts."""

from __future__ import annotations

import pytest

from apps.eph_agent.capi_renderer import render_capi_metal3_manifests
from apps.eph_agent.metal3_skill import Metal3SkillError
from apps.eph_agent.ntp_policy import render_chrony_config, render_chrony_script
from apps.target_agent.ntp_policy import (
    NtpPolicyError,
    render_control_plane_chrony_config,
    render_control_plane_chrony_pre_kubeadm_command,
    render_worker_chrony_config,
    render_worker_chrony_pre_kubeadm_command,
    validate_worker_ntp_sources,
)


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
    assert "apt-get install" not in script
    assert "allow 10.20.0.0/24" in script
    assert "UDP/123" in script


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
