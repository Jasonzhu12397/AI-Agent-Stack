"""Provision reviewed node bundles into an appliance image.

The image build, not the booted node, is responsible for carrying the
operator-reviewed scripts. This module installs a registry archive into the
fixed image layout ``<root>/<sha256>/`` after verifying the archive digest and
the presence of a manifest. The runtime worker later resolves the same digest
from that directory and never downloads.
"""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import tarfile
import tempfile
from pathlib import Path
from typing import Any

from packages.node_files_runner import MANIFEST_NAMES, NodeFilesError

DIGEST_RE_LENGTH = 64
MAX_ARCHIVE_BYTES = 32 * 1024 * 1024
MAX_EXTRACTED_BYTES = 64 * 1024 * 1024
MAX_ARCHIVE_FILES = 256


def _valid_digest(value: str) -> bool:
    return len(value) == 64 and all(ch in "0123456789abcdef" for ch in value)


def _safe_member(name: str) -> bool:
    if name.startswith("/") or name.startswith(".."):
        return False
    return all(part not in ("", "..") for part in name.split("/"))


def extract_reviewed_archive(data: bytes, staging: Path) -> None:
    """Extract a gzip tar archive while refusing traversal and special entries."""
    if not data:
        raise NodeFilesError("NODE_IMAGE_ARCHIVE_EMPTY")
    try:
        archive = tarfile.open(fileobj=__import__("io").BytesIO(data), mode="r:gz")
    except tarfile.TarError as exc:
        raise NodeFilesError("NODE_IMAGE_ARCHIVE_INVALID", str(exc)) from exc
    files = 0
    extracted = 0
    try:
        for member in archive:
            if not member.isfile() or not _safe_member(member.name):
                raise NodeFilesError("NODE_IMAGE_ARCHIVE_INVALID", member.name)
            files += 1
            if files > MAX_ARCHIVE_FILES:
                raise NodeFilesError("NODE_IMAGE_ARCHIVE_TOO_MANY_FILES")
            extracted += member.size
            if extracted > MAX_EXTRACTED_BYTES:
                raise NodeFilesError("NODE_IMAGE_ARCHIVE_TOO_LARGE")
            source = archive.extractfile(member)
            if source is None:
                raise NodeFilesError("NODE_IMAGE_ARCHIVE_INVALID", member.name)
            target = staging / member.name
            target.parent.mkdir(parents=True, exist_ok=True)
            with source, target.open("wb") as handle:
                shutil.copyfileobj(source, handle, length=1 << 20)
            target.chmod(0o755 if member.mode & 0o111 else 0o644)
    finally:
        archive.close()


def install_archive(root: Path | str, archive: Path | str, expected_sha256: str) -> dict[str, Any]:
    """Install one archive under its digest and return its manifest record."""
    root_path = Path(root).resolve()
    archive_path = Path(archive)
    digest = expected_sha256.strip().lower()
    if not _valid_digest(digest):
        raise NodeFilesError("NODE_IMAGE_DIGEST_INVALID")
    data = archive_path.read_bytes()
    if len(data) > MAX_ARCHIVE_BYTES:
        raise NodeFilesError("NODE_IMAGE_ARCHIVE_TOO_LARGE")
    actual = hashlib.sha256(data).hexdigest()
    if actual != digest:
        raise NodeFilesError(
            "NODE_IMAGE_DIGEST_MISMATCH",
            f"expected {digest}, got {actual}",
        )
    root_path.mkdir(parents=True, exist_ok=True)
    bundle = root_path / digest
    if bundle.is_dir() and any((bundle / name).is_file() for name in MANIFEST_NAMES):
        return _record(bundle, digest, installed=False)
    staging = Path(tempfile.mkdtemp(prefix=f".{digest}.", dir=root_path))
    try:
        extract_reviewed_archive(data, staging)
        if not any((staging / name).is_file() for name in MANIFEST_NAMES):
            raise NodeFilesError("NODE_IMAGE_MANIFEST_REQUIRED")
        try:
            if bundle.exists():
                shutil.rmtree(bundle)
            os.replace(staging, bundle)
        except OSError as exc:
            raise NodeFilesError("NODE_IMAGE_INSTALL_FAILED", str(exc)) from exc
    finally:
        if staging.exists():
            shutil.rmtree(staging, ignore_errors=True)
    return _record(bundle, digest, installed=True)


