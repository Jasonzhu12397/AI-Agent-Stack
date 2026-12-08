from __future__ import annotations

import json
import subprocess
from pathlib import Path

import pytest

import apps.eph_agent.main as eph_main
import apps.target_agent.main as target_main
from packages.agent_contracts.pod_image_build import (
    PodImageBuildError,
    execute_pod_image_build,
    validate_request,
)


def test_pod_build_rejects_mutable_tag_and_relative_output(tmp_path) -> None:
    with pytest.raises(PodImageBuildError) as error:
        validate_request({"registry": "10.0.0.10:5000", "image_tag": "latest"})
    assert error.value.code == "POD_IMAGE_BUILD_TAG_INVALID"
    with pytest.raises(PodImageBuildError) as error:
        validate_request(
            {
                "registry": "10.0.0.10:5000",
                "image_tag": "2026.12.08-rc1",
                "output_dir": "relative",
            }
        )
    assert error.value.code == "POD_IMAGE_BUILD_OUTPUT_DIR_INVALID"


def test_pod_build_records_digest_pinned_references(tmp_path) -> None:
    output = tmp_path / "dist"

    def fake_runner(command, **kwargs):
        assert "python" in Path(command[0]).name
        assert command[1].endswith("build_agents.py")
        assert kwargs["env"]["IMAGE_TAG"] == "2026.12.08-rc1"
        assert kwargs["env"]["KUBECTL_VERSION"].startswith("v1.")
        assert kwargs["env"]["CLUSTERCTL_SHA256_AMD64"]
        output.mkdir(parents=True, exist_ok=True)
        for name in ("cloud-control-agent", "eph-agent", "target-agent"):
            (output / f"{name}.tar").write_bytes(b"archive")
            (output / f"{name}.metadata.json").write_text(
                json.dumps({"containerimage.digest": "sha256:" + "a" * 64}),
                encoding="utf-8",
            )
        return subprocess.CompletedProcess(command, 0, "", "")

    result = execute_pod_image_build(
        {
            "registry": "10.0.0.10:5000",
            "image_tag": "2026.12.08-rc1",
            "output_dir": str(output),
        },
        runner=fake_runner,
    )
    assert result["available"] is True
    assert set(result["images"]) == {"cloud-control-agent", "eph-agent", "target-agent"}
    assert result["images"]["eph-agent"]["reference"].startswith(
        "10.0.0.10:5000/ai-agent-eph-agent@sha256:"
    )
    manifest = json.loads(Path(result["manifest_path"]).read_text(encoding="utf-8"))
    assert manifest["image_tag"] == "2026.12.08-rc1"
    assert manifest["platform"] == "linux/amd64"


def test_pod_build_uses_registry_digest_after_push(tmp_path) -> None:
    output = tmp_path / "dist"

    def fake_runner(command, **kwargs):
        assert kwargs["env"]["PUSH_IMAGES"] == "true"
        output.mkdir(parents=True, exist_ok=True)
        lines = []
        for name in ("cloud-control-agent", "eph-agent", "target-agent"):
            (output / f"{name}.tar").write_bytes(b"archive")
            (output / f"{name}.metadata.json").write_text(
                json.dumps({"containerimage.digest": "sha256:" + "b" * 64}),
                encoding="utf-8",
            )
            variable = name.upper().replace("-", "_")
            repository = f"10.0.0.10:5000/ai-agent-{name}"
            lines.append(f"{variable}_IMAGE_REF={repository}@sha256:{'c' * 64}")
        return subprocess.CompletedProcess(command, 0, "\n".join(lines), "")

    result = execute_pod_image_build(
        {
            "registry": "10.0.0.10:5000",
            "image_tag": "2026.12.08-rc1",
            "output_dir": str(output),
            "push": True,
        },
        runner=fake_runner,
    )
    assert result["pushed"] is True
    assert result["images"]["target-agent"]["digest"] == "sha256:" + "c" * 64
    manifest = json.loads(Path(result["manifest_path"]).read_text(encoding="utf-8"))
    assert manifest["pushed"] is True


def test_pod_build_failure_is_explicit(tmp_path) -> None:
    def failing_runner(command, **kwargs):
        return subprocess.CompletedProcess(command, 1, "", "BUILD_FAILED")

    with pytest.raises(PodImageBuildError) as error:
        execute_pod_image_build(
            {"registry": "10.0.0.10:5000", "image_tag": "2026.12.08-rc1"},
            runner=failing_runner,
        )
    assert error.value.code.startswith("POD_IMAGE_BUILD_FAILED")
    assert error.value.side_effects is True


def test_agents_expose_the_pod_build_action(monkeypatch) -> None:
    assert "target.pod_image.build" in target_main.CAPABILITIES
    assert "eph.pod_image.build" in eph_main.CAPABILITIES
    monkeypatch.setattr(
        target_main,
        "execute_pod_image_build",
        lambda payload: {"available": True, "images": {}, "side_effects": True},
    )
    outcome = target_main.execute(
        {"action": "target.pod_image.build", "payload": {"image_tag": "2026.12.08-rc1"}}
    )
    assert outcome["status"] == "succeeded"
    monkeypatch.setattr(
        eph_main,
        "execute_pod_image_build",
        lambda payload: {"available": True, "images": {}, "side_effects": True},
    )
    outcome = eph_main.execute(
        {"action": "eph.pod_image.build", "payload": {"image_tag": "2026.12.08-rc1"}}
    )
    assert outcome["status"] == "succeeded"
