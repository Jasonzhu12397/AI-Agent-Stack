"""Offline OS image build for the independent control-plane image builder."""

from __future__ import annotations

import os
import shutil
from collections.abc import Callable
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

from packages.os_image_factory import (
    ASSETS_DIR,
    OUTPUT_DIR,
    OsImageError,
    build_image,
    fetch_assets,
)

PROFILE_ROLES: dict[str, str] = {
    "eph-live": "eph",
    "target-node": "target",
    "kubevirt-node": "target",
    "kubevirt-guest": "target",
}
ENVIRONMENT_KEYS = (
    "OS_IMAGE_NODE_FILES",
    "OS_IMAGE_REGISTRY_BUNDLE",
    "OS_IMAGE_SIGNING_KEY",
    "OS_IMAGE_PUBLISH_DIR",
    "OS_IMAGE_PUBLIC_BASE_URL",
)


class OsImageBuildError(ValueError):
    def __init__(self, code: str, *, side_effects: bool = False) -> None:
        super().__init__(code)
        self.code = code
        self.side_effects = side_effects


def profiles_for_role(role: str) -> tuple[str, ...]:
    return tuple(name for name, allowed in PROFILE_ROLES.items() if allowed == role)


def _optional_dir(payload: dict[str, Any], key: str) -> str | None:
    value = str(payload.get(key) or "").strip()
    if not value:
        return None
    path = Path(value)
    if not path.is_absolute() or not path.is_dir():
        raise OsImageBuildError(f"OS_IMAGE_BUILD_{key.upper()}_INVALID")
    return str(path)


def _optional_url(payload: dict[str, Any], key: str) -> str | None:
    value = str(payload.get(key) or "").strip()
    if not value:
        return None
    parsed = urlsplit(value)
    insecure = parsed.username or parsed.password
    if parsed.scheme not in {"http", "https"} or not parsed.netloc or insecure:
        raise OsImageBuildError(f"OS_IMAGE_BUILD_{key.upper()}_INVALID")
    return value.rstrip("/")


def _optional_file(payload: dict[str, Any], key: str) -> str | None:
    value = str(payload.get(key) or "").strip()
    if not value:
        return None
    path = Path(value)
    if not path.is_absolute() or not path.is_file():
        raise OsImageBuildError(f"OS_IMAGE_BUILD_{key.upper()}_INVALID")
    return str(path)


def _environment_dir(key: str) -> str | None:
    value = os.environ.get(key, "").strip()
    if not value:
        return None
    path = Path(value)
    if not path.is_absolute() or not path.is_dir():
        raise OsImageBuildError(f"OS_IMAGE_BUILD_{key.lower()}_INVALID")
    return str(path)


def _environment_url(key: str) -> str | None:
    value = os.environ.get(key, "").strip()
    if not value:
        return None
    parsed = urlsplit(value)
    insecure = parsed.username or parsed.password
    if parsed.scheme not in {"http", "https"} or not parsed.netloc or insecure:
        raise OsImageBuildError(f"OS_IMAGE_BUILD_{key.lower()}_INVALID")
    return value.rstrip("/")


def _publish_location(
    publish_dir: str | None, public_base_url: str | None
) -> tuple[str | None, str | None]:
    if publish_dir or public_base_url:
        publish_dir = publish_dir or _environment_dir("OS_IMAGE_PUBLISH_DIR")
        public_base_url = public_base_url or _environment_url("OS_IMAGE_PUBLIC_BASE_URL")
        if not publish_dir or not public_base_url:
            raise OsImageBuildError("OS_IMAGE_BUILD_PUBLISH_INCOMPLETE")
        return publish_dir, public_base_url
    environment_dir = _environment_dir("OS_IMAGE_PUBLISH_DIR")
    environment_url = _environment_url("OS_IMAGE_PUBLIC_BASE_URL")
    if environment_dir and environment_url:
        return environment_dir, environment_url
    return None, None


