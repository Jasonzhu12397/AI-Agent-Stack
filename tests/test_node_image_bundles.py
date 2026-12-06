from __future__ import annotations

import hashlib
import http.server
import io
import json
import tarfile
import threading
from pathlib import Path

import pytest

from packages.node_image_bundles import install_archive, install_lockfile, verify_root
from packages.node_files_runner import NodeFilesError


def _archive(path: Path, *, include_manifest: bool = True, name: str = "preinit.sh") -> str:
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
        if include_manifest:
            manifest = b"stages:\n  - phase: preinit\n    script: preinit.sh\n"
            info = tarfile.TarInfo("manifest.yaml")
            info.size = len(manifest)
            archive.addfile(info, io.BytesIO(manifest))
        script = b"#!/bin/sh\necho image\n"
        info = tarfile.TarInfo(name)
        info.size = len(script)
        info.mode = 0o755
        archive.addfile(info, io.BytesIO(script))
    data = buffer.getvalue()
    path.write_bytes(data)
    return hashlib.sha256(data).hexdigest()


def test_installs_a_verified_archive_by_digest(tmp_path):
    archive = tmp_path / "bundle.tar.gz"
    digest = _archive(archive)
    record = install_archive(tmp_path / "image", archive, digest)
    assert record["installed"] is True
    assert record["manifest"] == "manifest.yaml"
    assert record["script_count"] == 1
    assert Path(record["bundle_dir"]).name == digest
    assert (tmp_path / "image" / digest / "preinit.sh").stat().st_mode & 0o111


def test_reinstalling_the_same_digest_is_idempotent(tmp_path):
    archive = tmp_path / "bundle.tar.gz"
    digest = _archive(archive)
    root = tmp_path / "image"
    assert install_archive(root, archive, digest)["installed"] is True
    assert install_archive(root, archive, digest)["installed"] is False


def test_rejects_a_digest_mismatch_before_extracting(tmp_path):
    archive = tmp_path / "bundle.tar.gz"
    _archive(archive)
    with pytest.raises(NodeFilesError) as raised:
        install_archive(tmp_path / "image", archive, "0" * 64)
    assert raised.value.code == "NODE_IMAGE_DIGEST_MISMATCH"
    assert not (tmp_path / "image" / ("0" * 64)).exists()


def test_rejects_traversal_and_missing_manifest(tmp_path):
    archive = tmp_path / "bundle.tar.gz"
    digest = _archive(archive, include_manifest=False)
    with pytest.raises(NodeFilesError) as raised:
        install_archive(tmp_path / "image", archive, digest)
    assert raised.value.code == "NODE_IMAGE_MANIFEST_REQUIRED"


def test_lockfile_installs_relative_archives(tmp_path):
    archive = tmp_path / "bundle.tar.gz"
    digest = _archive(archive)
    lock = tmp_path / "node-files.lock.json"
    import json

    lock.write_text(
        json.dumps({
            "bundles": [{
                "name": "node-files",
                "version": "1.0.0",
                "sha256": digest,
                "archive": "bundle.tar.gz",
            }]
        }),
        encoding="utf-8",
    )
    records = install_lockfile(tmp_path / "image", lock)
    assert records[0]["name"] == "node-files"
    report = verify_root(tmp_path / "image")
    assert report["count"] == 1
    assert report["invalid"] == []


def test_verify_reports_a_digest_directory_without_a_manifest(tmp_path):
    (tmp_path / ("a" * 64)).mkdir()
    report = verify_root(tmp_path)
    assert report["count"] == 0
    assert report["invalid"] == ["a" * 64]


def test_rejects_archive_members_that_escape_the_bundle(tmp_path):
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
        manifest = b"stages: []\n"
        info = tarfile.TarInfo("manifest.yaml")
        info.size = len(manifest)
        archive.addfile(info, io.BytesIO(manifest))
        evil = b"echo pwned\n"
        info = tarfile.TarInfo("../evil.sh")
        info.size = len(evil)
        archive.addfile(info, io.BytesIO(evil))
    archive_path = tmp_path / "evil.tar.gz"
    archive_path.write_bytes(buffer.getvalue())
    digest = hashlib.sha256(buffer.getvalue()).hexdigest()
    with pytest.raises(NodeFilesError) as raised:
        install_archive(tmp_path / "image", archive_path, digest)
    assert raised.value.code == "NODE_IMAGE_ARCHIVE_INVALID"
    assert not (tmp_path / "evil.sh").exists()


def test_installs_a_lockfile_entry_from_a_signed_registry_url(tmp_path):
    archive = tmp_path / "bundle.tar.gz"
    digest = _archive(archive)
    data = archive.read_bytes()

    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self):  # noqa: N802
            self.send_response(200)
            self.send_header("Content-Type", "application/gzip")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def log_message(self, *args):  # noqa: D401, ANN002
            return

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        lock = tmp_path / "registry.lock.json"
        lock.write_text(json.dumps({
            "format": "ai-agent-stack-node-image-lock/v1",
            "bundles": [{
                "name": "node-files",
                "version": "1.0.2",
                "sha256": digest,
                "archive": "node-files-1.0.2.tar.gz",
                "download_url": f"http://127.0.0.1:{server.server_port}/archive",
            }],
        }), encoding="utf-8")
        records = install_lockfile(tmp_path / "image", lock)
        assert records[0]["name"] == "node-files"
        assert records[0]["version"] == "1.0.2"
        assert (tmp_path / "image" / digest / "manifest.yaml").is_file()
    finally:
        server.shutdown()
        server.server_close()


def test_refuses_an_archive_url_outside_https_or_loopback(tmp_path):
    lock = tmp_path / "lock.json"
    lock.write_text(json.dumps({
        "bundles": [{
            "name": "node-files",
            "version": "1.0.0",
            "sha256": "0" * 64,
            "archive": "bundle.tar.gz",
            "download_url": "http://registry.example.com/bundle.tar.gz",
        }],
    }), encoding="utf-8")
    with pytest.raises(NodeFilesError) as raised:
        install_lockfile(tmp_path / "image", lock)
    assert raised.value.code == "NODE_IMAGE_ARCHIVE_URL_INVALID"
