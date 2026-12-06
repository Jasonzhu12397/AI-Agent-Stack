from __future__ import annotations

import shutil

from apps.eph_agent.runtime_worker import RuntimeClient
from apps.target_agent import node_files_worker
from packages import node_files_runner


def _bundle(tmp_path, monkeypatch):
    bundle = tmp_path / "bundle"
    bundle.mkdir()
    (bundle / "manifest.yaml").write_text("stages: []\n", encoding="utf-8")
    (bundle / "preinit.sh").write_text("#!/bin/sh\necho target-ok\n", encoding="utf-8")
    monkeypatch.setenv(node_files_runner.STATE_ENV, str(tmp_path / "state"))
    monkeypatch.setenv(node_files_runner.ROOTS_ENV, str(tmp_path))
    return bundle


def test_runs_target_node_files_from_the_local_image(tmp_path, monkeypatch):
    bundle = _bundle(tmp_path, monkeypatch)
    digest = "a" * 64
    image_root = tmp_path / "image-node-files"
    shutil.copytree(bundle, image_root / digest)
    result = node_files_worker.execute(
        "target.node_files.inspect",
        {"bundle_sha256": digest, "bundle_url": "https://console.example.com/never-used"},
        str(image_root),
    )
    assert result["status"] == "succeeded", result
    assert result["bundle_dir"] == str((image_root / digest).resolve())


def test_advertises_only_the_target_node_files_surface():
    client = RuntimeClient(
        "https://console.example.com",
        "node-1",
        "token",
        capabilities=node_files_worker.CAPABILITIES,
        agent_version="target-node-files-1.0.0",
    )
    captured: dict[str, object] = {}

    def fake_post(path, body, lease=None):
        captured["path"] = path
        captured["body"] = body
        return {"accepted": True}

    client.post = fake_post  # type: ignore[method-assign]
    client.heartbeat()
    assert captured["path"] == "/api/v1/agent-runtime/heartbeat/"
    body = captured["body"]
    assert isinstance(body, dict)
    assert body["agent_version"] == "target-node-files-1.0.0"
    assert "target.node_files.execute" in body["capabilities"]
    assert "target.ironic.provision" not in body["capabilities"]


def test_refuses_a_non_node_files_target_command():
    result = node_files_worker.execute("target.capi.pivot", {})
    assert result["status"] == "failed"
    assert result["error_code"] == "COMMAND_NOT_SUPPORTED_BY_NODE_FILES_WORKER"