META_NAME = "bundle.meta.json"


def _record(bundle: Path, digest: str, installed: bool) -> dict[str, Any]:
    manifest = next(name for name in MANIFEST_NAMES if (bundle / name).is_file())
    scripts = [path for path in bundle.rglob("*.sh") if path.is_file()]
    meta: dict[str, Any] = {}
    try:
        meta = json.loads((bundle / META_NAME).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        meta = {}
    return {
        "name": meta.get("name") or bundle.name,
        "version": meta.get("version") or "",
        "sha256": digest,
        "manifest": manifest,
        "bundle_dir": str(bundle),
        "script_count": len(scripts),
        "installed": installed,
    }


def install_lockfile(root: Path | str, lockfile: Path | str) -> list[dict[str, Any]]:
    """Install every reviewed archive named by an image build lockfile.

    Node-files are OS packages, like kubeadm and kubelet: the build machine
    must already hold the reviewed archive next to the lockfile. A lockfile
    that only points at a remote URL is refused, so an image can never be
    assembled from whatever a registry happened to serve at build time.
    """
    lock_path = Path(lockfile).resolve()
    document = json.loads(lock_path.read_text(encoding="utf-8"))
    entries = document.get("bundles")
    if not isinstance(entries, list) or not entries:
        raise NodeFilesError("NODE_IMAGE_LOCKFILE_INVALID", "bundles must be a non-empty list")
    records: list[dict[str, Any]] = []
    for entry in entries:
        if not isinstance(entry, dict):
            raise NodeFilesError("NODE_IMAGE_LOCKFILE_INVALID")
        archive = entry.get("archive")
        digest = entry.get("sha256")
        if not isinstance(digest, str):
            raise NodeFilesError("NODE_IMAGE_LOCKFILE_INVALID")
        if entry.get("download_url"):
            raise NodeFilesError(
                "NODE_IMAGE_REMOTE_ARCHIVE_FORBIDDEN",
                "node-files must be staged locally; the image build never downloads an archive",
            )
        if not isinstance(archive, str) or not archive:
            raise NodeFilesError("NODE_IMAGE_LOCKFILE_INVALID")
        archive_path = (lock_path.parent / archive).resolve()
        if not archive_path.is_file():
            raise NodeFilesError(
                "NODE_IMAGE_ARCHIVE_MISSING",
                f"no local archive for {digest}",
            )
        record = install_archive(root, archive_path, digest)
        metadata = {
            "name": entry.get("name") or record["name"],
            "version": entry.get("version") or "",
            "sha256": digest,
        }
        (Path(record["bundle_dir"]) / META_NAME).write_text(
            json.dumps(metadata, indent=2), encoding="utf-8"
        )
        record["name"] = metadata["name"]
        record["version"] = metadata["version"]
        records.append(record)
    return records


def verify_root(root: Path | str) -> dict[str, Any]:
    """Verify that every digest directory has a manifest and a script set."""
    root_path = Path(root).resolve()
    if not root_path.is_dir():
        raise NodeFilesError("NODE_IMAGE_ROOT_NOT_FOUND")
    bundles: list[dict[str, Any]] = []
    invalid: list[str] = []
    for entry in sorted(root_path.iterdir()):
        if not entry.is_dir() or not _valid_digest(entry.name):
            continue
        if not any((entry / name).is_file() for name in MANIFEST_NAMES):
            invalid.append(entry.name)
            continue
        bundles.append(_record(entry, entry.name, installed=False))
    return {"root": str(root_path), "count": len(bundles), "bundles": bundles, "invalid": invalid}
