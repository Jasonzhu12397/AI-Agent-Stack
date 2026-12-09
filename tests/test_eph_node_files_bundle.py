from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path

import pytest
import yaml

from packages.os_image_factory import (
    OsImageError,
    _containerd_config,
    load_profiles,
    resolve_node_files_source,
)

BUNDLE = Path("deploy/node-files/eph")
FORBIDDEN_SUSE_TOKENS = (
    "zypper",
    "YaST",
    "/etc/pki/trust/anchors",
    "/etc/docker-distribution",
    "nodeagent~uds",
)


def _manifest() -> dict:
    return yaml.safe_load((BUNDLE / "manifest.yaml").read_text(encoding="utf-8"))


def test_eph_profile_requires_the_reviewed_ubuntu_bundle() -> None:
    profile = load_profiles()["profiles"]["eph-live"]
    assert profile["node_files"] == {
        "install_path": "/node_files",
        "required": True,
        "default_dir": "deploy/node-files/eph",
    }


def test_default_bundle_resolves_without_an_upload(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("OS_IMAGE_NODE_FILES", raising=False)
    source = resolve_node_files_source(load_profiles()["profiles"]["eph-live"])
    assert source is not None
    assert source.resolve() == BUNDLE.resolve()
    assert (source / "manifest.yaml").is_file()


def test_default_bundle_rejects_symlinks(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    profile = json.loads(json.dumps(load_profiles()["profiles"]["eph-live"]))
    profile["node_files"]["default_dir"] = None
    bundle = tmp_path / "bundle"
    bundle.mkdir()
    (bundle / "manifest.yaml").write_text("stages: []\n", encoding="utf-8")
    (bundle / "preinit.sh").write_text("#!/bin/bash\n", encoding="utf-8")
    os.symlink("/etc/passwd", bundle / "leak")
    monkeypatch.setenv("OS_IMAGE_NODE_FILES", str(bundle))
    with pytest.raises(OsImageError) as raised:
        resolve_node_files_source(profile)
    assert raised.value.code == "OS_IMAGE_NODE_FILES_SYMLINK_FORBIDDEN:leak"


def test_manifest_stages_cover_the_ubuntu_bootstrap_pipeline() -> None:
    manifest = _manifest()
    assert manifest["bundle_dir"] == "/node_files"
    stages = manifest["stages"]
    assert [stage["script"] for stage in stages] == [
        "preinit.sh",
        "configure-network.sh",
        "configure-registry.sh",
        "configure-kubeadm.sh",
        "start-management-cluster.sh",
        "start-eph-runtime.sh",
        "keepalived.sh",
        "image-httpd.sh",
        "finalize.sh",
    ]
    phases = [stage["phase"] for stage in stages]
    assert phases == sorted(
        phases, key=["preinit", "prekubeadm", "postkubeadm", "finalize"].index
    )
    preflight = manifest["preflight"]
    assert {"kubeadm", "kubelet", "containerd"} <= set(preflight["commands"])
    assert preflight["paths"] == ["/node_files"]


def test_every_script_is_executable_and_digest_pinned() -> None:
    manifest = _manifest()
    checksums = manifest["checksums"]
    scripts = sorted(path.name for path in BUNDLE.glob("*.sh"))
    assert set(scripts) == set(checksums)
    for name in scripts:
        path = BUNDLE / name
        assert path.stat().st_mode & 0o111, name
        assert path.read_text(encoding="utf-8").startswith("#!/usr/bin/env bash\n")
        assert "set -euo pipefail" in path.read_text(encoding="utf-8")
        assert hashlib.sha256(path.read_bytes()).hexdigest() == checksums[name]
    for stage in manifest["stages"]:
        assert (BUNDLE / stage["script"]).is_file()


def test_bundle_is_ubuntu_only_and_does_not_copy_vendor_specific_scripts() -> None:
    for script in BUNDLE.glob("*.sh"):
        body = script.read_text(encoding="utf-8")
        for token in FORBIDDEN_SUSE_TOKENS:
            assert token not in body, f"{script.name} contains {token}"


def test_containerd_uses_a_registry_certs_directory(tmp_path: Path) -> None:
    config = _containerd_config(tmp_path)
    assert 'config_path = "/etc/containerd/certs.d"' in config
    assert "SystemdCgroup = true" in config
