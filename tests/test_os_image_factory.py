from __future__ import annotations

import json
from pathlib import Path

import pytest

from packages.os_image_factory import (
    OsImageError,
    build_plan,
    load_images,
    load_profiles,
    profile_digest,
    release_manifest,
    render_postflight_script,
)


def test_every_profile_is_ubuntu_and_pins_build_time_components() -> None:
    document = load_profiles()
    assert document["supported_os_families"] == ["ubuntu"]
    for name, profile in document["profiles"].items():
        assert profile["cloud_init"]["identity_injection"] == "boot-time"
        assert profile["cloud_init"]["forbidden_baked_paths"]
        assert profile["required_binaries"]
        assert profile["required_services"]
        assert profile_digest(profile) == profile_digest(profile)
        assert name


def test_default_target_plan_bakes_kubernetes_and_installs_nothing_at_boot() -> None:
    plan = build_plan("target-node")
    assert plan["boot_installs_packages"] is False
    assert plan["base_image"]["codename"] == "noble"
    assert plan["base_image"]["sha256"]
    for binary in ("kubeadm", "kubelet", "kubectl", "containerd", "runc", "crictl", "cni-plugins"):
        assert binary in plan["binaries"]
    versions = {
        name: spec["version"]
        for name, spec in plan["binaries"].items()
        if name in {"kubeadm", "kubelet", "kubectl"}
    }
    assert set(versions.values()) == {"v1.37.2"}


def test_kubevirt_node_plan_reuses_the_same_prebaked_guest_image() -> None:
    plan = build_plan("kubevirt-node")
    assert plan["artifact"]["format"] == "qcow2"
    assert "qemu-guest-agent" in plan["packages"]
    assert "qemu-ga" in plan["required_binaries"]
    assert "qemu-guest-agent" in plan["required_services"]


def test_eph_live_plan_has_no_identity_and_bakes_runtime() -> None:
    plan = build_plan("eph-live")
    assert plan["artifact"]["format"] == "iso"
    assert plan["artifact"]["boot"] == "live-ram"
    assert plan["base_image"] is None
    assert plan["binaries"]["kubeadm"]["version"] == "v1.37.2"
    assert "/etc/ai-agent-studio/eph-bootstrap" in plan["cloud_init"]["forbidden_baked_paths"]


def test_postflight_fails_if_the_image_missing_runtime_or_tries_packages() -> None:
    profile = load_profiles()["profiles"]["target-node"]
    script = render_postflight_script(profile)
    for binary in ("kubeadm", "kubelet", "containerd", "runc", "crictl"):
        assert f"command -v {binary}" in script
    assert "apt-get" not in script
    assert "test ! -e" in script


def test_profiles_refuse_embedded_identity(tmp_path: Path) -> None:
    document = json.loads((Path("deploy/os-image/profiles.json")).read_text(encoding="utf-8"))
    document["profiles"]["target-node"]["cloud_init"]["kubeconfig"] = "/tmp/admin.conf"
    path = tmp_path / "profiles.json"
    path.write_text(json.dumps(document), encoding="utf-8")
    with pytest.raises(OsImageError) as raised:
        load_profiles(path)
    assert raised.value.code.startswith("OS_IMAGE_BAKED_IDENTITY_FORBIDDEN")


def test_profiles_refuse_a_suse_profile_without_an_open_ubuntu_base(tmp_path: Path) -> None:
    document = json.loads((Path("deploy/os-image/profiles.json")).read_text(encoding="utf-8"))
    document["supported_os_families"] = ["suse"]
    path = tmp_path / "profiles.json"
    path.write_text(json.dumps(document), encoding="utf-8")
    with pytest.raises(OsImageError) as raised:
        load_profiles(path)
    assert raised.value.code == "OS_IMAGE_ONLY_OPEN_UBUNTU_SUPPORTED"


def test_release_manifest_records_artifact_and_binary_digests(tmp_path: Path) -> None:
    artifact = tmp_path / "target-node.qcow2"
    artifact.write_bytes(b"qcow2-placeholder")
    manifest = release_manifest("target-node", artifact)
    assert manifest["artifact"]["sha256"]
    assert manifest["artifact"]["format"] == "qcow2"
    assert manifest["binaries"]["kubeadm"]["version"] == "v1.37.2"
    assert manifest["component_checks"]["cloud_init_installs_packages"] is False


def test_images_manifest_keeps_every_os_binary_locked() -> None:
    binaries = load_images()["binaries"]
    for name in ("kubeadm", "kubelet", "containerd", "runc", "crictl", "cni-plugins"):
        assert binaries[name]["sha256"]
        assert binaries[name]["url"].startswith("https://")
