from __future__ import annotations

import os
from pathlib import Path

import pytest

import apps.eph_agent.main as eph_main
import apps.target_agent.main as target_main
from packages.agent_contracts import os_image_build as contract
from packages.agent_contracts.os_image_build import (
    OsImageBuildError,
    execute_os_image_build,
    profiles_for_role,
    validate_request,
)


def test_profiles_are_split_between_eph_and_target() -> None:
    assert profiles_for_role("eph") == ("eph-live",)
    assert set(profiles_for_role("target")) == {
        "target-node",
        "kubevirt-node",
        "kubevirt-guest",
    }
    with pytest.raises(OsImageBuildError) as error:
        validate_request("target", {"profile": "eph-live"})
    assert error.value.code == "OS_IMAGE_BUILD_PROFILE_ROLE_MISMATCH"


def test_build_restores_environment_and_returns_release_manifest(tmp_path, monkeypatch) -> None:
    key = "OS_IMAGE_NODE_FILES"
    monkeypatch.setenv(key, "/pre-existing/node-files")
    request = {
        "profile": "target-node",
        "node_files_dir": str(tmp_path),
    }
    seen: dict[str, object] = {}

    def fake_fetch(profile: str, *, assets_dir: Path) -> dict[str, object]:
        assert profile == "target-node"
        assert assets_dir == tmp_path / "assets"
        assert os.environ[key] == str(tmp_path)
        return {"profile_sha256": "a" * 64}

    def fake_build(profile: str, *, lock_path: Path, output_dir: Path) -> dict[str, object]:
        assert profile == "target-node"
        assert lock_path == tmp_path / "assets" / "lock.json"
        assert output_dir == tmp_path / "output"
        seen["built"] = True
        return {
            "artifact": {
                "path": str(tmp_path / "output" / "target-node.qcow2"),
                "sha256": "b" * 64,
                "format": "qcow2",
            },
            "manifest_path": str(tmp_path / "output" / "target-node.manifest.json"),
            "signature": {"sha256": "c" * 64},
            "binaries": {"kubelet": {"version": "v1.37.2", "sha256": "d" * 64}},
        }

    result = execute_os_image_build(
        "target",
        request,
        fetch=fake_fetch,
        build=fake_build,
        assets_dir=tmp_path / "assets",
        output_dir=tmp_path / "output",
    )
    assert result["available"] is True
    assert result["artifact"]["sha256"] == "b" * 64
    assert result["manifest_path"].endswith("target-node.manifest.json")
    assert seen["built"] is True
    assert os.environ[key] == "/pre-existing/node-files"


def test_build_publishes_artifact_and_returns_image_url(tmp_path) -> None:
    artifact = tmp_path / "output" / "target-node.qcow2"
    artifact.parent.mkdir()
    artifact.write_bytes(b"image")
    publish = tmp_path / "published"
    publish.mkdir()
    request = {
        "profile": "target-node",
        "publish_dir": str(publish),
        "public_base_url": "https://images.example.test/boot",
    }

    def fake_build(profile: str, *, lock_path: Path, output_dir: Path) -> dict[str, object]:
        return {
            "artifact": {"path": str(artifact), "sha256": "b" * 64, "format": "qcow2"},
            "manifest_path": str(artifact.parent / "target-node.manifest.json"),
        }

    result = execute_os_image_build(
        "target",
        request,
        fetch=lambda *args, **kwargs: {"profile_sha256": "a" * 64},
        build=fake_build,
        assets_dir=tmp_path / "assets",
        output_dir=tmp_path / "output",
    )
    assert result["image_url"] == "https://images.example.test/boot/target-node.qcow2"
    assert (publish / "target-node.qcow2").read_bytes() == b"image"
    assert (publish / "target-node.qcow2.sha256").is_file()


