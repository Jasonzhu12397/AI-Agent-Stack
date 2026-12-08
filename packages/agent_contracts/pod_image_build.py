"""Build the three Agent Pod images from a console command."""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
from collections.abc import Callable
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
BUILD_SCRIPT = ROOT / "deploy" / "agents" / "build_agents.py"
IMAGES_PATH = ROOT / "deploy" / "offline" / "images.json"
DEFAULT_OUTPUT = ROOT / "deploy" / "agents" / "dist"
IMAGES = ("cloud-control-agent", "eph-agent", "target-agent")
_REGISTRY = re.compile(r"^[A-Za-z0-9._:-]+(/[A-Za-z0-9._-]+)*$")
_TAG = re.compile(r"^[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}$")
_DIGEST = re.compile(r"^sha256:[a-f0-9]{64}$")


class PodImageBuildError(ValueError):
    def __init__(self, code: str, *, side_effects: bool = False) -> None:
        super().__init__(code)
        self.code = code
        self.side_effects = side_effects


def validate_request(payload: dict[str, Any]) -> dict[str, Any]:
    registry = str(payload.get("registry") or os.environ.get("EPH_LOCAL_REGISTRY") or "").strip()
    if registry.endswith("/"):
        registry = registry[:-1]
    if not _REGISTRY.match(registry):
        raise PodImageBuildError("POD_IMAGE_BUILD_REGISTRY_INVALID")
    tag = str(payload.get("image_tag") or os.environ.get("IMAGE_TAG") or "").strip()
    if not _TAG.match(tag) or tag == "latest":
        raise PodImageBuildError("POD_IMAGE_BUILD_TAG_INVALID")
    output_value = str(
        payload.get("output_dir")
        or os.environ.get("POD_IMAGE_OUTPUT_DIR")
        or DEFAULT_OUTPUT
    ).strip()
    output = Path(output_value)
    if not output.is_absolute():
        raise PodImageBuildError("POD_IMAGE_BUILD_OUTPUT_DIR_INVALID")
    push = payload.get("push", False)
    if not isinstance(push, bool):
        raise PodImageBuildError("POD_IMAGE_BUILD_PUSH_INVALID")
    return {
        "registry": registry,
        "image_tag": tag,
        "output_dir": output,
        "push": push,
    }


def _lock_versions() -> dict[str, str]:
    document = json.loads(IMAGES_PATH.read_text(encoding="utf-8"))
    binaries = document.get("binaries") or {}
    kubectl = binaries.get("kubectl") or {}
    clusterctl = binaries.get("clusterctl") or {}
    return {
        "KUBECTL_VERSION": str(kubectl.get("version") or ""),
        "KUBECTL_SHA256_AMD64": str(kubectl.get("sha256") or ""),
        "CLUSTERCTL_VERSION": str(clusterctl.get("version") or ""),
        "CLUSTERCTL_SHA256_AMD64": str(clusterctl.get("sha256") or ""),
    }


def _pushed_digests(
    stdout: str,
    repositories: dict[str, str],
) -> dict[str, str]:
    names = {name.upper().replace("-", "_"): name for name in repositories}
    digests: dict[str, str] = {}
    for line in stdout.splitlines():
        key, separator, value = line.partition("_IMAGE_REF=")
        if not separator or key not in names:
            continue
        repository, at, digest = value.partition("@")
        if repository != repositories[names[key]] or not at or not _DIGEST.match(digest):
            continue
        digests[names[key]] = digest
    return digests


def execute_pod_image_build(
    payload: dict[str, Any],
    *,
    runner: Callable[..., subprocess.CompletedProcess[str]] = subprocess.run,
    script: Path = BUILD_SCRIPT,
) -> dict[str, Any]:
    request = validate_request(payload)
    if not script.is_file():
        raise PodImageBuildError("POD_IMAGE_BUILD_SCRIPT_MISSING")
    output_dir: Path = request["output_dir"]
    output_dir.mkdir(parents=True, exist_ok=True)
    versions = _lock_versions()
    if not all(versions.values()):
        raise PodImageBuildError("POD_IMAGE_BUILD_VERSION_LOCK_INVALID")
    registry: str = request["registry"]
    repositories = {name: f"{registry}/ai-agent-{name}" for name in IMAGES}
    environment = {
        **os.environ,
        "IMAGE_TAG": request["image_tag"],
        "IMAGE_OUTPUT_DIR": str(output_dir),
        "PLATFORMS": "linux/amd64",
        "CLOUD_CONTROL_IMAGE_REPOSITORY": repositories["cloud-control-agent"],
        "EPH_AGENT_IMAGE_REPOSITORY": repositories["eph-agent"],
        "TARGET_AGENT_IMAGE_REPOSITORY": repositories["target-agent"],
        "PUSH_IMAGES": "true" if request["push"] else "false",
        **versions,
    }
    result = runner(
        [sys.executable, str(script)],
        cwd=ROOT,
        env=environment,
        capture_output=True,
        text=True,
        timeout=1800,
        check=False,
    )
    if result.returncode != 0:
        detail = (result.stderr or result.stdout or "").strip().splitlines()
        code = "POD_IMAGE_BUILD_FAILED"
        if detail:
            code = f"POD_IMAGE_BUILD_FAILED:{detail[-1][:200]}"
        raise PodImageBuildError(code, side_effects=True)
    pushed_digests = _pushed_digests(result.stdout, repositories)
    if request["push"] and set(pushed_digests) != set(IMAGES):
        raise PodImageBuildError("POD_IMAGE_BUILD_PUSH_REFERENCE_MISSING", side_effects=True)
    images: dict[str, Any] = {}
    for name in IMAGES:
        metadata_path = output_dir / f"{name}.metadata.json"
        archive_path = output_dir / f"{name}.tar"
        if not metadata_path.is_file() or not archive_path.is_file():
            raise PodImageBuildError(f"POD_IMAGE_BUILD_OUTPUT_MISSING:{name}", side_effects=True)
        metadata = json.loads(metadata_path.read_text(encoding="utf-8"))
        digest = str(metadata.get("containerimage.digest") or "")
        if not _DIGEST.match(digest):
            raise PodImageBuildError(f"POD_IMAGE_BUILD_DIGEST_INVALID:{name}", side_effects=True)
        images[name] = {
            "reference": f"{repositories[name]}@{pushed_digests.get(name, digest)}",
            "digest": pushed_digests.get(name, digest),
            "archive": str(archive_path),
            "metadata": str(metadata_path),
        }
    manifest = {
        "schema_version": 1,
        "image_tag": request["image_tag"],
        "registry": registry,
        "platform": "linux/amd64",
        "pushed": request["push"],
        "built_at": datetime.now(UTC).isoformat(),
        "images": images,
    }
    manifest_path = output_dir / "pod-images.manifest.json"
    manifest_path.write_text(
        json.dumps(manifest, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
    )
    return {
        "available": True,
        "image_tag": request["image_tag"],
        "registry": registry,
        "images": images,
        "manifest_path": str(manifest_path),
        "pushed": request["push"],
        "side_effects": True,
    }
