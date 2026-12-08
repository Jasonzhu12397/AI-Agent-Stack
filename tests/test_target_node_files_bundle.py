from __future__ import annotations

import hashlib
import re
from pathlib import Path

import pytest
import yaml

from packages.os_image_factory import load_profiles, resolve_node_files_source

BUNDLE = Path("deploy/node-files/target")
FORBIDDEN_SUSE_TOKENS = (
    "zypper",
    "YaST",
    "/etc/pki/trust/anchors",
    "/etc/docker-distribution",
    "wicked",
    "nodeagent~uds",
)


def _manifest() -> dict:
    return yaml.safe_load((BUNDLE / "manifest.yaml").read_text(encoding="utf-8"))


def test_target_profile_requires_the_reviewed_ubuntu_bundle() -> None:
    profile = load_profiles()["profiles"]["target-node"]
    assert profile["node_files"] == {
        "install_path": "/node_files",
        "required": True,
        "default_dir": "deploy/node-files/target",
    }


def test_target_default_bundle_resolves_without_an_upload(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.delenv("OS_IMAGE_NODE_FILES", raising=False)
    source = resolve_node_files_source(load_profiles()["profiles"]["target-node"])
    assert source is not None
    assert source.resolve() == BUNDLE.resolve()
    assert (source / "manifest.yaml").is_file()


def test_target_manifest_covers_the_capi_node_pipeline() -> None:
    manifest = _manifest()
    assert manifest["bundle_dir"] == "/node_files"
    stages = manifest["stages"]
    assert [stage["script"] for stage in stages] == [
        "preinit.sh",
        "configure-network.sh",
        "configure-registry.sh",
        "configure-runtime.sh",
        "wait-join.sh",
        "finalize.sh",
    ]
    phases = [stage["phase"] for stage in stages]
    assert phases == sorted(
        phases, key=["preinit", "prekubeadm", "postkubeadm", "finalize"].index
    )
    preflight = manifest["preflight"]
    assert {"kubelet", "containerd"} <= set(preflight["commands"])
    assert preflight["paths"] == ["/node_files"]


def test_target_scripts_are_executable_and_digest_pinned() -> None:
    manifest = _manifest()
    checksums = manifest["checksums"]
    scripts = sorted(path.name for path in BUNDLE.glob("*.sh"))
    assert set(scripts) == set(checksums)
    for name in scripts:
        path = BUNDLE / name
        assert path.stat().st_mode & 0o111, name
        body = path.read_text(encoding="utf-8")
        assert body.startswith("#!/usr/bin/env bash\n")
        assert "set -euo pipefail" in body
        assert hashlib.sha256(path.read_bytes()).hexdigest() == checksums[name]
    for stage in manifest["stages"]:
        assert (BUNDLE / stage["script"]).is_file()


def test_target_bundle_is_ubuntu_only() -> None:
    for script in BUNDLE.glob("*.sh"):
        body = script.read_text(encoding="utf-8")
        for token in FORBIDDEN_SUSE_TOKENS:
            assert token not in body, f"{script.name} contains {token}"


def test_target_bundle_never_runs_kubeadm_init_or_join() -> None:
    command = re.compile(r"(?m)^\s*(?:sudo\s+)?kubeadm\s+(?:init|join)\b")
    for script in BUNDLE.glob("*.sh"):
        assert command.search(script.read_text(encoding="utf-8")) is None, script.name