def validate_request(role: str, payload: dict[str, Any]) -> dict[str, Any]:
    if role not in {"eph", "target"}:
        raise OsImageBuildError("OS_IMAGE_BUILD_ROLE_INVALID")
    profile = str(payload.get("profile") or "").strip()
    if profile not in PROFILE_ROLES:
        raise OsImageBuildError("OS_IMAGE_BUILD_PROFILE_INVALID")
    if PROFILE_ROLES[profile] != role:
        raise OsImageBuildError("OS_IMAGE_BUILD_PROFILE_ROLE_MISMATCH")
    publish_dir = _optional_dir(payload, "publish_dir")
    public_base_url = _optional_url(payload, "public_base_url")
    publish_dir, public_base_url = _publish_location(publish_dir, public_base_url)
    image_url = _optional_url(payload, "image_url")
    if image_url and profile == "eph-live":
        raise OsImageBuildError("OS_IMAGE_BUILD_IMAGE_URL_UNSUPPORTED")
    return {
        "profile": profile,
        "image_url": image_url,
        "node_files_dir": _optional_dir(payload, "node_files_dir"),
        "registry_bundle": _optional_dir(payload, "registry_bundle"),
        "signing_key": _optional_file(payload, "signing_key"),
        "publish_dir": publish_dir,
        "public_base_url": public_base_url,
    }


def execute_os_image_build(
    role: str,
    payload: dict[str, Any],
    *,
    fetch: Callable[..., dict[str, Any]] = fetch_assets,
    build: Callable[..., dict[str, Any]] = build_image,
    assets_dir: Path | None = None,
    output_dir: Path | None = None,
) -> dict[str, Any]:
    request = validate_request(role, payload)
    assets_root = assets_dir or Path(os.environ.get("OS_IMAGE_ASSETS_DIR", ASSETS_DIR))
    output_root = output_dir or Path(os.environ.get("OS_IMAGE_OUTPUT_DIR", OUTPUT_DIR))
    profile = request["profile"]
    previous = {key: os.environ.get(key) for key in ENVIRONMENT_KEYS}
    changed = False
    try:
        for payload_key, environment_key in (
            ("node_files_dir", "OS_IMAGE_NODE_FILES"),
            ("registry_bundle", "OS_IMAGE_REGISTRY_BUNDLE"),
            ("signing_key", "OS_IMAGE_SIGNING_KEY"),
            ("publish_dir", "OS_IMAGE_PUBLISH_DIR"),
            ("public_base_url", "OS_IMAGE_PUBLIC_BASE_URL"),
        ):
            value = request[payload_key]
            if value:
                os.environ[environment_key] = value
                changed = True
        if request["image_url"]:
            fetched = fetch(profile, assets_dir=assets_root, base_url=request["image_url"])
        else:
            fetched = fetch(profile, assets_dir=assets_root)
        manifest = build(
            profile,
            lock_path=assets_root / "lock.json",
            output_dir=output_root,
        )
    except OsImageError as exc:
        raise OsImageBuildError(exc.code, side_effects=changed) from exc
    except OSError as exc:
        raise OsImageBuildError("OS_IMAGE_BUILD_IO_FAILED", side_effects=changed) from exc
    finally:
        for key, value in previous.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value
    artifact = manifest.get("artifact") if isinstance(manifest.get("artifact"), dict) else {}
    published_url = None
    publish_dir = request["publish_dir"]
    if publish_dir:
        source = Path(str(artifact.get("path") or ""))
        if not source.is_file():
            raise OsImageBuildError("OS_IMAGE_ARTIFACT_MISSING")
        destination = Path(publish_dir) / source.name
        if source.resolve() != destination.resolve():
            shutil.copy2(source, destination)
        digest_path = destination.with_suffix(destination.suffix + ".sha256")
        digest_path.write_text(
            f"{artifact.get('sha256', '')}  {destination.name}\n", encoding="utf-8"
        )
        published_url = f"{request['public_base_url']}/{destination.name}"
    return {
        "available": True,
        "profile": profile,
        "role": role,
        "artifact": artifact,
        "image_url": published_url,
        "manifest_path": manifest.get("manifest_path"),
        "signature": manifest.get("signature"),
        "binaries": manifest.get("binaries", {}),
        "profile_sha256": fetched.get("profile_sha256"),
        "side_effects": True,
    }
