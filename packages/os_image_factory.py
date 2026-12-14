"""Build, verify and release the EPH, Target and KubeVirt guest OS images.

The factory separates two layers:

* build time bakes the operating system, runtime binaries, Kubernetes node
  components, CNI plugins and reviewed ``/node_files`` into an artifact;
* boot time injects only node identity, network, NTP, certificates and cluster
  registration through cloud-init or CAPI.

Nothing in this module installs packages or downloads at boot. It is a build
machine tool, and every downloaded byte is pinned by SHA256 in the lock file.
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import subprocess
import tempfile
import urllib.request
from collections.abc import Callable
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
PROFILES_PATH = ROOT / "deploy" / "os-image" / "profiles.json"
IMAGES_PATH = ROOT / "deploy" / "offline" / "images.json"
ASSETS_DIR = ROOT / "deploy" / "os-image" / "assets"
OUTPUT_DIR = ROOT / "deploy" / "os-image" / "output"

PROFILE_KEYS = {
    "description",
    "kind",
    "builder",
    "base_image",
    "apt_sources",
    "packages",
    "binaries",
    "required_binaries",
    "required_modules",
    "required_services",
    "artifact",
    "cloud_init",
    "node_files",
}
FORBIDDEN_BAKED_KEYS = {
    "identity",
    "kubeconfig",
    "client_certificate",
    "private_key",
    "token",
    "password",
    "bootstrap_json",
}
KUBERNETES_BINARIES = ("kubeadm", "kubelet", "kubectl")
_NAME = re.compile(r"^[a-z0-9][a-z0-9-]{0,62}$")
_BASE_NAME = re.compile(r"^[a-z0-9][a-z0-9.-]{0,62}$")
_SHA256 = re.compile(r"^[a-f0-9]{64}$")


class OsImageError(ValueError):
    def __init__(self, code: str) -> None:
        super().__init__(code)
        self.code = code


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _json(path: Path, code: str) -> dict[str, Any]:
    try:
        document = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        raise OsImageError(code) from exc
    if not isinstance(document, dict):
        raise OsImageError(code)
    return document


def load_images(path: Path = IMAGES_PATH) -> dict[str, Any]:
    document = _json(path, "OS_IMAGE_BINARY_MANIFEST_INVALID")
    binaries = document.get("binaries")
    if not isinstance(binaries, dict) or not binaries:
        raise OsImageError("OS_IMAGE_BINARY_MANIFEST_INVALID")
    for name, spec in binaries.items():
        if not _NAME.match(str(name)):
            raise OsImageError("OS_IMAGE_BINARY_NAME_INVALID")
        if not isinstance(spec, dict) or set(spec) != {"version", "url", "sha256"}:
            raise OsImageError("OS_IMAGE_BINARY_ENTRY_INVALID")
        if not _SHA256.match(str(spec["sha256"])):
            raise OsImageError("OS_IMAGE_BINARY_DIGEST_INVALID")
        if not str(spec["url"]).startswith("https://"):
            raise OsImageError("OS_IMAGE_BINARY_URL_INSECURE")
    return document


def _scan_embedded_identity(value: Any, path: str) -> None:
    if isinstance(value, dict):
        for key, item in value.items():
            normalized = str(key).lower().replace("-", "_")
            if normalized in FORBIDDEN_BAKED_KEYS:
                raise OsImageError(f"OS_IMAGE_BAKED_IDENTITY_FORBIDDEN:{path}.{key}")
            _scan_embedded_identity(item, f"{path}.{key}")
    elif isinstance(value, list):
        for index, item in enumerate(value):
            _scan_embedded_identity(item, f"{path}[{index}]")


def _text_list(value: Any, code: str) -> list[str]:
    if not isinstance(value, list) or not value:
        raise OsImageError(code)
    for item in value:
        if not isinstance(item, str) or not item.strip():
            raise OsImageError(code)
    return value


def load_profiles(
    path: Path = PROFILES_PATH, images: dict[str, Any] | None = None
) -> dict[str, Any]:
    document = _json(path, "OS_IMAGE_PROFILES_INVALID")
    if set(document) != {
        "schema_version",
        "supported_os_families",
        "default_profile",
        "base_images",
        "profiles",
    }:
        raise OsImageError("OS_IMAGE_PROFILES_INVALID")
    if document["schema_version"] != 1:
        raise OsImageError("OS_IMAGE_PROFILES_INVALID")
    families = _text_list(document["supported_os_families"], "OS_IMAGE_PROFILES_INVALID")
    if families != ["ubuntu"]:
        raise OsImageError("OS_IMAGE_ONLY_OPEN_UBUNTU_SUPPORTED")
    base_images = document["base_images"]
    if not isinstance(base_images, dict) or not base_images:
        raise OsImageError("OS_IMAGE_BASE_IMAGES_INVALID")
    for name, base in base_images.items():
        if not _BASE_NAME.match(str(name)) or not isinstance(base, dict):
            raise OsImageError("OS_IMAGE_BASE_IMAGES_INVALID")
        required = {"family", "release", "codename", "arch", "url", "sha256", "format"}
        if set(base) != required:
            raise OsImageError("OS_IMAGE_BASE_IMAGES_INVALID")
        if base["family"] not in families:
            raise OsImageError("OS_IMAGE_BASE_IMAGE_FAMILY_UNSUPPORTED")
        if not _SHA256.match(str(base["sha256"])):
            raise OsImageError("OS_IMAGE_BASE_IMAGE_DIGEST_INVALID")
        if not str(base["url"]).startswith("https://"):
            raise OsImageError("OS_IMAGE_BASE_IMAGE_URL_INSECURE")
        if base["format"] not in {"qcow2", "iso"}:
            raise OsImageError("OS_IMAGE_BASE_IMAGE_FORMAT_INVALID")
    profiles = document["profiles"]
    if not isinstance(profiles, dict) or not profiles:
        raise OsImageError("OS_IMAGE_PROFILES_REQUIRED")
    if document["default_profile"] not in profiles:
        raise OsImageError("OS_IMAGE_DEFAULT_PROFILE_MISSING")
    binary_manifest = images if images is not None else load_images()
    for name, profile in profiles.items():
        if not _NAME.match(str(name)) or not isinstance(profile, dict):
            raise OsImageError("OS_IMAGE_PROFILE_NAME_INVALID")
        if set(profile) != PROFILE_KEYS:
            raise OsImageError(f"OS_IMAGE_PROFILE_FIELDS_INVALID:{name}")
        if profile["builder"] not in {"cloud-image", "live-build"}:
            raise OsImageError(f"OS_IMAGE_BUILDER_INVALID:{name}")
        if profile["kind"] not in {"disk-image", "live-iso"}:
            raise OsImageError(f"OS_IMAGE_KIND_INVALID:{name}")
        if profile["kind"] == "disk-image":
            if profile["builder"] != "cloud-image":
                raise OsImageError(f"OS_IMAGE_BUILDER_KIND_MISMATCH:{name}")
            if profile["base_image"] not in base_images:
                raise OsImageError(f"OS_IMAGE_BASE_IMAGE_MISSING:{name}")
            if base_images[profile["base_image"]]["format"] != "qcow2":
                raise OsImageError(f"OS_IMAGE_BASE_IMAGE_FORMAT_MISMATCH:{name}")
        elif profile["builder"] != "live-build":
            raise OsImageError(f"OS_IMAGE_BUILDER_KIND_MISMATCH:{name}")
        for package in _text_list(profile["packages"], f"OS_IMAGE_PACKAGES_INVALID:{name}"):
            if not _NAME.match(package) or package.startswith("-"):
                raise OsImageError(f"OS_IMAGE_PACKAGE_NAME_INVALID:{name}:{package}")
        if not isinstance(profile["apt_sources"], list) or not set(profile["apt_sources"]) <= {
            "main",
            "universe",
        }:
            raise OsImageError(f"OS_IMAGE_APT_SOURCE_FORBIDDEN:{name}")
        binaries = profile["binaries"]
        if not isinstance(binaries, list):
            raise OsImageError(f"OS_IMAGE_BINARIES_INVALID:{name}")
        for binary in binaries:
            if binary not in binary_manifest["binaries"]:
                raise OsImageError(f"OS_IMAGE_BINARY_UNLOCKED:{name}:{binary}")
        required = _text_list(
            profile["required_binaries"],
            f"OS_IMAGE_REQUIRED_BINARIES_INVALID:{name}",
        )
        if not set(required):
            raise OsImageError(f"OS_IMAGE_REQUIRED_BINARIES_INVALID:{name}")
        _text_list(profile["required_modules"], f"OS_IMAGE_MODULES_INVALID:{name}")
        _text_list(profile["required_services"], f"OS_IMAGE_SERVICES_INVALID:{name}")
        if not isinstance(profile["artifact"], dict):
            raise OsImageError(f"OS_IMAGE_ARTIFACT_INVALID:{name}")
        cloud_init = profile["cloud_init"]
        if not isinstance(cloud_init, dict) or cloud_init.get("identity_injection") != "boot-time":
            raise OsImageError(f"OS_IMAGE_IDENTITY_NOT_BOOT_TIME:{name}")
        _text_list(
            cloud_init.get("forbidden_baked_paths"),
            f"OS_IMAGE_FORBIDDEN_PATHS_INVALID:{name}",
        )
        node_files = profile["node_files"]
        if (
            not isinstance(node_files, dict)
            or set(node_files) - {"install_path", "required", "default_dir"}
            or not isinstance(node_files.get("install_path"), str)
            or not node_files["install_path"].startswith("/")
            or not isinstance(node_files.get("required"), bool)
        ):
            raise OsImageError(f"OS_IMAGE_NODE_FILES_INVALID:{name}")
        default_dir = node_files.get("default_dir")
        if default_dir is not None:
            if (
                not isinstance(default_dir, str)
                or not default_dir
                or Path(default_dir).is_absolute()
                or ".." in Path(default_dir).parts
            ):
                raise OsImageError(f"OS_IMAGE_NODE_FILES_DEFAULT_DIR_INVALID:{name}")
        _scan_embedded_identity(profile, name)
    return document


def profile_digest(profile: dict[str, Any]) -> str:
    encoded = json.dumps(profile, sort_keys=True, separators=(",", ":")).encode()
    return hashlib.sha256(encoded).hexdigest()


def resolve_node_files_source(profile: dict[str, Any]) -> Path | None:
    """Resolve the node-files bundle without accepting an unchecked web path.

    ``OS_IMAGE_NODE_FILES`` wins for an operator-supplied bundle. A profile may
    declare a repository-relative ``default_dir`` so the console build does not
    silently produce an EPH ISO without its reviewed bootstrap scripts.
    """

    node_files = profile["node_files"]
    configured = os.environ.get("OS_IMAGE_NODE_FILES", "").strip()
    source = Path(configured) if configured else None
    if source is None:
        default_dir = node_files.get("default_dir")
        if default_dir:
            source = ROOT / default_dir
    if source is None:
        if node_files["required"]:
            raise OsImageError("OS_IMAGE_NODE_FILES_NOT_PROVIDED")
        return None
    if not source.is_absolute() or not source.is_dir():
        if node_files["required"]:
            raise OsImageError("OS_IMAGE_NODE_FILES_NOT_PROVIDED")
        return None
    for path in source.rglob("*"):
        if path.is_symlink():
            raise OsImageError(f"OS_IMAGE_NODE_FILES_SYMLINK_FORBIDDEN:{path.name}")
    if not any((source / name).is_file() for name in ("manifest.yaml", "manifest.yml")):
        raise OsImageError("OS_IMAGE_NODE_FILES_MANIFEST_MISSING")
    return source


def resolve_binaries(
    profile: dict[str, Any], images: dict[str, Any]
) -> dict[str, dict[str, str]]:
    return {name: dict(images["binaries"][name]) for name in profile["binaries"]}


def build_plan(
    profile_name: str,
    *,
    profiles_path: Path = PROFILES_PATH,
    images_path: Path = IMAGES_PATH,
) -> dict[str, Any]:
    images = load_images(images_path)
    document = load_profiles(profiles_path, images)
    profile = document["profiles"].get(profile_name)
    if profile is None:
        raise OsImageError(f"OS_IMAGE_PROFILE_UNKNOWN:{profile_name}")
    base = document["base_images"].get(profile["base_image"]) if profile["base_image"] else None
    binaries = resolve_binaries(profile, images)
    for name in KUBERNETES_BINARIES:
        if name in binaries:
            expected = binaries.get("kubectl", {}).get("version")
            if binaries[name]["version"] != expected:
                raise OsImageError(f"OS_IMAGE_KUBERNETES_VERSION_MISMATCH:{name}")
    plan = {
        "schema_version": 1,
        "profile": profile_name,
        "profile_sha256": profile_digest(profile),
        "kind": profile["kind"],
        "builder": profile["builder"],
        "artifact": profile["artifact"],
        "base_image": base,
        "packages": profile["packages"],
        "apt_sources": profile["apt_sources"],
        "binaries": binaries,
        "required_binaries": profile["required_binaries"],
        "required_modules": profile["required_modules"],
        "required_services": profile["required_services"],
        "cloud_init": profile["cloud_init"],
        "node_files": profile["node_files"],
        "boot_installs_packages": False,
    }
    if profile["kind"] == "disk-image":
        plan["command"] = [
            "bash",
            "deploy/os-image/build-ubuntu-image.sh",
            profile_name,
            base["url"] if base else "",
        ]
    else:
        plan["command"] = [
            "bash",
            "deploy/os-image/build-eph-live-iso.sh",
            profile_name,
        ]
    return plan


def render_postflight_script(profile: dict[str, Any]) -> str:
    """Return a guest-side check that fails when a baked component is missing."""
    lines = [
        "#!/bin/sh",
        "set -eu",
        "PATH=/usr/local/sbin:/usr/sbin:/usr/local/bin:/usr/bin:/sbin:/bin:/opt/cni/bin",
        "export PATH",
        'echo "os-image-postflight:start"',
    ]
    for binary in profile["required_binaries"]:
        lines.append(f"command -v {binary} >/dev/null")
    lines.append('test -d /etc/containerd')
    lines.append('test -d /opt/cni/bin')
    lines.append('if [ "${OS_IMAGE_BUILD_ONLY:-0}" != "1" ]; then')
    for module in profile["required_modules"]:
        lines.append(
            f"  modprobe -n {module} >/dev/null 2>&1 || test -d /sys/module/{module}"
        )
    lines.append("fi")
    for service in profile["required_services"]:
        lines.append(f"systemctl --root=/ is-enabled {service} >/dev/null")
    for path in profile["cloud_init"]["forbidden_baked_paths"]:
        lines.append(f'test ! -e "{path}"')
    lines.append('echo "os-image-postflight:ok"')
    return "\n".join(lines) + "\n"


def component_checks(profile: dict[str, Any]) -> dict[str, Any]:
    return {
        "binaries": list(profile["required_binaries"]),
        "modules": list(profile["required_modules"]),
        "services": list(profile["required_services"]),
        "forbidden_paths": list(profile["cloud_init"]["forbidden_baked_paths"]),
        "cloud_init_installs_packages": False,
    }


def release_manifest(
    profile_name: str,
    artifact: Path,
    *,
    profiles_path: Path = PROFILES_PATH,
    images_path: Path = IMAGES_PATH,
    sbom: list[str] | None = None,
) -> dict[str, Any]:
    plan = build_plan(
        profile_name, profiles_path=profiles_path, images_path=images_path
    )
    if not artifact.is_file():
        raise OsImageError("OS_IMAGE_ARTIFACT_MISSING")
    actual_sha = sha256_file(artifact)
    if artifact.suffix == ".iso":
        format_name = "iso"
    elif artifact.suffix in {".qcow2", ".img"}:
        format_name = "qcow2"
    else:
        raise OsImageError("OS_IMAGE_ARTIFACT_FORMAT_INVALID")
    if format_name != plan["artifact"]["format"]:
        raise OsImageError("OS_IMAGE_ARTIFACT_FORMAT_MISMATCH")
    return {
        "schema_version": 1,
        "profile": profile_name,
        "profile_sha256": plan["profile_sha256"],
        "artifact": {"path": str(artifact), "sha256": actual_sha, "format": format_name},
        "base_image": plan["base_image"],
        "binaries": {
            name: {
                "version": spec["version"],
                "sha256": spec["sha256"],
            }
            for name, spec in plan["binaries"].items()
        },
        "packages": list(plan["packages"]),
        "sbom": [str(item) for item in sbom or []],
        "component_checks": component_checks(
            load_profiles(profiles_path, load_images(images_path))["profiles"][profile_name]
        ),
    }


def sign_artifact(artifact: Path, key_path: Path, output: Path | None = None) -> dict[str, Any]:
    if not key_path.is_file():
        raise OsImageError("OS_IMAGE_SIGNING_KEY_MISSING")
    signature = output or artifact.with_suffix(artifact.suffix + ".sig")
    result = subprocess.run(
        [
            "openssl",
            "dgst",
            "-sha256",
            "-sign",
            str(key_path),
            "-out",
            str(signature),
            str(artifact),
        ],
        check=False,
        capture_output=True,
    )
    if result.returncode != 0 or not signature.is_file():
        raise OsImageError("OS_IMAGE_SIGNING_FAILED")
    return {"path": str(signature), "sha256": sha256_file(signature)}


def _download(url: str, destination: Path) -> None:
    destination.parent.mkdir(parents=True, exist_ok=True)
    temporary = destination.with_suffix(destination.suffix + ".part")
    with urllib.request.urlopen(url, timeout=120) as response, temporary.open("wb") as target:
        shutil.copyfileobj(response, target)
    temporary.replace(destination)


def fetch_assets(
    profile_name: str,
    *,
    lock_path: Path = ASSETS_DIR / "lock.json",
    assets_dir: Path = ASSETS_DIR,
    downloader: Callable[[str, Path], None] = _download,
    profiles_path: Path = PROFILES_PATH,
    images_path: Path = IMAGES_PATH,
    base_url: str | None = None,
) -> dict[str, Any]:
    plan = build_plan(
        profile_name, profiles_path=profiles_path, images_path=images_path
    )
    assets_dir.mkdir(parents=True, exist_ok=True)
    fetched_binaries: dict[str, Any] = {}
    for name, spec in plan["binaries"].items():
        destination = assets_dir / "bin" / name
        if not destination.is_file() or sha256_file(destination) != spec["sha256"]:
            downloader(spec["url"], destination)
        actual = sha256_file(destination)
        if actual != spec["sha256"]:
            raise OsImageError(f"OS_IMAGE_BINARY_DIGEST_MISMATCH:{name}")
        fetched_binaries[name] = {
            "version": spec["version"],
            "path": str(destination),
            "sha256": actual,
        }
    base = plan["base_image"]
    fetched_base = None
    if base:
        if base_url:
            base = {**base, "url": base_url}
        suffix = ".iso" if base["format"] == "iso" else ".img"
        destination = assets_dir / "base" / f"{profile_name}-{base['codename']}{suffix}"
        if not destination.is_file() or sha256_file(destination) != base["sha256"]:
            downloader(base["url"], destination)
        actual = sha256_file(destination)
        if actual != base["sha256"]:
            raise OsImageError("OS_IMAGE_BASE_IMAGE_DIGEST_MISMATCH")
        fetched_base = {"path": str(destination), "sha256": actual, **base}
    lock = {
        "schema_version": 1,
        "profile": profile_name,
        "profile_sha256": plan["profile_sha256"],
        "base_image": fetched_base,
        "binaries": fetched_binaries,
    }
    lock_path.parent.mkdir(parents=True, exist_ok=True)
    lock_path.write_text(json.dumps(lock, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return lock


def _run(command: list[str], cwd: Path, env: dict[str, str] | None = None) -> None:
    result = subprocess.run(
        command,
        cwd=cwd,
        env={**os.environ, "LIBGUESTFS_BACKEND": "direct", **(env or {})},
        check=False,
    )
    if result.returncode != 0:
        raise OsImageError("OS_IMAGE_BUILD_FAILED")


def _safe_extract(archive: Path, destination: Path) -> None:
    import tarfile

    destination.mkdir(parents=True, exist_ok=True)
    with tarfile.open(archive) as source:
        for member in source.getmembers():
            if member.name.startswith("/") or ".." in Path(member.name).parts:
                raise OsImageError("OS_IMAGE_ARCHIVE_UNSAFE")
            if member.issym() or member.islnk():
                raise OsImageError("OS_IMAGE_ARCHIVE_UNSAFE")
            source.extract(member, destination, filter="data")


def _stage_binaries(lock: dict[str, Any], stage: Path) -> list[tuple[Path, str]]:
    uploads: list[tuple[Path, str]] = []
    for name, item in lock["binaries"].items():
        source = Path(item["path"])
        if not source.is_file():
            raise OsImageError(f"OS_IMAGE_BINARY_ASSET_MISSING:{name}")
        if name in {"kubeadm", "kubelet", "kubectl", "runc"}:
            uploads.append((source, f"/usr/local/bin/{name}"))
        elif name == "containerd":
            target = stage / "containerd"
            _safe_extract(source, target)
            for binary in (target / "bin").iterdir():
                if binary.is_file():
                    uploads.append((binary, f"/usr/local/bin/{binary.name}"))
        elif name == "crictl":
            target = stage / "crictl"
            _safe_extract(source, target)
            for binary in target.rglob("crictl"):
                if binary.is_file():
                    uploads.append((binary, "/usr/local/bin/crictl"))
        elif name == "cni-plugins":
            target = stage / "cni"
            _safe_extract(source, target)
            for binary in target.rglob("*"):
                if binary.is_file() and not binary.name.endswith((".md", ".txt")):
                    uploads.append((binary, f"/opt/cni/bin/{binary.name}"))
        else:
            raise OsImageError(f"OS_IMAGE_BINARY_UNSUPPORTED:{name}")
    return uploads


def _containerd_config(stage: Path) -> str:
    binary = stage / "containerd" / "bin" / "containerd"
    generated = ""
    if binary.is_file():
        result = subprocess.run(
            [str(binary), "config", "default"],
            check=False,
            capture_output=True,
            text=True,
        )
        if result.returncode == 0:
            generated = result.stdout
    if not generated:
        generated = (
            'version = 2\n'
            'root = "/var/lib/containerd"\n'
            'state = "/run/containerd"\n'
            '[grpc]\n  address = "/run/containerd/containerd.sock"\n'
            '[plugins."io.containerd.grpc.v1.cri".containerd.runtimes.runc.options]\n'
            '  SystemdCgroup = true\n'
        )
    generated = re.sub(
        r"SystemdCgroup\s*=\s*false",
        "SystemdCgroup = true",
        generated,
    )
    # The EPH registry is HTTP on the isolated provisioning NIC. certs.d gives
    # each registry host an explicit endpoint without editing the global config
    # at boot.
    if re.search(r'(?m)^\s*config_path\s*=', generated):
        generated = re.sub(
            r'(?m)^(\s*config_path\s*=\s*)"[^"]*"',
            r'\1"/etc/containerd/certs.d"',
            generated,
        )
    else:
        generated = generated.rstrip() + (
            '\n\n[plugins."io.containerd.grpc.v1.cri".registry]\n'
            '  config_path = "/etc/containerd/certs.d"\n'
        )
    return generated


def _write_image_files(
    profile: dict[str, Any], stage: Path, sbom_command: str
) -> list[tuple[Path, str]]:
    files = ROOT / "deploy" / "os-image" / "files"
    uploads: list[tuple[Path, str]] = []
    for name, destination in (
        ("containerd.service", "/etc/systemd/system/containerd.service"),
        ("kubelet.service", "/etc/systemd/system/kubelet.service"),
        ("kubelet.sysconfig", "/etc/default/kubelet"),
        ("modules-load.conf", "/etc/modules-load.d/kubernetes.conf"),
        ("kubernetes.conf", "/etc/sysctl.d/99-kubernetes.conf"),
    ):
        source = files / name
        if not source.is_file():
            raise OsImageError(f"OS_IMAGE_BUILD_FILE_MISSING:{name}")
        uploads.append((source, destination))
    uploads.append((files / "crictl.yaml", "/etc/crictl.yaml"))
    postflight = stage / "os-image-postflight"
    postflight.write_text(render_postflight_script(profile), encoding="utf-8")
    uploads.append((postflight, "/usr/local/sbin/os-image-postflight"))
    sbom = stage / "os-image-sbom.sh"
    sbom.write_text("#!/bin/sh\nset -eu\n" + sbom_command + "\n", encoding="utf-8")
    uploads.append((sbom, "/usr/local/sbin/os-image-sbom"))
    return uploads


def _image_build_uploads(
    profile: dict[str, Any],
    lock: dict[str, Any],
    stage: Path,
) -> tuple[list[tuple[Path, str]], list[str]]:
    uploads = _stage_binaries(lock, stage)
    sbom_command = "dpkg-query -W -f='${Package} ${Version}\\n' > /tmp/os-image-sbom.txt"
    uploads.extend(_write_image_files(profile, stage, sbom_command))
    run_commands = [
        "mkdir -p /opt/cni/bin /etc/containerd",
        "chmod 0755 /usr/local/bin/* /usr/local/sbin/* /opt/cni/bin/*",
        "chmod 0644 /etc/systemd/system/containerd.service /etc/systemd/system/kubelet.service",
        "chmod 0644 /etc/crictl.yaml",
    ]
    config = stage / "containerd-config.toml"
    config.write_text(_containerd_config(stage), encoding="utf-8")
    uploads.append((config, "/etc/containerd/config.toml"))
    if profile["kind"] == "live-iso":
        eph = ROOT / "eph-iso"
        manifest_dir = "/usr/share/ai-agent-studio/eph-manifests"
        eph_uploads = [
            (eph / "bootstrap.py", "/usr/local/sbin/eph-bootstrap"),
            (
                eph / "local_registry.py",
                "/usr/local/lib/ai-agent-stack/local_registry.py",
            ),
            (
                ROOT / "deploy" / "os-image" / "files" / "eph-cloud-init.cfg",
                "/etc/cloud/cloud.cfg.d/99-eph-nocloud.cfg",
            ),
        ]
        for manifest in ("namespace.yaml", "rbac.yaml", "eph-agent.yaml"):
            eph_uploads.append(
                (eph / "manifests" / manifest, f"{manifest_dir}/{manifest}")
            )
        for source, _ in eph_uploads:
            if not source.is_file():
                raise OsImageError(f"OS_IMAGE_EPH_RUNTIME_MISSING:{source.name}")
        uploads.extend(eph_uploads)
        registry_bundle = os.environ.get("OS_IMAGE_REGISTRY_BUNDLE")
        if registry_bundle:
            bundle = Path(registry_bundle)
            if not bundle.is_dir():
                raise OsImageError("OS_IMAGE_REGISTRY_BUNDLE_INVALID")
            archive = stage / "registry-bundle.tar.gz"
            import tarfile

            with tarfile.open(archive, "w:gz") as target:
                target.add(bundle, arcname="registry")
            uploads.append((archive, "/tmp/registry-bundle.tar.gz"))
            run_commands.append(
                "mkdir -p /opt/ai-agent-stack/registry && "
                "tar -xzf /tmp/registry-bundle.tar.gz -C /opt/ai-agent-stack/registry "
                "--strip-components=1 && rm -f /tmp/registry-bundle.tar.gz"
            )
    source = resolve_node_files_source(profile)
    if source is not None:
        archive = stage / "node-files.tar.gz"
        import tarfile

        with tarfile.open(archive, "w:gz") as target:
            target.add(source, arcname="node_files")
        uploads.append((archive, "/tmp/node-files.tar.gz"))
        install_path = profile["node_files"]["install_path"]
        run_commands.append(
            f"mkdir -p {install_path} && "
            f"tar -xzf /tmp/node-files.tar.gz -C {install_path} --strip-components=1 && "
            "rm -f /tmp/node-files.tar.gz"
        )
    services = " ".join(profile["required_services"])
    run_commands.extend(
        [
            f"systemctl --root=/ enable {services}",
            "OS_IMAGE_BUILD_ONLY=1 /usr/local/sbin/os-image-postflight",
            "/usr/local/sbin/os-image-sbom",
        ]
    )
    return uploads, run_commands


def _assemble_disk_image(
    profile_name: str,
    profile: dict[str, Any],
    plan: dict[str, Any],
    lock: dict[str, Any],
    output_dir: Path,
    runner: Callable[[list[str], Path, dict[str, str] | None], None],
) -> Path:
    base = Path(lock["base_image"]["path"]) if lock.get("base_image") else None
    if base is None or not base.is_file():
        raise OsImageError("OS_IMAGE_BASE_IMAGE_ASSET_MISSING")
    if sha256_file(base) != plan["base_image"]["sha256"]:
        raise OsImageError("OS_IMAGE_BASE_IMAGE_DIGEST_MISMATCH")
    artifact = output_dir / f"{profile_name}.qcow2"
    artifact.unlink(missing_ok=True)
    with tempfile.TemporaryDirectory(prefix="os-image-") as temporary:
        stage = Path(temporary)
        uploads, run_commands = _image_build_uploads(profile, lock, stage)
        runner(
            [
                "qemu-img",
                "create",
                "-q",
                "-f",
                "qcow2",
                "-F",
                "qcow2",
                "-b",
                str(base),
                str(artifact),
                profile["artifact"].get("disk_size", "32G"),
            ],
            ROOT,
            None,
        )
        install = (
            "export DEBIAN_FRONTEND=noninteractive; "
            "printf '#!/bin/sh\\nexit 101\\n' > /usr/sbin/policy-rc.d; "
            "apt-get update; "
            "apt-get install -y --no-install-recommends "
            "-o Dpkg::Options::=--force-confdef "
            "-o Dpkg::Options::=--force-confold "
            + " ".join(profile["packages"])
            + "; rm -f /usr/sbin/policy-rc.d"
        )
        command = [
            "virt-customize",
            "-a",
            str(artifact),
            "--mkdir",
            "/opt/cni/bin",
            "--mkdir",
            "/etc/containerd",
            "--mkdir",
            "/usr/local/lib/ai-agent-stack",
            "--mkdir",
            "/usr/share/ai-agent-studio/eph-manifests",
            "--mkdir",
            "/opt/ai-agent-stack/registry",
            "--mkdir",
            "/etc/cloud/cloud.cfg.d",
            "--run-command",
            install,
        ]
        for source, destination in uploads:
            command.extend(["--upload", f"{source}:{destination}"])
        for item in run_commands:
            command.extend(["--run-command", item])
        runner(command, ROOT, {"LIBGUESTFS_BACKEND": "direct"})
        sbom = output_dir / f"{profile_name}.sbom.txt"
        runner(
            ["virt-copy-out", "-a", str(artifact), "/tmp/os-image-sbom.txt", str(output_dir)],
            ROOT,
            None,
        )
        source_sbom = output_dir / "os-image-sbom.txt"
        if source_sbom.is_file():
            source_sbom.replace(sbom)
        runner(
            [
                "virt-sysprep",
                "-a",
                str(artifact),
                "--operations",
                "machine-id,hostname,ssh-host-keys,logfiles",
            ],
            ROOT,
            None,
        )
        compressed = output_dir / f".{profile_name}.compressed.qcow2"
        compressed.unlink(missing_ok=True)
        runner(
            ["qemu-img", "convert", "-c", "-O", "qcow2", str(artifact), str(compressed)],
            ROOT,
            None,
        )
        compressed.replace(artifact)
    return artifact


def _assemble_live_iso(
    profile_name: str,
    profile: dict[str, Any],
    lock: dict[str, Any],
    output_dir: Path,
    runner: Callable[[list[str], Path, dict[str, str] | None], None],
) -> Path:
    artifact = output_dir / f"{profile_name}.iso"
    with tempfile.TemporaryDirectory(prefix="eph-live-") as temporary:
        stage = Path(temporary)
        uploads, run_commands = _image_build_uploads(profile, lock, stage)
        config = stage / "config"
        (config / "package-lists").mkdir(parents=True, exist_ok=True)
        (config / "hooks" / "live").mkdir(parents=True, exist_ok=True)
        (config / "includes.chroot").mkdir(parents=True, exist_ok=True)
        (config / "package-lists" / "ai-agent.list.chroot").write_text(
            "\n".join(profile["packages"]) + "\n", encoding="utf-8"
        )
        for source, destination in uploads:
            target = config / "includes.chroot" / destination.lstrip("/")
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(source, target)
        hook = config / "hooks" / "live" / "0100-install.chroot"
        hook.write_text(
            "#!/bin/sh\nset -eu\n" + "\n".join(run_commands) + "\n",
            encoding="utf-8",
        )
        hook.chmod(0o755)
        runner(
            [
                "lb",
                "config",
                "--mode",
                "ubuntu",
                "--distribution",
                "noble",
                "--architecture",
                "amd64",
                "--archive-areas",
                "main universe",
                "--mirror-bootstrap",
                "http://archive.ubuntu.com/ubuntu/",
                "--mirror-chroot",
                "http://archive.ubuntu.com/ubuntu/",
                "--mirror-chroot-security",
                "http://security.ubuntu.com/ubuntu/",
                "--mirror-binary",
                "http://archive.ubuntu.com/ubuntu/",
                "--mirror-binary-security",
                "http://security.ubuntu.com/ubuntu/",
                "--bootappend-live",
                "boot=live components quiet",
            ],
            stage,
            None,
        )
        runner(
            ["sudo", "-E", "lb", "build"],
            stage,
            {"LB_APT_HTTP_PROXY": os.environ.get("LB_APT_HTTP_PROXY", "")},
        )
        built = stage / "live-image-amd64.hybrid.iso"
        if not built.is_file():
            raise OsImageError("OS_IMAGE_LIVE_ISO_BUILD_OUTPUT_MISSING")
        shutil.copy2(built, artifact)
        sbom = output_dir / f"{profile_name}.sbom.txt"
        sbom.write_text("\n".join(profile["packages"]) + "\n", encoding="utf-8")
    return artifact


def assemble_image(
    profile_name: str,
    lock: dict[str, Any],
    output_dir: Path,
    *,
    plan: dict[str, Any],
    runner: Callable[[list[str], Path, dict[str, str] | None], None],
    images_path: Path,
    profiles_path: Path,
) -> Path:
    document = load_profiles(profiles_path, load_images(images_path))
    profile = document["profiles"][profile_name]
    if profile["kind"] == "disk-image":
        return _assemble_disk_image(
            profile_name, profile, plan, lock, output_dir, runner
        )
    return _assemble_live_iso(profile_name, profile, lock, output_dir, runner)


def build_image(
    profile_name: str,
    *,
    lock_path: Path = ASSETS_DIR / "lock.json",
    output_dir: Path = OUTPUT_DIR,
    runner: Callable[[list[str], Path, dict[str, str] | None], None] = _run,
    profiles_path: Path = PROFILES_PATH,
    images_path: Path = IMAGES_PATH,
) -> dict[str, Any]:
    plan = build_plan(
        profile_name, profiles_path=profiles_path, images_path=images_path
    )
    lock = _json(lock_path, "OS_IMAGE_LOCK_INVALID")
    if lock.get("profile") != profile_name or lock.get("profile_sha256") != plan["profile_sha256"]:
        raise OsImageError("OS_IMAGE_LOCK_STALE")
    output_dir.mkdir(parents=True, exist_ok=True)
    assemble_image(
        profile_name,
        lock,
        output_dir,
        plan=plan,
        runner=runner,
        images_path=images_path,
        profiles_path=profiles_path,
    )
    artifact = output_dir / (
        f"{profile_name}.iso" if plan["artifact"]["format"] == "iso" else f"{profile_name}.qcow2"
    )
    if not artifact.is_file():
        raise OsImageError("OS_IMAGE_ARTIFACT_MISSING")
    sbom = output_dir / f"{profile_name}.sbom.txt"
    manifest = release_manifest(
        profile_name,
        artifact,
        profiles_path=profiles_path,
        images_path=images_path,
        sbom=sbom.read_text(encoding="utf-8").splitlines() if sbom.is_file() else [],
    )
    signing_key = os.environ.get("OS_IMAGE_SIGNING_KEY")
    if signing_key:
        manifest["signature"] = sign_artifact(artifact, Path(signing_key))
    destination = output_dir / f"{profile_name}.manifest.json"
    destination.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    manifest["manifest_path"] = str(destination)
    return manifest
