from __future__ import annotations

import hashlib
import io
import tarfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest
import yaml

from apps.target_agent import node_files
from packages import agent_memory


@pytest.fixture(autouse=True)
def agent_state(tmp_path, monkeypatch):
    monkeypatch.setenv(agent_memory.MEMORY_ENV, str(tmp_path / "memory"))
    monkeypatch.setenv(node_files.STATE_ENV, str(tmp_path / "state"))
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    return tmp_path


def _archive(manifest: dict, scripts: dict[str, str]) -> bytes:
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
        for name, body in scripts.items():
            content = body.encode("utf-8")
            info = tarfile.TarInfo(name)
            info.size = len(content)
            info.mode = 0o755
            archive.addfile(info, io.BytesIO(content))
        manifest_bytes = yaml.safe_dump(manifest).encode("utf-8")
        info = tarfile.TarInfo("manifest.yaml")
        info.size = len(manifest_bytes)
        archive.addfile(info, io.BytesIO(manifest_bytes))
    return buffer.getvalue()


def _serve(payload: bytes) -> tuple[str, ThreadingHTTPServer]:
    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):  # noqa: N802
            self.send_response(200)
            self.send_header("content-type", "application/gzip")
            self.send_header("content-length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

        def log_message(self, *args):  # noqa: D401
            return

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return f"http://127.0.0.1:{server.server_port}/bundle.tar.gz", server


def test_downloads_verifies_and_executes_a_bundle(tmp_path):
    manifest = {
        "stages": [
            {"phase": "preinit", "script": "pre.sh"},
        ]
    }
    data = _archive(manifest, {"pre.sh": 'echo materialized >> "$NODE_FILES_ROOT/ran"\n'})
    digest = hashlib.sha256(data).hexdigest()
    url, server = _serve(data)
    try:
        outcome = node_files.execute(
            {"bundle_url": url, "bundle_sha256": digest, "manifest": "manifest.yaml"}        )
    finally:
        server.shutdown()
    assert outcome["status"] == "succeeded", outcome
    assert (tmp_path / "state" / "bundles" / digest / "ran").is_file()
    cached = tmp_path / "state" / "bundles" / digest / "manifest.yaml"
    assert cached.is_file()


def test_refuses_a_tampered_archive():
    data = _archive({"stages": [{"phase": "preinit", "script": "pre.sh"}]}, {"pre.sh": "true\n"})
    digest = hashlib.sha256(data).hexdigest()
    url, server = _serve(data + b"tampered")
    try:
        with pytest.raises(node_files.NodeFilesError) as caught:
            node_files.inspect_bundle({"bundle_url": url, "bundle_sha256": digest})
    finally:
        server.shutdown()
    assert caught.value.code == "NODE_FILES_BUNDLE_DIGEST_MISMATCH"


def test_refuses_path_traversal_members(tmp_path):
    data = _archive(
        {"stages": [{"phase": "preinit", "script": "pre.sh"}]},
        {"../escape.sh": "true\n"},
    )
    digest = hashlib.sha256(data).hexdigest()
    url, server = _serve(data)
    try:
        with pytest.raises(node_files.NodeFilesError) as caught:
            node_files.inspect_bundle({"bundle_url": url, "bundle_sha256": digest})
    finally:
        server.shutdown()
    assert caught.value.code == "NODE_FILES_BUNDLE_ARCHIVE_INVALID"
    assert not (tmp_path / "escape.sh").exists()