def test_build_uses_the_agent_image_publish_defaults(tmp_path, monkeypatch) -> None:
    artifact = tmp_path / "output" / "target-node.qcow2"
    artifact.parent.mkdir()
    artifact.write_bytes(b"image")
    publish = tmp_path / "published"
    publish.mkdir()
    monkeypatch.setenv("OS_IMAGE_PUBLISH_DIR", str(publish))
    monkeypatch.setenv("OS_IMAGE_PUBLIC_BASE_URL", "https://images.example.test/boot")

    def fake_build(profile: str, *, lock_path: Path, output_dir: Path) -> dict[str, object]:
        return {
            "artifact": {"path": str(artifact), "sha256": "c" * 64, "format": "qcow2"},
            "manifest_path": str(artifact.parent / "target-node.manifest.json"),
        }

    result = execute_os_image_build(
        "target",
        {"profile": "target-node"},
        fetch=lambda *args, **kwargs: {"profile_sha256": "a" * 64},
        build=fake_build,
        assets_dir=tmp_path / "assets",
        output_dir=tmp_path / "output",
    )
    assert result["image_url"] == "https://images.example.test/boot/target-node.qcow2"
    assert (publish / "target-node.qcow2").is_file()


def test_build_rejects_incomplete_publish_configuration() -> None:
    with pytest.raises(OsImageBuildError) as error:
        validate_request(
            "target",
            {"profile": "target-node", "public_base_url": "https://images.example.test"},
        )
    assert error.value.code == "OS_IMAGE_BUILD_PUBLISH_INCOMPLETE"


def test_build_rejects_relative_node_files_path() -> None:
    with pytest.raises(OsImageBuildError) as error:
        validate_request("target", {"profile": "target-node", "node_files_dir": "relative"})
    assert error.value.code == "OS_IMAGE_BUILD_NODE_FILES_DIR_INVALID"


def test_target_and_eph_agents_expose_the_build_action(monkeypatch) -> None:
    assert "target.os_image.build" in target_main.CAPABILITIES
    assert "eph.os_image.build" in eph_main.CAPABILITIES

    monkeypatch.setattr(
        target_main,
        "execute_os_image_build",
        lambda role, payload: {"available": True, "profile": payload["profile"], "role": role},
    )
    outcome = target_main.execute(
        {"action": "target.os_image.build", "payload": {"profile": "kubevirt-node"}}
    )
    assert outcome["status"] == "succeeded"
    assert outcome["output"]["role"] == "target"

    monkeypatch.setattr(
        eph_main,
        "execute_os_image_build",
        lambda role, payload: {"available": True, "profile": payload["profile"], "role": role},
    )
    outcome = eph_main.execute({"action": "eph.os_image.build", "payload": {"profile": "eph-live"}})
    assert outcome["status"] == "succeeded"
    assert outcome["output"]["role"] == "eph"


def test_factory_error_is_reported_without_claiming_availability(monkeypatch) -> None:
    def failing_build(*args, **kwargs):
        raise contract.OsImageError("OS_IMAGE_NODE_FILES_NOT_PROVIDED")

    monkeypatch.setattr(contract, "build_image", failing_build)
    with pytest.raises(OsImageBuildError) as error:
        execute_os_image_build(
            "target",
            {"profile": "target-node"},
            fetch=lambda *args, **kwargs: {},
            build=failing_build,
        )
    assert error.value.code == "OS_IMAGE_NODE_FILES_NOT_PROVIDED"


def test_target_build_honours_the_official_ubuntu_image_url(tmp_path) -> None:
    seen: dict[str, object] = {}

    def fake_fetch(
        profile: str, *, assets_dir: Path, base_url: str | None = None
    ) -> dict[str, object]:
        seen["base_url"] = base_url
        return {"profile_sha256": "a" * 64}

    execute_os_image_build(
        "target",
        {
            "profile": "target-node",
            "image_url": "https://cloud-images.ubuntu.com/noble/current/noble-server-cloudimg-amd64.img",
        },
        fetch=fake_fetch,
        build=lambda profile, *, lock_path, output_dir: {
            "artifact": {"path": str(tmp_path / "image"), "sha256": "b" * 64, "format": "qcow2"},
            "manifest_path": str(tmp_path / "manifest.json"),
        },
        assets_dir=tmp_path / "assets",
        output_dir=tmp_path / "output",
    )
    assert seen["base_url"] == "https://cloud-images.ubuntu.com/noble/current/noble-server-cloudimg-amd64.img"


def test_eph_live_build_rejects_a_base_image_override() -> None:
    with pytest.raises(OsImageBuildError) as error:
        validate_request(
            "eph",
            {"profile": "eph-live", "image_url": "https://cloud-images.ubuntu.com/noble/current/noble-server-cloudimg-amd64.img"},
        )
    assert error.value.code == "OS_IMAGE_BUILD_IMAGE_URL_UNSUPPORTED"
